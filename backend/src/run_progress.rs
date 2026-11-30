//! run の保存場所（[`crate::run_log`]）から読んだ記録を、run ごとに集計して保持する。
//!
//! 定期読み取りと run 詳細は、同じ run を何度も読みます。本体ログは読み取り層が前回の続きだけを
//! 返すため、step の記録と現在ステップの開始はこのモジュールの集計に積み上げ、読むたびに
//! 先頭から数え直しません。集計の規則は takt_get_run（takt の `readSessionPage`）と同じです。
//!
//! 読み取り層は同期の関数なので、非同期の文脈からは [`read_run`] などを通して `spawn_blocking`
//! の中で呼びます。
//!
//! 定期読み取りの取っ手は本体ログを先頭から読みます。run 詳細の取っ手は
//! [`InitialRead::Tail`] で末尾の一定量から読み始めます。そのため、本体ログが上限より大きい run を
//! 初めて開いたときは、ステップの記録と現在ステップの実行回数が末尾の範囲に含まれる分だけに
//! なります。読み位置を持った後は、どちらの取っ手も追記分だけを読みます。
//!
//! run 詳細の追記の配信（[`read_run_updates`]）のため、ログの行には通し番号を付け、行を初期化する
//! たびに世代（epoch）を変えます。取っ手はプロジェクトで1つを共有するため、読み位置ではなく、
//! 利用者が送る世代と番号で「前回の続き」を選びます。

use std::{
  borrow::Borrow,
  collections::{BTreeMap, HashSet, VecDeque},
  path::{Path, PathBuf},
  sync::{
    atomic::{AtomicU64, Ordering},
    Arc, Mutex, OnceLock,
  },
  time::{SystemTime, UNIX_EPOCH},
};

use chrono::{DateTime, Utc};
use serde_json::Value;

use crate::{
  domain::{InstructionId, ReportFilename, RunSlug},
  model::{ReportEntry, RunEntry, RunStatus, RunStepEntry, StepLogEntry, TaskEntry},
  run_log::{
    self, public_text, ContentRead, InitialRead, Instruction, InstructionsRead, MetaRead, RunLocation, RunLogReader,
    SessionActivity,
  },
};

/// takt が既定で worktree を置く、プロジェクトの親ディレクトリの下の名前。
const WORKTREES_DIRECTORY: &str = "takt-worktrees";
/// 1プロジェクトで集計を保持する run の上限。takt の並列度（サーバーあたり数件）に対して十分に
/// 大きく、run 詳細を開いた run が増え続けても保持量が上限で止まるようにします。
const MAX_TRACKED_RUNS: usize = 32;
/// 一覧の run の要約に使う、タスクの本文の1行目の文字数の上限（takt と同じ）。
const TASK_SUMMARY_CHARS: usize = 80;
/// ログの末尾として保持する記録の件数。
const LOG_TAIL_RECORDS: usize = 20;
/// run 詳細の追記の配信のために、番号付きで保持する行の上限。画面が保持する行の上限と同じです。
/// 利用者の位置がこれより古い行を指すときは、続きを示せないため全体を置き換えます。
const LOG_UPDATE_BUFFER_RECORDS: usize = 200;

/// 世代の初期値はプロセスの開始時刻（ミリ秒）から作り、backend を起動し直しても前のプロセスの
/// 世代と重ならないようにします。
static EPOCH_BASE: OnceLock<u64> = OnceLock::new();
static NEXT_EPOCH: AtomicU64 = AtomicU64::new(0);

/// プロセスの中で重ならない新しい世代を返す。
fn fresh_epoch() -> u64 {
  let base = *EPOCH_BASE.get_or_init(|| {
    SystemTime::now()
      .duration_since(UNIX_EPOCH)
      .map(|elapsed| u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX))
      .unwrap_or_default()
  });
  base.saturating_add(NEXT_EPOCH.fetch_add(1, Ordering::Relaxed))
}

/// 利用者が前回受け取った行の位置（世代と最後の行の番号）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LogCursor {
  pub epoch:    u64,
  pub sequence: u64,
}

/// 番号付きのログの1行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogLine {
  pub sequence: u64,
  pub text:     String,
}

/// run 詳細の追記分。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunUpdates {
  /// 行の番号の世代。
  pub epoch:    u64,
  /// 真なら `lines` で全体を置き換え、偽なら前回の続きとして足す。
  pub reset:    bool,
  pub lines:    Vec<LogLine>,
  pub activity: SessionActivity,
}

/// 公開射影済みの本体ログの記録（issue #80 A1 の v1 窓の1件）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicRecord {
  pub sequence:         u64,
  pub source:           String,
  pub filename:         String,
  pub kind:             String,
  pub recorded_at:      Option<DateTime<Utc>>,
  pub time_approximate: bool,
  pub step:             Option<String>,
  pub iteration:        Option<i32>,
  /// 伏せ済みの記録の JSON 文字列。
  pub json:             String,
  pub truncated:        bool,
}

/// run 詳細の追記分（v1。記録の窓）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunUpdatesV1 {
  pub epoch:    u64,
  pub reset:    bool,
  pub records:  Vec<PublicRecord>,
  pub oldest:   u64,
  pub next:     u64,
  pub omitted:  bool,
  pub activity: SessionActivity,
}

/// v1 の窓と応答に収める記録の上限（件数）。
const V1_WINDOW_RECORDS: usize = 200;
/// v1 の窓に保持する記録の上限（件数）。窓より多く保持し、差分の判定に使います。
const V1_KEPT_RECORDS: usize = 400;
/// v1 の窓のバイト予算（512 KiB から応答枠 4 KiB を引いた 508 KiB）。
const V1_WINDOW_BYTES: usize = 508 * 1024;
/// 1件の記録の符号化の上限（包みを含む16 KiB）。
const V1_RECORD_MAX_BYTES: usize = 16 * 1024;
/// 1件の記録の JSON の上限（16 KiB の枠から包みの分を引いた値）。
const V1_RECORD_JSON_BYTES: usize = 16 * 1024 - 512;

/// varint のバイト数。
pub(crate) fn varint_len(mut value: u64) -> usize {
  let mut len = 1;
  while value >= 0x80 {
    value >>= 7;
    len += 1;
  }
  len
}

