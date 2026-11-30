//! run の集計で使う値の型（行の位置・行・応答・公開記録・失敗）と、ステップの
//! 記録の型、記録から値を取り出す補助。

use chrono::{DateTime, Utc};
use serde_json::Value;

use super::TASK_SUMMARY_CHARS;
use crate::{
  domain::RunSlug,
  model::{ReportEntry, RunEntry, RunStatus, RunStepEntry, StepLogEntry, TaskEntry},
  run_log::{mask_text, public_text, SessionActivity},
};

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
pub(super) const V1_WINDOW_RECORDS: usize = 200;
/// v1 の窓に保持する記録の上限（件数）。窓より多く保持し、差分の判定に使います。
pub(super) const V1_KEPT_RECORDS: usize = 400;
/// v1 の窓のバイト予算（512 KiB から応答枠 4 KiB を引いた 508 KiB）。
pub(super) const V1_WINDOW_BYTES: usize = 508 * 1024;
/// 1件の記録の符号化の上限（包みを含む16 KiB）。
pub(super) const V1_RECORD_MAX_BYTES: usize = 16 * 1024;
/// 1件の記録の JSON の上限（16 KiB の枠から包みの分を引いた値）。
pub(super) const V1_RECORD_JSON_BYTES: usize = 16 * 1024 - 512;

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
  pub(super) fn json_cost(&self) -> usize {
    self.json_len(self.wire_size()) + 1
  }

  /// 窓の予算判定に使う protobuf 側の大きさ（応答の中のタグと長さの接頭辞を含む）。
  pub(super) fn proto_cost(&self) -> usize {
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
  pub(super) completions: Vec<StepCompletion>,
  pub(super) latest_log_update: Option<DateTime<Utc>>,
  pub(super) reports: Vec<ReportEntry>,
  pub(super) log_tail: Vec<String>,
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
      // 要約は、全文へ先に公開射影（伏せ）を掛けてから、1行・文字数の上限で
      // 縮めます。切詰めの境界で伏せの判定に必要な部分が先に失われないように
      // するためです。
      summary: self.task_text.as_deref().map(|text| public_text(&task_summary(&mask_text(text)))).unwrap_or_default(),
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
pub(super) struct StepCompletion {
  pub(super) step:      String,
  pub(super) persona:   String,
  pub(super) status:    String,
  pub(super) timestamp: Option<DateTime<Utc>>,
  pub(super) iteration: i32,
  /// そのステップを始めた step_start の model。
  pub(super) model:     Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct StepStart {
  pub(super) step:            Option<String>,
  pub(super) workflow:        Option<String>,
  pub(super) iteration:       Option<i64>,
  pub(super) stack_depth:     Option<usize>,
  pub(super) stack_root_step: Option<String>,
  /// parallel が無いか、parallel の親（`role == "parent"`）か。
  pub(super) top_level:       bool,
  pub(super) timestamp:       Option<DateTime<Utc>>,
  pub(super) model:           Option<String>,
}

pub(super) fn meta_i32(value: i64, key: &str) -> Result<i32, RunReadFailure> {
  i32::try_from(value).map_err(|_| RunReadFailure::InvalidMeta(format!("{key} が i32 の範囲外です: {value}")))
}

/// 本体ログの時刻を読む。本体ログは takt が書く外部の記録なので、読めない時刻はその記録の
/// 時刻が無いものとして扱い、run 全体の読み取りは止めません。
pub(super) fn record_time(record: &Value) -> Option<DateTime<Utc>> {
  let text = record.get("timestamp").and_then(Value::as_str)?;
  DateTime::parse_from_rfc3339(text).ok().map(|time| time.with_timezone(&Utc))
}

pub(super) fn record_string(record: &Value, key: &str) -> Option<String> {
  record.get(key).and_then(Value::as_str).map(str::to_owned)
}

impl StepCompletion {
  pub(super) fn from_record(record: &Value) -> Self {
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
  pub(super) fn from_record(record: &Value) -> Self {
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
