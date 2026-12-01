//! run の集計で使う値の型（行の位置・行・応答・公開記録・失敗）と、ステップの
//! 記録の型、記録から値を取り出す補助。

use chrono::{DateTime, Utc};
use serde_json::Value;

use super::TASK_SUMMARY_CHARS;
use crate::{
  domain::RunSlug,
  model::{ReportEntry, RunEntry, RunStatus, RunStepEntry, StepLogEntry, TaskEntry},
  run_log::{mask_text, project_known_fields, public_kind, public_text, sanitize, SessionActivity},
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

/// 公開記録の入口。値はこの3つだけで、任意の文字列からは作りません
/// （承認設計の公開射影の項。issue #80 A1）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PublicSource {
  /// 本体ログ。
  Body,
  /// 付随・セッションの入口。
  Session,
  /// 遠隔の要約。
  Remote,
}

impl PublicSource {
  /// 応答へ出す固定の入口名。
  pub fn as_str(&self) -> &'static str {
    match self {
      | PublicSource::Body => "body",
      | PublicSource::Session => "session",
      | PublicSource::Remote => "remote",
    }
  }
}

/// 公開射影済みの本体ログの記録（issue #80 A1 の v1 窓の1件）。
///
/// 項目は全て非公開です。生成は共通射影の2つの入口だけに限り、読み取りは
/// アクセサを通します。任意の文字列や値から組み立てることも、外から項目を
/// 書き換えることもできません（承認設計の101–106行）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicRecord {
  sequence:         u64,
  source:           String,
  filename:         String,
  kind:             String,
  recorded_at:      Option<DateTime<Utc>>,
  time_approximate: bool,
  step:             Option<String>,
  iteration:        Option<i32>,
  /// 伏せ済みの記録の JSON 文字列。
  json:             String,
  truncated:        bool,
}

/// 詳細のステップ記録の公開形（issue #80 A1）。
///
/// 項目は全て非公開です。生成は共通射影の2つの入口（集計済みの完了記録と、
/// 遠隔の解析済み項目）だけに限ります。step の名前と状態は未確認の主張の
/// ため公開せず、欄は空にします（承認設計101行）。ペルソナへは共通の公開
/// 射影を通します。読み取りはアクセサを通します。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicStepLog {
  step_name: String,
  persona:   String,
  status:    String,
  timestamp: DateTime<Utc>,
  iteration: i32,
}

impl PublicStepLog {
  /// 集計済みの完了記録から公開形を作る。
  pub(super) fn from_completion(completion: &StepCompletion) -> Self {
    Self {
      step_name: String::new(),
      persona:   public_text(&completion.persona),
      status:    String::new(),
      timestamp: completion.timestamp.unwrap_or(DateTime::<Utc>::UNIX_EPOCH),
      iteration: completion.iteration,
    }
  }

  /// 遠隔の解析済み項目から公開形を作る。解析側で射影済みの値にも、同じ
  /// 射影をもう一度通します（射影は冪等です）。
  pub fn from_entry(entry: &StepLogEntry) -> Self {
    Self {
      step_name: String::new(),
      persona:   public_text(&entry.persona),
      status:    String::new(),
      timestamp: entry.timestamp,
      iteration: entry.iteration,
    }
  }

  pub fn step_name(&self) -> &str {
    &self.step_name
  }

  pub fn persona(&self) -> &str {
    &self.persona
  }

  pub fn status(&self) -> &str {
    &self.status
  }

  pub fn timestamp(&self) -> DateTime<Utc> {
    self.timestamp
  }