impl PublicRecord {
  /// BFF が返す JSON での、この記録1件のバイト数。生成コードの toJSON と同じ項目だけを
  /// 同じ値で出し、`wire_size` の桁も含めて数えます（並びは長さに影響しません）。
  fn json_len(&self, wire_size: usize) -> usize {
    let mut map = serde_json::Map::new();
    if !self.source.is_empty() {
      map.insert("source".to_owned(), Value::String(self.source.clone()));
    }
    if !self.filename.is_empty() {
      map.insert("filename".to_owned(), Value::String(self.filename.clone()));
    }
    if !self.kind.is_empty() {
      map.insert("kind".to_owned(), Value::String(self.kind.clone()));
    }
    if let Some(recorded_at) = self.recorded_at {
      map.insert(
        "recordedAt".to_owned(),
        Value::String(recorded_at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)),
      );
    }
    if self.time_approximate {
      map.insert("timeApproximate".to_owned(), Value::Bool(true));
    }
    if let Some(step) = self.step.as_deref().filter(|step| !step.is_empty()) {
      map.insert("step".to_owned(), Value::String(step.to_owned()));
    }
    if let Some(iteration) = self.iteration {
      map.insert("iteration".to_owned(), Value::from(iteration));
    }
    if self.sequence != 0 {
      map.insert("sequence".to_owned(), Value::from(self.sequence));
    }
    if !self.json.is_empty() {
      map.insert("redactedJson".to_owned(), Value::String(self.json.clone()));
    }
    if self.truncated {
      map.insert("truncated".to_owned(), Value::Bool(true));
    }
    if wire_size != 0 {
      map.insert("wireSize".to_owned(), Value::from(wire_size));
    }
    serde_json::to_string(&Value::Object(map)).map_or(usize::MAX, |text| text.len())
  }

  /// protobuf での、この記録1件のメッセージのバイト数（`wire_size` の値を含みます）。
  fn proto_len(&self, wire_size: usize) -> usize {
    use prost::Message as _;
    let proto = crate::takt_dash::v1::RunLogRecord {
      source:           self.source.clone(),
      filename:         self.filename.clone(),
      kind:             self.kind.clone(),
      recorded_at:      self.recorded_at.map(|time| prost_types::Timestamp {
        seconds: time.timestamp(),
        nanos:   time.timestamp_subsec_nanos() as i32,
      }),
      time_approximate: self.time_approximate,
      step:             self.step.clone().unwrap_or_default(),
      iteration:        self.iteration,
      sequence:         i64::try_from(self.sequence).unwrap_or(i64::MAX),
      redacted_json:    self.json.clone(),
      truncated:        self.truncated,
      wire_size:        i64::try_from(wire_size).unwrap_or(i64::MAX),
    };
    proto.encoded_len()
  }

  /// 送信の大きさ。protobuf の符号化長と、BFF の JSON（区切り1バイトを含む）の
  /// 大きい側です。自身の `wire_size` の桁で両方が変わるため、値が安定するまで繰り返します。
  pub fn wire_size(&self) -> usize {
    let mut size = 0usize;
    loop {
      let next = self.proto_len(size).max(self.json_len(size) + 1);
      if next == size {
        return size;
      }
      size = next;
    }
  }

  /// 窓の予算判定に使う JSON 側の大きさ（配列の区切りを含む）。
  fn json_cost(&self) -> usize {
    self.json_len(self.wire_size()) + 1
  }

  /// 窓の予算判定に使う protobuf 側の大きさ（応答の中のタグと長さの接頭辞を含む）。
  fn proto_cost(&self) -> usize {
    let len = self.proto_len(self.wire_size());
    len + 1 + varint_len(len as u64)
  }
}

/// run を保存場所から読めなかった理由。
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RunReadFailure {
  #[error("run は tasks.yaml の対応表にありません")]
  NotListed,
  #[error("run の保存場所が残っていません")]
  Missing,
  #[error("run を読めませんでした: {0}")]
  Unreadable(String),
  #[error("run の保存場所が許可された置き場の外にあります: {0}")]
  Rejected(String),
  #[error("run の meta.json が不正です: {0}")]
  InvalidMeta(String),
}

impl RunReadFailure {
  /// 診断へ出してよい固定の分類名。理由の本文（パスや元の文）は含めません。
  pub fn class(&self) -> &'static str {
    match self {
      | RunReadFailure::NotListed => "not_listed",
      | RunReadFailure::Missing => "missing",
      | RunReadFailure::Unreadable(_) => "unreadable",
      | RunReadFailure::Rejected(_) => "rejected",
      | RunReadFailure::InvalidMeta(_) => "invalid_meta",
    }
  }
}

/// 1回の読み取りで得た run の状態。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunLogView {
  pub status: RunStatus,
  pub workflow: Option<String>,
  pub current_step: Option<String>,
  pub current_iteration: Option<i32>,
  pub phase: Option<i32>,
  pub start_time: Option<DateTime<Utc>>,
  pub current_step_started_at: Option<DateTime<Utc>>,
  pub current_step_execution_count: Option<i32>,
  /// `meta.json` の task（タスクの本文）。
  pub task_text: Option<String>,
  /// この読み取りでディスクから読んだ本体ログのバイト数。
  pub body_log_bytes_read: u64,
  completions: Vec<StepCompletion>,
  latest_log_update: Option<DateTime<Utc>>,
  reports: Vec<ReportEntry>,
  log_tail: Vec<String>,
}

impl RunLogView {
  /// 一覧の run を作る。ステップ位置は workflow の一覧を持つ呼び出し側が補います。
  pub fn run_entry(&self, run_slug: &RunSlug, task: &TaskEntry) -> RunEntry {
    let started_at = self.started_at(Some(task));
    RunEntry {
      run_slug: run_slug.as_str().to_owned(),
      session_id: String::new(),
      task_name: task.name.clone(),
      goal_id: task.goal_id.clone(),
      summary: self.task_text.as_deref().map(|text| public_text(&task_summary(text))).unwrap_or_default(),
      status: self.status,
      current_step: self.current_step.as_deref().map(public_text),
      current_step_number: None,
      total_steps: None,
      current_iteration: self.current_iteration,
      started_at,
      current_step_started_at: self.current_step_started_at,
      last_log_at: self.resolve_last_log_at(started_at),
      steps: self
        .completions
        .iter()
        .map(|completion| RunStepEntry {
          step_name:  public_text(&completion.step),
          model:      public_text(&completion.model.clone().unwrap_or_default()),
          started_at: completion.timestamp.unwrap_or(DateTime::<Utc>::UNIX_EPOCH),
          ended_at:   None,
        })
        .collect(),
      reports: self.reports.clone(),
    }
  }

  /// run 詳細のステップの記録。takt_get_run の summary と同じく本文は持ちません。
  pub fn step_logs(&self) -> Vec<StepLogEntry> {
    self
      .completions
      .iter()
      .map(|completion| StepLogEntry {
        step_name: completion.step.clone(),
        persona:   completion.persona.clone(),
        status:    completion.status.clone(),
        content:   String::new(),
        timestamp: completion.timestamp.unwrap_or(DateTime::<Utc>::UNIX_EPOCH),
        iteration: completion.iteration,
      })
      .collect()
  }

  /// `reports/` の下のレポートの一覧（名前と大きさ）。
  pub fn reports(&self) -> &[ReportEntry] {
    &self.reports
  }

  /// 本体ログの末尾の記録を「時刻 種類 ステップ」の行にして、古い順に改行で連結したもの。
  pub fn log_tail(&self) -> String {
    self.log_tail.join("\n")
  }

  /// run の開始時刻を決める。meta.json の startTime を使い、無ければタスクの開始時刻を使います。
  /// 一覧と詳細はこの1か所を通り、開始時刻とそれに落ちる最終ログ時刻が食い違わないようにします。
  pub fn started_at(&self, task: Option<&TaskEntry>) -> Option<DateTime<Utc>> {
    self.start_time.or_else(|| task.and_then(|task| task.started_at))
  }

  /// 最終ログ時刻を決める。一覧と詳細はこの1か所を通り、無音の判定が食い違わないようにします。
  ///
  /// 時刻を持つ step_complete の最新、現在ステップの開始、ログ群の更新時刻のうち最も新しいものを
  /// 採ります。どれも無ければ run の開始時刻です。時刻を持たない step_complete は候補にしません。
  pub fn resolve_last_log_at(&self, started_at: Option<DateTime<Utc>>) -> Option<DateTime<Utc>> {
    self
      .completions
      .iter()
      .filter_map(|completion| completion.timestamp)
      .chain(self.current_step_started_at)
      .chain(self.latest_log_update)
      .max()
      .or(started_at)
  }
}