  pub fn iteration(&self) -> i32 {
    self.iteration
  }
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
  /// 本体・付随の入口の記録を共通射影で公開記録にする。種類は承認設計の固定
  /// 集合へ寄せ、特定できない記録は固定の分類と型付きの時刻だけの最小形に
  /// します。公開 JSON は既知のキーだけで組み直し、1件の上限を超える記録は
  /// 固定の切詰め注記だけにします。
  pub fn projected(sequence: u64, source: PublicSource, record: &Value) -> PublicRecord {
    let raw_kind = record
      .get("type")
      .and_then(Value::as_str)
      .or_else(|| record.get("event").and_then(|event| event.get("type")).and_then(Value::as_str))
      .or_else(|| record.get("event").and_then(|event| event.get("event_type")).and_then(Value::as_str))
      .or_else(|| record.get("event").and_then(|event| event.get("kind")).and_then(Value::as_str))
      .or_else(|| record.get("event_type").and_then(Value::as_str))
      .or_else(|| record.get("kind").and_then(Value::as_str))
      .or_else(|| {
        // 使用量の行は種類の項目を持たないため、使用量の項目から判定します。
        (record.get("usage").is_some() || record.get("usage_missing").is_some()).then_some("usage")
      })
      .unwrap_or("unknown");
    // 公開する種類は承認設計の固定集合だけです。表に無い種類は、元の文字列を
    // 出さず、固定の分類にします（issue #80 A1）。
    let kind = public_kind(raw_kind).to_owned();
    let recorded_at = record_time(record);
    // 公開記録の JSON は、既知のキーだけで組み直してから文字列にします（issue #80 A1）。
    // 種類を特定できない記録の公開 JSON は、固定の分類と型付きの時刻だけに
    // します。元の step や項目は出しません。
    let mut json = if kind == "unknown" {
      let mut minimal = serde_json::Map::new();
      minimal.insert("type".to_owned(), Value::String("unknown".to_owned()));
      minimal.insert("kind".to_owned(), Value::String("unknown".to_owned()));
      if let Some(at) = recorded_at {
        minimal.insert("timestamp".to_owned(), Value::String(at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)));
      }
      Value::Object(minimal).to_string()
    } else {
      let mut projected = record.clone();
      project_known_fields(&mut projected);
      // 公開 JSON の時刻は、型付きの時刻として解析できる値だけにします。
      // 解析できない文字列は、時刻の欄ごと省きます。
      if let Some(map) = projected.as_object_mut() {
        let untyped =
          map.get("timestamp").and_then(Value::as_str).is_some_and(|text| DateTime::parse_from_rfc3339(text).is_err());
        if untyped {
          map.remove("timestamp");
        }
      }
      serde_json::to_string(&projected).unwrap_or_else(|_| "{}".to_owned())
    };
    // 切詰め注記は、解析済みの型付き時刻と固定欄だけで組み立てます。型の無い
    // 時刻の値は注記へ写しません。
    let truncation_note = |kind: &str| {
      let mut note = serde_json::Map::new();
      note.insert("type".to_owned(), Value::String(kind.to_owned()));
      if let Some(at) = recorded_at {
        note.insert("timestamp".to_owned(), Value::String(at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)));
      }
      note.insert("note".to_owned(), Value::String("記録が大きいため省略しました".to_owned()));
      Value::Object(note).to_string()
    };
    let mut truncated = false;
    if json.len() > V1_RECORD_JSON_BYTES {
      json = truncation_note(&kind);
      truncated = true;
    }
    let is_unknown = kind == "unknown";
    let mut public = PublicRecord {
      sequence,
      source: source.as_str().to_owned(),
      // 包みのファイル名は、保存場所の相対名をそのまま写しません。公開してよい
      // 固定名が製品の語彙に無いため、遠隔の記録と同じく空にします。分類は
      // source と kind が担います（承認設計の公開射影の項）。
      filename: String::new(),
      kind,
      recorded_at,
      time_approximate: recorded_at.is_none(),
      // step の名前は、公開を許可した固定値でも検証済みの番号でもない
      // 未確認の主張のため、公開しません（承認設計101行）。集計用の内部の
      // step は元の記録側に保持します。種類を特定できない記録では反復
      // 回数も公開しません。
      step: None,
      iteration: if is_unknown {
        None
      } else {
        record.get("iteration").and_then(Value::as_i64).and_then(|iteration| i32::try_from(iteration).ok())
      },
      json,
      truncated,
    };
    // 包みを含めた符号化が1件の上限（16 KiB）を超える記録は、固定の切詰め注記だけにします。
    if public.wire_size() > V1_RECORD_MAX_BYTES {
      public.json = truncation_note(&public.kind);
      public.truncated = true;
    }
    public
  }

  /// 遠隔の stepLogs の1行を共通射影で公開記録にする。種類は固定の
  /// step_complete で、番号は上流の行番号 + 1 です。時刻は記録時刻として
  /// 解析できた値だけを入れます。
  pub fn remote_completion(row: &Value, index: u64) -> PublicRecord {
    let timestamp = row.get("timestamp").and_then(Value::as_str);
    let recorded_at =
      timestamp.and_then(|text| DateTime::parse_from_rfc3339(text).ok()).map(|time| time.with_timezone(&Utc));
    // 上流の persona は未確認の識別子のため、遠隔の公開記録には引き継ぎません。
    // step の名前と status も未確認の主張のため、公開 JSON には入れません
    // （承認設計101行）。step_complete は固定の完了分類としてだけ使います。
    let mut public = serde_json::json!({
      "type": "step_complete",
    });
    // 反復回数は、型の合う値だけを入れます。null や行の位置からの代替値は
    // 作りません。公開 JSON と包みで同じ値を使うため、包みの i32 に収まる
    // 値だけを採用します。
    let iteration = row.get("iteration").and_then(Value::as_i64).and_then(|value| i32::try_from(value).ok());
    if let Some(iteration) = iteration {
      public["iteration"] = Value::from(iteration);
    }
    // 公開 JSON の時刻は、記録時刻として解析できた値だけを入れます。解析できない
    // 文字列は、時刻が無い記録として扱います。
    if let Some(timestamp) = timestamp.filter(|_| recorded_at.is_some()) {
      public["timestamp"] = Value::String(timestamp.to_owned());
    }
    sanitize(&mut public);
    PublicRecord {
      sequence: index + 1,
      source: PublicSource::Remote.as_str().to_owned(),
      filename: String::new(),
      kind: "step_complete".to_owned(),
      recorded_at,
      time_approximate: recorded_at.is_none(),
      step: None,
      iteration,
      json: public.to_string(),
      truncated: false,
    }
  }

  /// 記録の番号。
  pub fn sequence(&self) -> u64 {
    self.sequence
  }

  /// 記録の入口の固定名。
  pub fn source(&self) -> &str {
    &self.source
  }

  /// 包みの公開名。現在の語彙では常に空です。
  pub fn filename(&self) -> &str {
    &self.filename
  }

  /// 公開する種類（固定集合のいずれか）。
  pub fn kind(&self) -> &str {
    &self.kind
  }

  /// 型付きの記録時刻。解析できない時刻は持ちません。
  pub fn recorded_at(&self) -> Option<DateTime<Utc>> {
    self.recorded_at
  }

  /// 時刻が近似かどうか。
  pub fn time_approximate(&self) -> bool {
    self.time_approximate
  }

  /// 公開する step。種類を特定できない記録では持ちません。
  pub fn step(&self) -> Option<&str> {
    self.step.as_deref()
  }

  /// 反復回数。
  pub fn iteration(&self) -> Option<i32> {
    self.iteration
  }

  /// 伏せ済みの記録の JSON 文字列。
  pub fn json(&self) -> &str {
    &self.json
  }

  /// 切詰め注記だけの記録かどうか。
  pub fn truncated(&self) -> bool {
    self.truncated
  }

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
  #[error("この所属では run のファイルを直接読めません: {0}")]
  Unsupported(&'static str),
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
      | RunReadFailure::Unsupported(_) => "unsupported",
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
  /// 保存場所で整合性を検証した bundle（issue #280）。検証できなければ `None`。
  pub(crate) workflow_bundle: Option<crate::run_log::VerifiedBundle>,
  /// 同じ `workflow_start` 世代で照合した実行記録（issue #280）。
  pub(crate) workflow_evidence: crate::workflow_progress::WorkflowEvidence,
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
  pub fn step_logs(&self) -> Vec<PublicStepLog> {
    self.completions.iter().map(PublicStepLog::from_completion).collect()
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