/// takt のタスク要約と同じ規則（前後の空白を除き、1行目の先頭 80 文字）で、タスクの本文を縮める。
///
/// takt は UTF-16 の単位で 80 を数えますが、ここでは文字（Unicode のスカラー値）で数えます。
/// 差が出るのは BMP の外の文字（絵文字など）を含むときだけです。1 行目が 80 文字を超えて切った
/// ときだけ、末尾に省略記号を付けます（issue #230）。1 行目だけにするのは要約で、印は付けません。
pub(crate) fn task_summary(task_text: &str) -> String {
  crate::model::truncate_chars(task_text.trim().lines().next().unwrap_or_default(), TASK_SUMMARY_CHARS)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct StepCompletion {
  step:      String,
  persona:   String,
  status:    String,
  timestamp: Option<DateTime<Utc>>,
  iteration: i32,
  /// そのステップを始めた step_start の model。
  model:     Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct StepStart {
  step:            Option<String>,
  workflow:        Option<String>,
  iteration:       Option<i64>,
  stack_depth:     Option<usize>,
  stack_root_step: Option<String>,
  /// parallel が無いか、parallel の親（`role == "parent"`）か。
  top_level:       bool,
  timestamp:       Option<DateTime<Utc>>,
  model:           Option<String>,
}

/// 1つの run の集計。本体ログの読み取り位置もここに持ちます。
#[derive(Debug)]
struct RunProgress {
  reader:        RunLogReader,
  /// 読み位置を持たない本体ログの読み始め。末尾から読む集計は、読み直しのときに自分で初期化します。
  initial_read:  InitialRead,
  /// 最初の `workflow_start` を読むまでは記録を数えない（takt と同じ）。
  active:        bool,
  completions:   Vec<StepCompletion>,
  starts:        Vec<StepStart>,
  log_tail:      VecDeque<String>,
  /// 番号付きの行。`log_tail` と同じ箇所で足し、同じ箇所で初期化します。
  lines:         VecDeque<LogLine>,
  /// `lines` の番号の世代。`lines` を初期化するたびに変えます。
  epoch:         u64,
  /// 次に足す行の番号。
  next_sequence: u64,
  last_read:     u64,
  /// v1 の窓の記録。行とは別の世代と番号で持ちます。
  v1_records:    VecDeque<PublicRecord>,
  v1_epoch:      u64,
  v1_next:       u64,
  /// v1 の記録を先頭から落としたか、読み飛ばしがあったか。
  v1_omitted:    bool,
}

impl RunProgress {
  fn new(project_cwd: PathBuf, worktrees_root: PathBuf, initial_read: InitialRead) -> Self {
    RunProgress {
      reader: RunLogReader::with_initial_read(project_cwd, worktrees_root, initial_read),
      initial_read,
      active: false,
      completions: Vec::new(),
      starts: Vec::new(),
      log_tail: VecDeque::new(),
      lines: VecDeque::new(),
      epoch: fresh_epoch(),
      next_sequence: 1,
      last_read: 0,
      v1_records: VecDeque::new(),
      v1_epoch: fresh_epoch(),
      v1_next: 1,
      v1_omitted: false,
    }
  }

  fn resolve(&self, run_slug: &RunSlug) -> Result<PathBuf, RunReadFailure> {
    match self.reader.resolve(run_slug) {
      | RunLocation::Found(run_dir) => Ok(run_dir),
      | RunLocation::Missing => Err(RunReadFailure::Missing),
      | RunLocation::NotListed => Err(RunReadFailure::NotListed),
      | RunLocation::Unreadable(reason) => Err(RunReadFailure::Unreadable(reason)),
      | RunLocation::Rejected(reason) => Err(RunReadFailure::Rejected(reason)),
    }
  }

  fn read(&mut self, run_slug: &RunSlug) -> Result<RunLogView, RunReadFailure> {
    let run_dir = self.resolve(run_slug)?;
    let meta = match self.reader.read_meta(&run_dir) {
      | MetaRead::Found(meta) => meta,
      | MetaRead::Missing => return Err(RunReadFailure::Missing),
      | MetaRead::Unreadable(reason) => return Err(RunReadFailure::Unreadable(reason)),
    };
    let status =
      meta.status.as_deref().ok_or_else(|| RunReadFailure::InvalidMeta("status がありません".to_owned())).and_then(
        |status| {
          RunStatus::try_from(status).map_err(|error| RunReadFailure::InvalidMeta(format!("status {status}: {error}")))
        },
      )?;
    let start_time = meta
      .start_time
      .as_deref()
      .map(|text| {
        DateTime::parse_from_rfc3339(text)
          .map(|time| time.with_timezone(&Utc))
          .map_err(|error| RunReadFailure::InvalidMeta(format!("startTime {text}: {error}")))
      })
      .transpose()?;
    let current_iteration = meta.current_iteration.map(|value| meta_i32(value, "currentIteration")).transpose()?;
    let phase = meta.phase.map(|value| meta_i32(value, "phase")).transpose()?;

    let body_log_bytes_read = self.ingest_body_log(&run_dir);
    let (current_step_started_at, current_step_execution_count) =
      self.current_step_start(meta.current_step.as_deref(), meta.current_iteration, meta.workflow.as_deref());
    Ok(RunLogView {
      status,
      workflow: meta.workflow,
      current_step: meta.current_step,
      current_iteration,
      phase,
      start_time,
      current_step_started_at,
      current_step_execution_count,
      task_text: meta.task,
      body_log_bytes_read,
      completions: self.completions.clone(),
      latest_log_update: self.reader.latest_log_update(&run_dir),
      reports: self
        .reader
        .list_reports(&run_dir)
        .into_iter()
        .map(|report| ReportEntry {
          filename:   report.filename,
          // ファイルの大きさが i64 を超えることは無いが、u64 からの変換を明示するため上限で止める。
          size_bytes: i64::try_from(report.size_bytes).unwrap_or(i64::MAX),
        })
        .collect(),
      log_tail: self.log_tail.iter().cloned().collect(),
    })
  }

  /// 本体ログの追記分を集計へ取り込み、読んだバイト数を返す。
  fn ingest_body_log(&mut self, run_dir: &Path) -> u64 {
    // 読み取り層はファイルの縮小や置き換えで読み位置を捨て、読み直す。先頭から読む集計は、先頭の
    // workflow_start で初期化される。末尾から読む集計は workflow_start を読まないことがあるため、
    // 読み直したときは記録を取り込む前に自分で初期化する。
    //
    // 本体ログが複数ある run で、どれかのファイルを読み位置なしで読んだ（新しく現れた、縮んだ、
    // 置き換わった）ときは、集計全体を初期化する。ほかのファイルは読み位置が末尾にあり、そのまま
    // では集計に戻らないため、全ファイルの読み位置を捨てて同じ呼び出しの中で読み直す。こうして
    // 集計は、新しく作った取っ手が読む結果と同じになる。
    let tail = matches!(self.initial_read, InitialRead::Tail(_));
    let had_positions = self.reader.has_body_log_positions();
    let mut body_log = self.reader.read_body_log(run_dir);
    if tail && body_log.restarted && had_positions {
      self.reader.forget_body_log_positions();
      let first_bytes = body_log.bytes_read;
      body_log = self.reader.read_body_log(run_dir);
      body_log.bytes_read += first_bytes;
    }
    if tail && body_log.restarted {
      self.active = false;
      self.completions.clear();
      self.starts.clear();
      self.clear_log_lines();
    }
    // 末尾から読み始めた場合は、範囲より前にある workflow_start を読めないため、ここから数える。
    if body_log.skipped_head {
      self.active = true;
      self.v1_omitted = true;
    }
    if body_log.skipped > 0 {
      self.v1_omitted = true;
    }
    for (record, filename) in body_log.records.iter().zip(body_log.record_files.iter()) {
      self.ingest(record);
      self.push_v1_record(record, filename, "body");
    }
    // 付随・セッションの入口の記録も、同じ窓へ同じ公開射影で足します（issue #80 A1）。
    // 解釈できずに飛ばした行は、本体ログと同じく省略の印を立てます。
    let session = self.reader.read_session_records(run_dir);
    if session.skipped > 0 {
      self.v1_omitted = true;
    }
    for record in &session.records {
      self.push_v1_record(&record.record, &record.filename, record.source);
    }
    body_log.bytes_read
  }

  /// 記録を v1 の窓の記録として足す。本体は `ingest` の後に呼び、世代の初期化
  /// （workflow_start）を受けた直後の記録から新しい世代に入ります。
  fn push_v1_record(&mut self, record: &Value, filename: &str, source: &str) {
    let kind = record
      .get("type")
      .and_then(Value::as_str)
      .or_else(|| record.get("event").and_then(|event| event.get("type")).and_then(Value::as_str))
      .or_else(|| record.get("event_type").and_then(Value::as_str))
      .or_else(|| record.get("kind").and_then(Value::as_str))
      .or_else(|| {
        // 使用量の行は種類の項目を持たないため、使用量の項目から判定します。
        (record.get("usage").is_some() || record.get("usage_missing").is_some()).then_some("usage")
      })
      .unwrap_or("unknown")
      .to_owned();
    let recorded_at = record_time(record);
    // 公開記録の JSON は、既知のキーだけで組み直してから文字列にします（issue #80 A1）。
    let mut projected = record.clone();
    crate::run_log::project_known_fields(&mut projected);
    let mut json = serde_json::to_string(&projected).unwrap_or_else(|_| "{}".to_owned());
    let mut truncated = false;
    if json.len() > V1_RECORD_JSON_BYTES {
      let mut note = serde_json::Map::new();
      note.insert("type".to_owned(), Value::String(kind.clone()));
      if let Some(timestamp) = record.get("timestamp").cloned() {
        note.insert("timestamp".to_owned(), timestamp);
      }
      note.insert("note".to_owned(), Value::String("記録が大きいため省略しました".to_owned()));
      json = Value::Object(note).to_string();
      truncated = true;
    }
    let sequence = self.v1_next;
    self.v1_next += 1;
    let mut public = PublicRecord {
      sequence,
      source: source.to_owned(),
      filename: filename.to_owned(),
      kind,
      recorded_at,
      time_approximate: recorded_at.is_none(),
      step: record.get("step").and_then(Value::as_str).map(str::to_owned),
      iteration: record.get("iteration").and_then(Value::as_i64).and_then(|iteration| i32::try_from(iteration).ok()),
      json,
      truncated,
    };
    // 包みを含めた符号化が1件の上限（16 KiB）を超える記録は、固定の切詰め注記だけにします。
    if public.wire_size() > V1_RECORD_MAX_BYTES {
      let mut note = serde_json::Map::new();
      note.insert("type".to_owned(), Value::String(public.kind.clone()));
      if let Some(timestamp) = record.get("timestamp").cloned() {
        note.insert("timestamp".to_owned(), timestamp);
      }
      note.insert("note".to_owned(), Value::String("記録が大きいため省略しました".to_owned()));
      public.json = Value::Object(note).to_string();
      public.truncated = true;
    }
    self.v1_records.push_back(public);
    while self.v1_records.len() > V1_KEPT_RECORDS {
      self.v1_records.pop_front();
      self.v1_omitted = true;
    }
  }

  /// v1 の窓を読む。`after` が同じ世代の範囲内にあれば差分を、無ければ現在の窓全体を
  /// reset として返します。窓は 508 KiB と 200 件の両方に収まる最大の連続した末尾です。
  fn read_updates_v1(&mut self, run_slug: &RunSlug, after: Option<LogCursor>) -> Result<RunUpdatesV1, RunReadFailure> {
    let run_dir = self.resolve(run_slug)?;
    self.ingest_body_log(&run_dir);
    let activity = self.reader.read_session_activity(&run_dir);
    // 窓は、protobuf と BFF の JSON の両方で記録の予算（508 KiB）に収まる最大の連続した
    // 末尾です。JSON 側は配列の括弧の分を差し引いて判定します。
    let mut window: Vec<PublicRecord> = Vec::new();
    let mut json_bytes = 0usize;
    let mut proto_bytes = 0usize;
    for record in self.v1_records.iter().rev() {
      if window.len() >= V1_WINDOW_RECORDS
        || json_bytes + record.json_cost() > V1_WINDOW_BYTES - 1
        || proto_bytes + record.proto_cost() > V1_WINDOW_BYTES
      {
        break;
      }
      json_bytes += record.json_cost();
      proto_bytes += record.proto_cost();
      window.push(record.clone());
    }
    window.reverse();
    let trimmed = window.len() < self.v1_records.len();
    let latest = self.v1_next - 1;
    let continued = after.filter(|cursor| {
      cursor.epoch == self.v1_epoch
        && cursor.sequence <= latest
        && self
          .v1_records
          .front()
          .is_none_or(|first| cursor.sequence + 1 >= first.sequence || cursor.sequence >= latest)
    });
    match continued {
      | Some(cursor) => {
        let diff: Vec<PublicRecord> =
          self.v1_records.iter().filter(|record| record.sequence > cursor.sequence).cloned().collect();
        let diff_json: usize = diff.iter().map(|record| record.json_cost()).sum();
        let diff_proto: usize = diff.iter().map(|record| record.proto_cost()).sum();
        if diff.len() > V1_WINDOW_RECORDS || diff_json > V1_WINDOW_BYTES - 1 || diff_proto > V1_WINDOW_BYTES {
          Ok(RunUpdatesV1 {
            epoch: self.v1_epoch,
            reset: true,
            oldest: window.first().map_or(1, |record| record.sequence),
            next: window.last().map_or(0, |record| record.sequence),
            omitted: self.v1_omitted || trimmed,
            records: window,
            activity,
          })
        } else {
          Ok(RunUpdatesV1 {
            epoch: self.v1_epoch,
            reset: false,
            oldest: diff.first().map_or(cursor.sequence + 1, |record| record.sequence),
            next: diff.last().map_or(cursor.sequence, |record| record.sequence),
            // 同じ世代の欠落注記は、空差分でも取り消しません。
            omitted: self.v1_omitted || trimmed,
            records: diff,
            activity,
          })
        }
      },
      | None => Ok(RunUpdatesV1 {
        epoch: self.v1_epoch,
        reset: true,
        oldest: window.first().map_or(1, |record| record.sequence),
        next: window.last().map_or(0, |record| record.sequence),
        omitted: self.v1_omitted || trimmed,
        records: window,
        activity,
      }),
    }
  }

  /// 本体ログの追記分を取り込み、`after` の続きの行とセッションログの活動の印を返す。
  ///
  /// `after` が無い、世代が違う、番号がこの世代の範囲に無い、または保持している行より古い行を
  /// 指すときは、続きを示せないため `reset` を立て、`log_tail` と同じ末尾の行を返します。
  fn read_updates(&mut self, run_slug: &RunSlug, after: Option<LogCursor>) -> Result<RunUpdates, RunReadFailure> {
    let run_dir = self.resolve(run_slug)?;
    self.ingest_body_log(&run_dir);
    let activity = self.reader.read_session_activity(&run_dir);
    let continued = after.filter(|cursor| self.continues_from(*cursor));
    let lines = match continued {
      | Some(cursor) => self.lines.iter().filter(|line| line.sequence > cursor.sequence).cloned().collect(),
      | None => self.lines.iter().skip(self.lines.len().saturating_sub(LOG_TAIL_RECORDS)).cloned().collect(),
    };
    Ok(RunUpdates { epoch: self.epoch, reset: continued.is_none(), lines, activity })
  }

  /// `cursor` の後の行を、取りこぼしなく今の行から選べるか。
  fn continues_from(&self, cursor: LogCursor) -> bool {
    let latest = self.next_sequence - 1;
    let oldest_kept = self.lines.front().map_or(self.next_sequence, |line| line.sequence);
    cursor.epoch == self.epoch && cursor.sequence <= latest && cursor.sequence + 1 >= oldest_kept
  }

  /// ログの行を初期化する。番号付きの行も同時に捨て、世代を変える。v1 の窓も同じ
  /// タイミングで世代を変えます。
  fn clear_log_lines(&mut self) {
    self.log_tail.clear();
    self.lines.clear();
    self.epoch = fresh_epoch();
    self.v1_records.clear();
    self.v1_epoch = fresh_epoch();
    self.v1_next = 1;
    self.v1_omitted = false;
  }

  fn ingest(&mut self, record: &Value) {
    if record.get("type").and_then(Value::as_str) == Some("workflow_start") {
      self.clear_log_lines();
    }
    self.push_log_tail(record);
    match record.get("type").and_then(Value::as_str) {
      | Some("workflow_start") => {
        self.active = true;
        self.completions.clear();
        self.starts.clear();
      },
      | Some("step_start") if self.active => self.starts.push(StepStart::from_record(record)),
      | Some("step_complete") if self.active => {
        let mut completion = StepCompletion::from_record(record);
        completion.model = self.start_model(&completion.step, record.get("iteration").and_then(Value::as_i64));
        self.completions.push(completion);
      },
      | _ => {},
    }
  }

  /// step_complete より前で最も新しい、同じ step（両方が iteration を持てば同じ iteration）の
  /// step_start の model。
  fn start_model(&self, step: &str, iteration: Option<i64>) -> Option<String> {
    self
      .starts
      .iter()
      .rev()
      .find(|start| {
        start.step.as_deref() == Some(step)
          && start.iteration.zip(iteration).is_none_or(|(started, completed)| started == completed)
      })
      .and_then(|start| start.model.clone())
  }

  /// 記録を「時刻 種類 ステップ」の1行にしてログの末尾へ足す。無い部分は省き、種類の無い記録は
  /// 足しません。
  fn push_log_tail(&mut self, record: &Value) {
    let Some(kind) = record.get("type").and_then(Value::as_str) else {
      return;
    };
    let line =
      [record.get("timestamp").and_then(Value::as_str), Some(kind), record.get("step").and_then(Value::as_str)]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" ");
    if self.log_tail.len() == LOG_TAIL_RECORDS {
      self.log_tail.pop_front();
    }
    self.log_tail.push_back(line.clone());
    if self.lines.len() == LOG_UPDATE_BUFFER_RECORDS {
      self.lines.pop_front();
    }
    self.lines.push_back(LogLine { sequence: self.next_sequence, text: line });
    self.next_sequence += 1;
  }

  /// 現在ステップの開始時刻と実行回数を、takt_get_run と同じ規則で求める。
  ///
  /// 最上位（stack の深さ 1 以下、parallel の子でない）の同名・同 workflow の step_start を
  /// 数え、開始時刻はそのうち現在の iteration のものです。該当が無く、最後の step_start が
  /// 入れ子の中で外側の step が現在ステップなら、その step_start を使います。
  fn current_step_start(
    &self,
    current_step: Option<&str>,
    current_iteration: Option<i64>,
    workflow: Option<&str>,
  ) -> (Option<DateTime<Utc>>, Option<i32>) {
    let Some(current_step) = current_step else {
      return (None, None);
    };
    if self.starts.is_empty() {
      return (None, None);
    }
    let mut count = 0;
    let mut started_at = None;
    for start in &self.starts {
      let matches = start.step.as_deref() == Some(current_step)
        && start.workflow.as_deref().is_none_or(|start_workflow| Some(start_workflow) == workflow)
        && start.stack_depth.is_none_or(|depth| depth <= 1)
        && start.top_level;
      if matches {
        count += 1;
        if start.iteration == current_iteration {
          started_at = start.timestamp;
        }
      }
    }
    if started_at.is_none() {
      let leaf = self.starts.iter().rev().find(|start| start.top_level);
      if let Some(leaf) = leaf.filter(|leaf| {
        leaf.stack_depth.is_some_and(|depth| depth > 1) && leaf.stack_root_step.as_deref() == Some(current_step)
      }) {
        started_at = leaf.timestamp;
        count = self.starts.iter().filter(|start| start.step == leaf.step && start.workflow == leaf.workflow).count();
      }
    }
    (started_at, Some(i32::try_from(count).unwrap_or(i32::MAX)))
  }
}

fn meta_i32(value: i64, key: &str) -> Result<i32, RunReadFailure> {
  i32::try_from(value).map_err(|_| RunReadFailure::InvalidMeta(format!("{key} が i32 の範囲外です: {value}")))
}

/// 本体ログの時刻を読む。本体ログは takt が書く外部の記録なので、読めない時刻はその記録の
/// 時刻が無いものとして扱い、run 全体の読み取りは止めません。
fn record_time(record: &Value) -> Option<DateTime<Utc>> {
  let text = record.get("timestamp").and_then(Value::as_str)?;
  DateTime::parse_from_rfc3339(text).ok().map(|time| time.with_timezone(&Utc))
}

fn record_string(record: &Value, key: &str) -> Option<String> {
  record.get(key).and_then(Value::as_str).map(str::to_owned)
}

impl StepCompletion {
  fn from_record(record: &Value) -> Self {
    StepCompletion {
      step:      record_string(record, "step").unwrap_or_default(),
      persona:   record_string(record, "persona").unwrap_or_default(),
      status:    record_string(record, "status").unwrap_or_default(),
      timestamp: record_time(record),
      model:     None,
      iteration: record
        .get("iteration")
        .and_then(Value::as_i64)
        .and_then(|iteration| i32::try_from(iteration).ok())
        .unwrap_or_default(),
    }
  }
}

impl StepStart {
  fn from_record(record: &Value) -> Self {
    let stack = record.get("stack").and_then(Value::as_array);
    let top_level = match record.get("parallel") {
      | None | Some(Value::Null) => true,
      | Some(parallel) => parallel.get("role").and_then(Value::as_str) == Some("parent"),
    };
    StepStart {
      step: record_string(record, "step"),
      workflow: record_string(record, "workflow"),
      iteration: record.get("iteration").and_then(Value::as_i64),
      stack_depth: stack.map(Vec::len),
      stack_root_step: stack.and_then(|stack| stack.first()).and_then(|root| record_string(root, "step")),
      top_level,
      timestamp: record_time(record),
      model: record_string(record, "model"),
    }
  }
}

/// 1プロジェクトの run の集計。プロジェクトの cwd と、run ごとの集計を持ちます。
///
/// v0 と詳細が使う従来の集計と、v1（記録の窓）の集計は別の表で持ちます（issue #80 A1）。
/// 保持の上限は用途ごとに32件で、片方の読みがもう片方の窓を追い出すことはありません。
/// v1 の入場と lease は grpc 側が用途別の表に合わせて管理し、その保護対象を共有の
/// 集合で受け取って、追い出しと整理でも保護します。
#[derive(Debug)]
pub struct ProjectRunLogs {
  project_cwd:    PathBuf,
  worktrees_root: PathBuf,
  initial_read:   InitialRead,
  runs:           BTreeMap<RunSlug, RunProgress>,
  v1_runs:        BTreeMap<RunSlug, RunProgress>,
  read_sequence:  u64,
  /// v1 の閲覧保護の対象（grpc 側の入場・lease と共有する集合）。入っている run の
  /// v1 集計は、追い出しと整理の対象にしません。
  v1_protected:   Option<Arc<Mutex<HashSet<RunSlug>>>>,
}

/// takt が既定で worktree を置く場所（`<cwd>/../takt-worktrees`）。
fn worktrees_root(project_cwd: &Path) -> PathBuf {
  project_cwd.join("..").join(WORKTREES_DIRECTORY)
}

impl ProjectRunLogs {
  /// プロジェクトの cwd から、本体ログを先頭から読む集計を作る。worktree の置き場は takt
  /// の既定（`<cwd>/../takt-worktrees`）です。
  pub fn new(project_cwd: PathBuf) -> Self {
    Self::with_initial_read(project_cwd, InitialRead::Start)
  }

  /// 読み位置を持たない本体ログの読み始めを指定して集計を作る。
  pub fn with_initial_read(project_cwd: PathBuf, initial_read: InitialRead) -> Self {
    let worktrees_root = worktrees_root(&project_cwd);
    ProjectRunLogs {
      project_cwd,
      worktrees_root,
      initial_read,
      runs: BTreeMap::new(),
      v1_runs: BTreeMap::new(),
      read_sequence: 0,
      v1_protected: None,
    }
  }

  /// v1 の閲覧保護の集合を取り付ける。既に取り付けてある場合はそのままにします。
  pub fn install_v1_protected(&mut self, protected: Arc<Mutex<HashSet<RunSlug>>>) {
    if self.v1_protected.is_none() {
      self.v1_protected = Some(protected);
    }
  }

  /// 現在の閲覧保護の写しを返す。取り付けてなければ空です。
  fn v1_protected_snapshot(&self) -> HashSet<RunSlug> {
    self
      .v1_protected
      .as_ref()
      .and_then(|protected| protected.lock().ok())
      .map(|protected| protected.clone())
      .unwrap_or_default()
  }

  /// run を読み、前回の続きを集計へ足して現在の状態を返す。
  pub fn read(&mut self, run_slug: &RunSlug) -> Result<RunLogView, RunReadFailure> {
    self.with_progress(run_slug, |progress| progress.read(run_slug))
  }

  /// run の追記分を読み、`after` の続きの行と活動の印を返す。集計の取り出し方と追い出しは
  /// [`ProjectRunLogs::read`] と同じです。
  pub fn read_updates(&mut self, run_slug: &RunSlug, after: Option<LogCursor>) -> Result<RunUpdates, RunReadFailure> {
    self.with_progress(run_slug, |progress| progress.read_updates(run_slug, after))
  }

  /// run の v1 の窓を読む。集計は v0・詳細とは別の表（用途ごとに上限32件）で持ち、
  /// 従来の読みに追い出されることはありません。閲覧保護中の窓は追い出しません。
  pub fn read_updates_v1(
    &mut self,
    run_slug: &RunSlug,
    after: Option<LogCursor>,
  ) -> Result<RunUpdatesV1, RunReadFailure> {
    let protected = self.v1_protected_snapshot();
    let runs = std::mem::take(&mut self.v1_runs);
    let (result, runs) =
      self.with_progress_in(runs, run_slug, &protected, |progress| progress.read_updates_v1(run_slug, after));
    self.v1_runs = runs;
    result
  }

  /// run の集計を取り出すか作り、最後に読んだ順を記録して `read` を呼ぶ。呼んだ後に、保持する
  /// run の上限を超えた分を、最後に読んだのが古い順に捨てる。
  fn with_progress<T>(&mut self, run_slug: &RunSlug, read: impl FnOnce(&mut RunProgress) -> T) -> T {
    let runs = std::mem::take(&mut self.runs);
    let (result, runs) = self.with_progress_in(runs, run_slug, &HashSet::new(), read);
    self.runs = runs;
    result
  }

  /// 指定した表の中で集計を取り出して読み、表ごとに上限を超えた分を古い順に捨てる。
  /// `protected` に入っている run は捨てず、捨てられるものが無ければ上限を超えたままにします。
  fn with_progress_in<T>(
    &mut self,
    mut runs: BTreeMap<RunSlug, RunProgress>,
    run_slug: &RunSlug,
    protected: &HashSet<RunSlug>,
    read: impl FnOnce(&mut RunProgress) -> T,
  ) -> (T, BTreeMap<RunSlug, RunProgress>) {
    self.read_sequence += 1;
    let sequence = self.read_sequence;
    let progress = runs
      .entry(run_slug.clone())
      .or_insert_with(|| RunProgress::new(self.project_cwd.clone(), self.worktrees_root.clone(), self.initial_read));
    progress.last_read = sequence;
    let result = read(progress);
    while runs.len() > MAX_TRACKED_RUNS {
      let Some(oldest) = runs
        .iter()
        .filter(|(run_slug, _)| !protected.contains(*run_slug))
        .min_by_key(|(_, progress)| progress.last_read)
        .map(|(run_slug, _)| run_slug.clone())
      else {
        break;
      };
      runs.remove(&oldest);
    }
    (result, runs)
  }

  /// 指定した run 以外の集計を捨てる。v1 の表にも同じく適用し、閲覧保護中の v1 の
  /// 窓は一覧に無くても捨てません。
  pub fn retain(&mut self, run_slugs: &[RunSlug]) {
    self.runs.retain(|run_slug, _| run_slugs.contains(run_slug));
    let protected = self.v1_protected_snapshot();
    self.v1_runs.retain(|run_slug, _| run_slugs.contains(run_slug) || protected.contains(run_slug));
  }
}

/// 非同期の処理から共有する、1プロジェクトの集計の取っ手。
pub type RunLogHandle = Arc<Mutex<ProjectRunLogs>>;

/// プロジェクトの cwd から取っ手を作る。
pub fn run_log_handle(project_cwd: PathBuf) -> RunLogHandle {
  Arc::new(Mutex::new(ProjectRunLogs::new(project_cwd)))
}

/// プロジェクトごとの集計の取っ手と、それぞれを作ったときの cwd。
///
/// 取っ手は作ったときの cwd の保存場所だけを読むため、cwd が変わったプロジェクトは作り直します。
/// Poller と GetRunDetail のサービスは、それぞれ自分の表を持ちます。既定の表は本体ログを先頭から
/// 読み、run 詳細の表は [`RunLogHandles::with_initial_read`] で末尾から読みます。
#[derive(Debug)]
pub struct RunLogHandles<K> {
  handles:      BTreeMap<K, (PathBuf, RunLogHandle)>,
  initial_read: InitialRead,
}

impl<K> Default for RunLogHandles<K> {
  fn default() -> Self {
    Self::with_initial_read(InitialRead::Start)
  }
}

impl<K> RunLogHandles<K> {
  /// 作る取っ手が、読み位置を持たない本体ログを `initial_read` に従って読む表を作る。
  pub fn with_initial_read(initial_read: InitialRead) -> Self {
    RunLogHandles { handles: BTreeMap::new(), initial_read }
  }
}

impl<K: Ord + Clone> RunLogHandles<K> {
  /// プロジェクトの取っ手を返す。初めてのプロジェクトと、cwd が変わったプロジェクトは作り直します。
  pub fn handle_for(&mut self, key: &K, cwd: &Path) -> RunLogHandle {
    match self.handles.get(key) {
      | Some((known_cwd, handle)) if known_cwd == cwd => handle.clone(),
      | _ => {
        let handle = Arc::new(Mutex::new(ProjectRunLogs::with_initial_read(cwd.to_path_buf(), self.initial_read)));
        self.handles.insert(key.clone(), (cwd.to_path_buf(), handle.clone()));
        handle
      },
    }
  }

  /// プロジェクトの取っ手を捨てる。
  pub fn remove<Q>(&mut self, key: &Q)
  where
    K: Borrow<Q>,
    Q: Ord + ?Sized, {
    self.handles.remove(key);
  }

  /// `keep` が真のプロジェクトの取っ手だけを残す。
  pub fn retain(&mut self, mut keep: impl FnMut(&K) -> bool) {
    self.handles.retain(|key, _| keep(key));
  }
}

/// 読み取り層を別スレッドで呼び、run を読む。
pub async fn read_run(handle: &RunLogHandle, run_slug: RunSlug) -> Result<RunLogView, RunReadFailure> {
  let handle = handle.clone();
  tokio::task::spawn_blocking(move || {
    let mut logs =
      handle.lock().map_err(|error| RunReadFailure::Unreadable(format!("集計を取得できません: {error}")))?;
    logs.read(&run_slug)
  })
  .await
  .map_err(|error| RunReadFailure::Unreadable(format!("読み取りのスレッドが終了しました: {error}")))?
}

/// 読み取り層を別スレッドで呼び、run 詳細の追記分を読む。
pub async fn read_run_updates(
  handle: &RunLogHandle,
  run_slug: RunSlug,
  after: Option<LogCursor>,
) -> Result<RunUpdates, RunReadFailure> {
  let handle = handle.clone();
  tokio::task::spawn_blocking(move || {
    let mut logs =
      handle.lock().map_err(|error| RunReadFailure::Unreadable(format!("集計を取得できません: {error}")))?;
    logs.read_updates(&run_slug, after)
  })
  .await
  .map_err(|error| RunReadFailure::Unreadable(format!("読み取りのスレッドが終了しました: {error}")))?
}

/// 読み取り層を別スレッドで呼び、run の v1 の窓を読む。閲覧保護の集合があれば、
/// 集計へ取り付けてから読みます。
pub async fn read_run_updates_v1(
  handle: &RunLogHandle,
  run_slug: RunSlug,
  after: Option<LogCursor>,
  protected: Option<Arc<Mutex<HashSet<RunSlug>>>>,
) -> Result<RunUpdatesV1, RunReadFailure> {
  let handle = handle.clone();
  tokio::task::spawn_blocking(move || {
    let mut logs =
      handle.lock().map_err(|error| RunReadFailure::Unreadable(format!("集計を取得できません: {error}")))?;
    if let Some(protected) = protected {
      logs.install_v1_protected(protected);
    }
    logs.read_updates_v1(&run_slug, after)
  })
  .await
  .map_err(|error| RunReadFailure::Unreadable(format!("読み取りのスレッドが終了しました: {error}")))?
}

/// 別スレッドで、指定した run 以外の集計を捨てる。
pub async fn retain_runs(handle: &RunLogHandle, run_slugs: Vec<RunSlug>) {
  let handle = handle.clone();
  let result = tokio::task::spawn_blocking(move || {
    let mut logs = handle.lock().map_err(|error| format!("集計を取得できません: {error}"))?;
    logs.retain(&run_slugs);
    Ok::<(), String>(())
  })
  .await
  .map_err(|error| format!("整理のスレッドが終了しました: {error}"))
  .and_then(|result| result);
  if let Err(error) = result {
    tracing::warn!(error = %error, "run の集計の整理を完了できませんでした。");
  }
}

/// 別スレッドで run の場所を解決し、`reports/` の下のレポートの本文を先頭から `max_bytes`
/// まで読む。
pub async fn read_report_content(
  project_cwd: PathBuf,
  run_slug: RunSlug,
  filename: ReportFilename,
  max_bytes: u64,
) -> Result<ContentRead, RunReadFailure> {
  tokio::task::spawn_blocking(move || {
    let reader = RunLogReader::new(project_cwd.clone(), worktrees_root(&project_cwd));
    match reader.resolve(&run_slug) {
      | RunLocation::Found(run_dir) => Ok(run_log::read_report(&run_dir, &filename, max_bytes)),
      | RunLocation::Missing => Err(RunReadFailure::Missing),
      | RunLocation::NotListed => Err(RunReadFailure::NotListed),
      | RunLocation::Unreadable(reason) => Err(RunReadFailure::Unreadable(reason)),
      | RunLocation::Rejected(reason) => Err(RunReadFailure::Rejected(reason)),
    }
  })
  .await
  .map_err(|error| RunReadFailure::Unreadable(format!("読み取りのスレッドが終了しました: {error}")))?
}

/// 別スレッドで、プロジェクト側の `interventions.jsonl` から run の指示書を読む。
pub async fn read_run_instructions(
  project_cwd: PathBuf,
  run_slug: RunSlug,
) -> Result<Vec<Instruction>, RunReadFailure> {
  tokio::task::spawn_blocking(move || match run_log::read_instructions(&project_cwd, &run_slug) {
    | InstructionsRead::Found(instructions) => Ok(instructions),
    | InstructionsRead::Unreadable(reason) => Err(RunReadFailure::Unreadable(reason)),
  })
  .await
  .map_err(|error| RunReadFailure::Unreadable(format!("読み取りのスレッドが終了しました: {error}")))?
}

/// 別スレッドで、プロジェクト側の `interventions.jsonl` から指定した ID の指示書の本文を、先頭から
/// `max_bytes` まで読む。
///
/// レポートの読み取り（[`read_report_content`]）と同じく、run の保存場所を解決できない
/// （対応表に無い・対応表を読めない）場合は失敗として返し、呼び出し側が takt_get_run へ
/// 切り替えられるようにします。
pub async fn read_instruction_body(
  project_cwd: PathBuf,
  run_slug: RunSlug,
  instruction_id: InstructionId,
  max_bytes: u64,
) -> Result<ContentRead, RunReadFailure> {
  tokio::task::spawn_blocking(move || {
    let reader = RunLogReader::new(project_cwd.clone(), worktrees_root(&project_cwd));
    match reader.resolve(&run_slug) {
      | RunLocation::NotListed => Err(RunReadFailure::NotListed),
      | RunLocation::Unreadable(reason) => Err(RunReadFailure::Unreadable(reason)),
      | _ => Ok(run_log::read_instruction_content(&project_cwd, &run_slug, instruction_id, max_bytes)),
    }
  })
  .await
  .map_err(|error| RunReadFailure::Unreadable(format!("読み取りのスレッドが終了しました: {error}")))?
}
