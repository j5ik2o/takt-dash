//! GetRunUpdates の要求の検証と応答の組み立て。
//!
//! 本体ログの追記分の読み取りは [`crate::run_progress`] が行い、ここでは proto の要求値を
//! 続きの位置に変換し、読み取り結果を proto の応答の形にします。ローカルで続きを読めない
//! run は、[`super::run_detail`] の takt_get_run 経路へ委ねます。
//!
//! v1（記録の窓）は `record_version` に 1 を明示した要求だけに返します（issue #80 A1）。
//! ローカルの窓は集計が持つ公開記録から、遠隔の窓は takt_get_run のページの末尾確認から
//! 組み立てます。v0 の行とは世代も番号も共有しません。

use std::{
  collections::{HashMap, HashSet},
  sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    Arc, Mutex,
  },
  time::{Duration, SystemTime, UNIX_EPOCH},
};

use chrono::{DateTime, Utc};
use prost::Message as _;
use serde_json::{json, Value};
use tonic::Status;

use super::{
  mapping::optional_timestamp,
  resolve::{ReadSource, RunTarget},
  run_detail::{remote_failure_status, remote_run_updates},
  run_read_failure_status, TaktDashServiceImpl,
};
use crate::{
  domain::RunSlug,
  run_log::SessionActivity,
  run_progress::{
    forget_run_updates_v1, read_run_updates, read_run_updates_v1, LogCursor, PublicRecord, RunLogHandle,
    RunReadFailure, RunUpdates,
  },
  takt_dash::v1::{GetRunUpdatesResponse, RunLogLine, RunLogRecord, RunSessionActivity},
};

/// クライアントが grpc-timeout ヘッダで申告した残り期限を読む。形式は数値
/// （小数つきも可）と単位1文字（H/M/S/m/u/n）です。読めない場合は None を返します。
pub(super) fn client_timeout(metadata: &tonic::metadata::MetadataMap) -> Option<Duration> {
  let header = metadata.get("grpc-timeout")?.to_str().ok()?;
  let (number, unit) = header.split_at(header.len().checked_sub(1)?);
  let scale: u128 = match unit {
    | "n" => 1,
    | "u" => 1_000,
    | "m" => 1_000_000,
    | "S" => 1_000_000_000,
    | "M" => 60_000_000_000,
    | "H" => 3_600_000_000_000,
    | _ => return None,
  };
  let (whole, fraction) = match number.split_once('.') {
    | Some((whole, fraction)) => (whole, fraction),
    | None => (number, ""),
  };
  let whole: u128 = whole.parse().ok()?;
  let fraction_nanos = if fraction.is_empty() {
    0
  } else {
    fraction.parse::<u128>().ok()? * scale / 10u128.pow(u32::try_from(fraction.len()).ok()?)
  };
  u64::try_from(whole * scale + fraction_nanos).ok().map(Duration::from_nanos)
}

/// 要求の続きの位置を検証する。世代と番号は両方を送るか両方を省き、どちらも負でない値です。
pub(super) fn parse_log_cursor(epoch: Option<i64>, after_sequence: Option<i64>) -> Result<Option<LogCursor>, Status> {
  match (epoch, after_sequence) {
    | (None, None) => Ok(None),
    | (Some(epoch), Some(sequence)) => {
      let epoch = u64::try_from(epoch).map_err(|_| Status::invalid_argument("epoch が負です。"))?;
      let sequence = u64::try_from(sequence).map_err(|_| Status::invalid_argument("after_sequence が負です。"))?;
      Ok(Some(LogCursor { epoch, sequence }))
    },
    | _ => Err(Status::invalid_argument("epoch と after_sequence は両方を指定するか、両方を省いてください。")),
  }
}

/// GetRunUpdates の応答を作る（v0）。
///
/// ローカルの保存場所から続きを読むのが基本です。保存場所が残っていない run はエラーにせず、
/// ログが残っていないことを返します。保存場所の対応表に無い run と、対応表を読めない run
/// （SSH 越しに扱うリモートのサーバーのプロジェクトなど）は、GetRunDetail と同じく
/// takt_get_run から行を組み立てます。takt_get_run でも読めなければ、保存場所の読み取りの
/// 失敗を返します。
pub(super) async fn read_updates_response(
  run_logs: &RunLogHandle,
  source: &mut ReadSource,
  cwd: &std::path::Path,
  run_slug: RunSlug,
  after: Option<LogCursor>,
) -> Result<GetRunUpdatesResponse, Status> {
  match read_run_updates(run_logs, run_slug.clone(), after).await {
    | Ok(updates) => Ok(run_updates_response(&run_slug, updates)),
    | Err(RunReadFailure::Missing) => {
      Ok(GetRunUpdatesResponse { run_slug: run_slug.as_str().to_owned(), logs_removed: true, ..Default::default() })
    },
    | Err(failure @ (RunReadFailure::NotListed | RunReadFailure::Unreadable(_))) => {
      let updates = remote_run_updates(source, cwd, &run_slug, after, failure).await?;
      Ok(run_updates_response(&run_slug, updates))
    },
    | Err(failure) => Err(run_read_failure_status(failure)),
  }
}

/// 追記分を応答の形にする。番号と件数は i64 の範囲に収まらない分を上限で止めます。
pub(super) fn run_updates_response(run_slug: &RunSlug, updates: RunUpdates) -> GetRunUpdatesResponse {
  let to_i64 = |value: u64| i64::try_from(value).unwrap_or(i64::MAX);
  GetRunUpdatesResponse {
    run_slug:                  run_slug.as_str().to_owned(),
    epoch:                     to_i64(updates.epoch),
    reset:                     updates.reset,
    lines:                     updates
      .lines
      .into_iter()
      .map(|line| RunLogLine { sequence: to_i64(line.sequence), text: line.text })
      .collect(),
    activity:                  Some(RunSessionActivity {
      latest_tool:    updates.activity.latest_tool,
      tool_use_count: to_i64(updates.activity.tool_use_count),
      updated_at:     optional_timestamp(updates.activity.updated_at),
    }),
    logs_removed:              false,
    records:                   Vec::new(),
    record_version:            0,
    oldest_sequence:           0,
    next_sequence:             0,
    history_omitted:           false,
    public_projection_version: super::PUBLIC_PROJECTION_VERSION,
    last_success_at:           None,
    tail_unconfirmed:          false,
  }
}

// v1（記録の窓）の組み立て。

/// v1 の窓の世代を作る。起動時刻のミリ秒と割当番号で、JavaScript の安全な整数に収めます。
fn fresh_v1_epoch() -> u64 {
  static BASE: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
  static NEXT: AtomicU64 = AtomicU64::new(1);
  let base = *BASE.get_or_init(|| {
    SystemTime::now()
      .duration_since(UNIX_EPOCH)
      .map(|elapsed| u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX))
      .unwrap_or_default()
  });
  base.saturating_add(NEXT.fetch_add(1, Ordering::Relaxed)) & ((1 << 53) - 1)
}

/// BFF が返す JSON での、記録1件のバイト数。生成コードの toJSON と同じ項目だけを
/// 同じ値で数えます（並びは長さに影響しません）。
fn record_json_len(record: &RunLogRecord) -> usize {
  let mut map = serde_json::Map::new();
  if !record.source.is_empty() {
    map.insert("source".to_owned(), Value::String(record.source.clone()));
  }
  if !record.filename.is_empty() {
    map.insert("filename".to_owned(), Value::String(record.filename.clone()));
  }
  if !record.kind.is_empty() {
    map.insert("kind".to_owned(), Value::String(record.kind.clone()));
  }
  if let Some(recorded_at) = &record.recorded_at {
    if let Some(time) = DateTime::from_timestamp(recorded_at.seconds, u32::try_from(recorded_at.nanos).unwrap_or(0)) {
      map.insert("recordedAt".to_owned(), Value::String(time.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)));
    }
  }
  if record.time_approximate {
    map.insert("timeApproximate".to_owned(), Value::Bool(true));
  }
  if !record.step.is_empty() {
    map.insert("step".to_owned(), Value::String(record.step.clone()));
  }
  if let Some(iteration) = record.iteration {
    map.insert("iteration".to_owned(), Value::from(iteration));
  }
  if record.sequence != 0 {
    map.insert("sequence".to_owned(), Value::from(record.sequence));
  }
  if !record.redacted_json.is_empty() {
    map.insert("redactedJson".to_owned(), Value::String(record.redacted_json.clone()));
  }
  if record.truncated {
    map.insert("truncated".to_owned(), Value::Bool(true));
  }
  if record.wire_size != 0 {
    map.insert("wireSize".to_owned(), Value::from(record.wire_size));
  }
  serde_json::to_string(&Value::Object(map)).map_or(usize::MAX, |text| text.len())
}

/// 公開記録を proto の形にする。wire_size は、protobuf の符号化長と BFF の JSON
/// （区切りを含む）の大きい側で、自身の桁で変わるため安定するまで繰り返して決めます。
fn to_record(record: &PublicRecord) -> RunLogRecord {
  let mut proto = RunLogRecord {
    source:           record.source.clone(),
    filename:         record.filename.clone(),
    kind:             record.kind.clone(),
    recorded_at:      optional_timestamp(record.recorded_at),
    time_approximate: record.time_approximate,
    step:             record.step.clone().unwrap_or_default(),
    iteration:        record.iteration,
    sequence:         i64::try_from(record.sequence).unwrap_or(i64::MAX),
    redacted_json:    record.json.clone(),
    truncated:        record.truncated,
    wire_size:        0,
  };
  let mut size = 0i64;
  loop {
    proto.wire_size = size;
    let next = i64::try_from(proto.encoded_len().max(record_json_len(&proto) + 1)).unwrap_or(i64::MAX);
    if next == size {
      break;
    }
    size = next;
  }
  proto
}

fn activity_proto(activity: &SessionActivity) -> RunSessionActivity {
  RunSessionActivity {
    latest_tool:    activity.latest_tool.clone(),
    tool_use_count: i64::try_from(activity.tool_use_count).unwrap_or(i64::MAX),
    updated_at:     optional_timestamp(activity.updated_at),
  }
}

/// v1 の窓の入場記録。参照がある間と、成功後の lease が切れるまでは枠を保持します。
pub(super) struct V1Lease {
  refs:  usize,
  until: Option<DateTime<Utc>>,
  /// 入場した順序。退避の候補が同点のときに、古い方を選ぶために使います。
  order: u64,
}

/// 入場の順序の採番。
static NEXT_V1_LEASE_ORDER: AtomicU64 = AtomicU64::new(1);

/// v1 の入場を保持するガード。落ちると参照だけを外します。
pub(super) struct V1Admission {
  leases: Arc<Mutex<HashMap<(String, String), V1Lease>>>,
  key:    (String, String),
  /// 待ち手の生存を表す印。ガードが落ちたら消え、実行待ちの読みと進行中の
  /// 読みへ、最後の待ち手が離れたことを知らせます。
  active: Arc<AtomicBool>,
}

impl V1Admission {
  /// 待ち手の生存を表す印の写しを返す。読み取り側が離脱の判定に使います。
  fn guard(&self) -> Arc<AtomicBool> {
    self.active.clone()
  }
}

/// プロジェクトごとの v1 閲覧保護の集合の表。集計（[`crate::run_progress::ProjectRunLogs`]）と
/// 共有し、入場・lease がある run の窓を追い出しと整理から守ります。
pub(super) type V1ProtectedSets = Arc<Mutex<HashMap<String, Arc<Mutex<HashSet<RunSlug>>>>>>;

/// 入場で退避が決まった窓の鍵の集合。入場側が積み、遠隔の取得側とローカルの
/// 読み側がそれぞれ受け取って、対応する状態を入場と一体で退避させます。
/// 退避は新しい窓1件の入場につき、期限切れの候補1件だけです。lease を更新した
/// ことがない窓（取得の失敗の共有が残る窓）は候補にしません。
pub(super) type V1RetiredKeys = Arc<Mutex<HashSet<(String, String)>>>;

impl Drop for V1Admission {
  fn drop(&mut self) {
    self.active.store(false, Ordering::SeqCst);
    if let Ok(mut leases) = self.leases.lock() {
      if let Some(lease) = leases.get_mut(&self.key) {
        lease.refs = lease.refs.saturating_sub(1);
      }
    }
  }
}

/// 確認済みの遠隔 v1 の窓。
#[derive(Clone)]
struct ConfirmedWindow {
  epoch:           u64,
  records:         Vec<RunLogRecord>,
  oldest:          u64,
  next:            u64,
  omitted:         bool,
  total:           u64,
  last_row_json:   String,
  last_success_at: DateTime<Utc>,
}

/// 遠隔 v1 の1回の取得結果。確認済みの窓か、未確認のまま保持する窓です。
#[derive(Clone)]
struct V1Outcome {
  epoch:            u64,
  records:          Vec<RunLogRecord>,
  oldest:           u64,
  next:             u64,
  omitted:          bool,
  tail_unconfirmed: bool,
  last_success_at:  Option<DateTime<Utc>>,
}

impl V1Outcome {
  fn into_response(self, run_slug: &RunSlug, after: Option<LogCursor>) -> GetRunUpdatesResponse {
    let continued =
      !self.tail_unconfirmed && after.is_some_and(|cursor| cursor.epoch == self.epoch && cursor.sequence == self.next);
    let (reset, records, oldest, next) = if continued {
      let cursor = after.expect("続きの位置があります");
      (false, Vec::new(), cursor.sequence + 1, cursor.sequence)
    } else {
      (true, self.records, self.oldest, self.next)
    };
    GetRunUpdatesResponse {
      run_slug: run_slug.as_str().to_owned(),
      epoch: i64::try_from(self.epoch).unwrap_or(i64::MAX),
      reset,
      lines: Vec::new(),
      activity: Some(activity_proto(&SessionActivity::default())),
      logs_removed: false,
      records,
      record_version: 1,
      oldest_sequence: i64::try_from(oldest).unwrap_or(i64::MAX),
      next_sequence: i64::try_from(next).unwrap_or(i64::MAX),
      history_omitted: self.omitted,
      public_projection_version: super::PUBLIC_PROJECTION_VERSION,
      last_success_at: optional_timestamp(self.last_success_at),
      tail_unconfirmed: self.tail_unconfirmed,
    }
  }
}

/// 遠隔 run の v1 状態の共有表。(プロジェクト, run) ごとにサービスが持ちます。
/// 状態の置き場は標準の Mutex で、共有取得の完了時に、取得の表と同じ鍵のもとで
/// 権利の確認・結果の採用・登録の終了を一括で行います。
pub(super) type RemoteV1States = Arc<tokio::sync::Mutex<HashMap<(String, String), Arc<Mutex<RemoteV1State>>>>>;

/// プロジェクトごとに保持する遠隔 run の v1 状態の上限。ローカルの v1 の枠と
/// 入場の上限（[`TaktDashServiceImpl::admit_v1`]）に合わせた32件です。
/// プロジェクトをまたぐ固定の全体上限は置きません。
const MAX_REMOTE_V1_STATES_PER_PROJECT: usize = 32;

/// 遠隔 run の v1 の状態。(プロジェクト, run) ごとにサービスが持ちます。
#[derive(Clone)]
pub(super) struct RemoteV1State {
  confirmed:     Option<ConfirmedWindow>,
  hint_total:    Option<u64>,
  unconfirmed:   bool,
  backoff_until: Option<DateTime<Utc>>,
  backoff_step:  u32,
  last_outcome:  Option<(DateTime<Utc>, V1Outcome)>,
  /// 最後に確定した輸送の失敗と、その時刻。確認済みの窓や成功時刻とは別に持ち、
  /// 完了から10秒の間だけ、同じ窓を待つ全員で共有します。
  last_failure:  Option<(DateTime<Utc>, SharedStatus)>,
  /// 最後に触れた時刻（サービスの時計）。保持の上限で捨てる候補の判定に使います。
  last_touched:  DateTime<Utc>,
}

impl RemoteV1State {
  pub(super) fn new() -> Self {
    RemoteV1State {
      confirmed:     None,
      hint_total:    None,
      unconfirmed:   false,
      backoff_until: None,
      backoff_step:  0,
      last_outcome:  None,
      last_failure:  None,
      last_touched:  DateTime::UNIX_EPOCH,
    }
  }

  /// 容量の都合で新しい状態を作れないときに返す、安全な未確認の結果。
  fn capacity_outcome() -> V1Outcome {
    V1Outcome {
      epoch:            0,
      records:          Vec::new(),
      oldest:           1,
      next:             0,
      omitted:          false,
      tail_unconfirmed: true,
      last_success_at:  None,
    }
  }

  fn held_outcome(&self) -> V1Outcome {
    match &self.confirmed {
      | Some(window) => V1Outcome {
        epoch:            window.epoch,
        records:          window.records.clone(),
        oldest:           window.oldest,
        next:             window.next,
        omitted:          window.omitted,
        tail_unconfirmed: true,
        last_success_at:  Some(window.last_success_at),
      },
      | None => V1Outcome {
        epoch:            0,
        records:          Vec::new(),
        oldest:           1,
        next:             0,
        omitted:          false,
        tail_unconfirmed: true,
        last_success_at:  None,
      },
    }
  }

  fn mark_unconfirmed(&mut self, now: DateTime<Utc>) -> V1Outcome {
    self.unconfirmed = true;
    let seconds = match self.backoff_step {
      | 0 => 10,
      | 1 => 20,
      | 2 => 40,
      | _ => 60,
    };
    self.backoff_step = self.backoff_step.saturating_add(1).min(3);
    self.backoff_until = Some(now + chrono::Duration::seconds(seconds));
    let outcome = self.held_outcome();
    self.last_outcome = Some((now, outcome.clone()));
    outcome
  }

  fn confirm(&mut self, window: ConfirmedWindow) -> V1Outcome {
    let outcome = V1Outcome {
      epoch:            window.epoch,
      records:          window.records.clone(),
      oldest:           window.oldest,
      next:             window.next,
      omitted:          window.omitted,
      tail_unconfirmed: false,
      last_success_at:  Some(window.last_success_at),
    };
    let done_at = window.last_success_at;
    self.hint_total = Some(window.total);
    self.confirmed = Some(window);
    self.unconfirmed = false;
    self.backoff_until = None;
    self.backoff_step = 0;
    self.last_outcome = Some((done_at, outcome.clone()));
    outcome
  }
}

/// takt_get_run のページ応答の検証結果。
struct Page {
  total: u64,
  rows:  Vec<Value>,
}

/// ページ応答を検証する。要約の runSlug、集合名、offset、総件数、返却件数、各行の
/// index の連続と範囲、次ページの位置がすべて一致したときだけ採用します。
/// 総件数のヒントは、検証を通った応答からだけ更新します（run が一致するだけでは
/// 採用しません）。末尾へ届いた応答と範囲外の応答は、nextOffset の明示の null
/// だけで確定し、欠落とは区別します。範囲外を表す0件の応答（offset が総数を超え、
/// nextOffset が明示の null）は正当な応答として総数だけを返し、呼び出し側が
/// 未確認として保持します。
fn validate_page(value: &Value, run_slug: &RunSlug, offset: u64, limit: u64, hint: &mut Option<u64>) -> Option<Page> {
  let page = value.get("stepLogPage")?;
  if value.get("runSlug").and_then(Value::as_str) != Some(run_slug.as_str()) {
    return None;
  }
  if page.get("collection").and_then(Value::as_str) != Some("stepLogs") {
    return None;
  }
  if page.get("offset").and_then(Value::as_u64) != Some(offset) {
    return None;
  }
  let total = page.get("totalCount").and_then(Value::as_u64)?;
  if total >= (1 << 53) {
    return None;
  }
  let rows = value.get("stepLogs").and_then(Value::as_array)?.clone();
  if page.get("returnedCount").and_then(Value::as_u64) != Some(rows.len() as u64) {
    return None;
  }
  if rows.len() as u64 > limit {
    return None;
  }
  for (position, row) in rows.iter().enumerate() {
    let index = offset + position as u64;
    if row.get("index").and_then(Value::as_u64) != Some(index) || index >= total {
      return None;
    }
  }
  let end = offset + rows.len() as u64;
  let next_offset = page.get("nextOffset");
  if end < total {
    if next_offset.and_then(Value::as_u64) != Some(end) {
      return None;
    }
  } else {
    // 末尾へ届いた応答と範囲外の応答は、nextOffset の明示の null を末尾の印と
    // します。欠落した応答では確定しません。
    if !matches!(next_offset, Some(Value::Null)) {
      return None;
    }
    if end > total && !rows.is_empty() {
      return None;
    }
  }
  // 検証を通った応答の総数だけをヒントとして採用します。
  *hint = Some(total);
  Some(Page { total, rows })
}

/// 遠隔の stepLogs の1行から公開記録を作る。番号は上流の行番号 + 1 です。
fn remote_record(row: &Value, index: u64) -> RunLogRecord {
  let step = row.get("step").and_then(Value::as_str).unwrap_or_default();
  let timestamp = row.get("timestamp").and_then(Value::as_str);
  let recorded_at =
    timestamp.and_then(|text| DateTime::parse_from_rfc3339(text).ok()).map(|time| time.with_timezone(&Utc));
  // 上流の persona は未確認の識別子のため、遠隔の公開記録には引き継ぎません。
  let mut public = json!({
    "type": "step_complete",
    "step": crate::run_log::public_text(step),
    "status": crate::run_log::public_text(row.get("status").and_then(Value::as_str).unwrap_or_default()),
    // 型が合う値だけを固定キーへ入れます。数値でない反復回数は入れません。
    "iteration": row.get("iteration").and_then(Value::as_i64).map(Value::from).unwrap_or(Value::Null),
  });
  if let Some(timestamp) = timestamp {
    public["timestamp"] = Value::String(timestamp.to_owned());
  }
  crate::run_log::sanitize(&mut public);
  to_record(&PublicRecord {
    sequence: index + 1,
    source: "remote".to_owned(),
    filename: String::new(),
    kind: "step_complete".to_owned(),
    recorded_at,
    time_approximate: recorded_at.is_none(),
    step: (!step.is_empty()).then(|| crate::run_log::public_text(step)),
    iteration: row
      .get("iteration")
      .and_then(Value::as_i64)
      .and_then(|iteration| i32::try_from(iteration).ok())
      .or_else(|| i32::try_from(index + 1).ok()),
    json: public.to_string(),
    truncated: false,
  })
}

/// 窓のバイト予算（508 KiB）と件数（200）に収まる最大の連続した末尾を取り出す。
/// バイトは protobuf と BFF の JSON の両方で判定します。
fn trim_window(records: Vec<RunLogRecord>) -> (Vec<RunLogRecord>, bool) {
  let mut kept: Vec<RunLogRecord> = Vec::new();
  let mut json_bytes = 0usize;
  let mut proto_bytes = 0usize;
  let mut trimmed = false;
  for record in records.into_iter().rev() {
    let json_cost = record_json_len(&record) + 1;
    let proto_len = record.encoded_len();
    let proto_cost = proto_len + 1 + crate::run_progress::varint_len(proto_len as u64);
    if kept.len() >= 200 || json_bytes + json_cost > 508 * 1024 - 1 || proto_bytes + proto_cost > 508 * 1024 {
      trimmed = true;
      break;
    }
    json_bytes += json_cost;
    proto_bytes += proto_cost;
    kept.push(record);
  }
  kept.reverse();
  (kept, trimmed)
}

impl TaktDashServiceImpl {
  /// プロジェクトの v1 閲覧保護の集合を返す。無ければ作ります。
  pub(super) fn v1_protected_set(&self, project: &str) -> Arc<Mutex<HashSet<RunSlug>>> {
    let mut sets = self.v1_protected.lock().unwrap_or_else(|error| error.into_inner());
    sets.entry(project.to_owned()).or_insert_with(|| Arc::new(Mutex::new(HashSet::new()))).clone()
  }

  /// 入場・lease の表から、プロジェクトの閲覧保護の集合を作り直す。参照があるか
  /// lease が残っている run だけが残ります。
  fn rebuild_v1_protected(&self, project: &str, leases: &HashMap<(String, String), V1Lease>) {
    let set = self.v1_protected_set(project);
    let Ok(mut guard) = set.lock() else {
      return;
    };
    guard.clear();
    guard.extend(
      leases.keys().filter(|(name, _)| name == project).filter_map(|(_, slug)| RunSlug::try_from(slug.as_str()).ok()),
    );
  }

  /// v1 の窓の入場を取る。プロジェクトごとに 32 枠で、参照か lease がある枠は保護します。
  /// 保護の対象は集計と共有する集合へも反映し、窓の追い出しと整理でも守ります。
  ///
  /// 既にある窓の再入場では、ほかの窓を退避させません。新しい窓の入場で枠が
  /// 埋まっている場合は、参照が無く lease が切れた候補のうち最も古い1件だけを、
  /// 入場と一体で退避させます（遠隔の状態とローカルの集計の両方へ退避の鍵を積み
  /// ます）。枠に空きがある入場では退避しません。lease を更新したことがない窓は、
  /// 取得の失敗の共有が残る間は状態を残すため候補にしません。候補が無ければ
  /// 上限のエラーを返し、保護中の窓は追い出しません。
  pub(super) fn admit_v1(&self, project: &str, run_slug: &RunSlug) -> Result<V1Admission, Status> {
    let key = (project.to_owned(), run_slug.as_str().to_owned());
    let now = self.now();
    let mut leases = self.v1_leases.lock().map_err(|_| Status::internal("v1 の入場記録を取得できませんでした。"))?;
    if let Some(lease) = leases.get_mut(&key) {
      lease.refs += 1;
      self.rebuild_v1_protected(project, &leases);
      return Ok(V1Admission { leases: self.v1_leases.clone(), key, active: Arc::new(AtomicBool::new(true)) });
    }
    let count = leases.keys().filter(|(name, _)| name == project).count();
    if count >= 32 {
      let victim = leases
        .iter()
        .filter(|(candidate, lease)| {
          candidate.0 == project && lease.refs == 0 && lease.until.is_some_and(|until| until <= now)
        })
        .min_by_key(|(candidate, lease)| (lease.until, lease.order, (*candidate).clone()))
        .map(|(candidate, _)| candidate.clone());
      match victim {
        | Some(victim) => {
          leases.remove(&victim);
          if let Ok(mut keys) = self.remote_v1_retired.lock() {
            keys.insert(victim.clone());
          }
          if let Ok(mut keys) = self.local_v1_retired.lock() {
            keys.insert(victim);
          }
        },
        | None => {
          self.rebuild_v1_protected(project, &leases);
          return Err(Status::resource_exhausted("同時に開ける記録の窓が上限に達しています。"));
        },
      }
    }
    let order = NEXT_V1_LEASE_ORDER.fetch_add(1, Ordering::Relaxed);
    leases.insert(key.clone(), V1Lease { refs: 1, until: None, order });
    self.rebuild_v1_protected(project, &leases);
    Ok(V1Admission { leases: self.v1_leases.clone(), key, active: Arc::new(AtomicBool::new(true)) })
  }

  /// v1 の poll の成功を記録し、完了時点から 60 秒の lease を付けます。
  fn renew_v1_lease(&self, project: &str, run_slug: &RunSlug) {
    let key = (project.to_owned(), run_slug.as_str().to_owned());
    if let Ok(mut leases) = self.v1_leases.lock() {
      if let Some(lease) = leases.get_mut(&key) {
        lease.until = Some(self.now() + chrono::Duration::seconds(60));
      }
    }
  }

  /// GetRunUpdates の v1 応答を作る。ローカルの窓が基本で、保存場所を読めない run だけ
  /// 遠隔の末尾確認へ回ります。
  pub(super) async fn read_updates_v1(
    &self,
    target: &RunTarget,
    run_logs: &RunLogHandle,
    run_slug: RunSlug,
    after: Option<LogCursor>,
    client_timeout: Option<Duration>,
  ) -> Result<GetRunUpdatesResponse, Status> {
    let project = target.resolved.project.as_str();
    let admission = self.admit_v1(project, &run_slug)?;
    // 入場でこの窓の退避が決まっていたら、集計を捨ててから読み直します。
    // 退避の鍵はこの読みでだけ受け取ります。
    let retired = self
      .local_v1_retired
      .lock()
      .map(|mut keys| keys.remove(&(project.to_owned(), run_slug.as_str().to_owned())))
      .unwrap_or(false);
    if retired {
      forget_run_updates_v1(run_logs, run_slug.clone()).await;
    }
    let local = read_run_updates_v1(
      run_logs,
      run_slug.clone(),
      after,
      Some(self.v1_protected_set(project)),
      Some(admission.guard()),
    )
    .await;
    match local {
      | Ok(updates) => {
        self.renew_v1_lease(project, &run_slug);
        let to_i64 = |value: u64| i64::try_from(value).unwrap_or(i64::MAX);
        Ok(GetRunUpdatesResponse {
          run_slug:                  run_slug.as_str().to_owned(),
          epoch:                     to_i64(updates.epoch),
          reset:                     updates.reset,
          lines:                     Vec::new(),
          activity:                  Some(activity_proto(&updates.activity)),
          logs_removed:              false,
          records:                   updates.records.iter().map(to_record).collect(),
          record_version:            1,
          oldest_sequence:           to_i64(updates.oldest),
          next_sequence:             to_i64(updates.next),
          history_omitted:           updates.omitted,
          public_projection_version: super::PUBLIC_PROJECTION_VERSION,
          last_success_at:           optional_timestamp(Some(self.now())),
          tail_unconfirmed:          false,
        })
      },
      | Err(RunReadFailure::Missing) => Ok(GetRunUpdatesResponse {
        run_slug: run_slug.as_str().to_owned(),
        logs_removed: true,
        record_version: 1,
        public_projection_version: super::PUBLIC_PROJECTION_VERSION,
        ..Default::default()
      }),
      | Err(failure @ (RunReadFailure::NotListed | RunReadFailure::Unreadable(_))) => {
        let outcome = self.remote_v1_poll(target, &run_slug, failure, client_timeout).await?;
        if !outcome.tail_unconfirmed {
          self.renew_v1_lease(project, &run_slug);
        }
        Ok(outcome.into_response(&run_slug, after))
      },
      | Err(failure) => Err(run_read_failure_status(failure)),
    }
  }

  /// 遠隔 run の v1 の窓を取得する。取得そのものは共有取得の組（専用のタスク）が持ち、
  /// 最初に来た要求が処理を所有しません。待ち手は組の結果を共有し、自分の離脱は
  /// 自分の参照だけを外します。
  async fn remote_v1_poll(
    &self,
    target: &RunTarget,
    run_slug: &RunSlug,
    local_failure: RunReadFailure,
    client_timeout: Option<Duration>,
  ) -> Result<V1Outcome, Status> {
    let key = (target.resolved.project.as_str().to_owned(), run_slug.as_str().to_owned());
    let state = {
      let mut states = self.remote_v1.lock().await;
      // 入場の整理で選ばれた期限切れの窓は、遠隔の状態もここで退避させます。
      // 入場と一体の退避のため、状態の有無を判定する前に行います。
      if let Ok(mut retired) = self.remote_v1_retired.lock() {
        for candidate in retired.drain() {
          states.remove(&candidate);
        }
      }
      if !states.contains_key(&key) {
        // プロジェクト単位の32枠へ新しい状態が入らないときは、その時点の実行中の
        // 取得・参照・lease で判定し、保護されていない最も古い状態を捨てます。
        // 捨てられる候補が無ければ、新しい状態を作らず安全な容量応答を返します
        // （保護済みの窓は追い出しません）。プロジェクトをまたぐ固定の全体上限は
        // 置きません。空きのある別プロジェクトの入場を止めないためです。
        let project_full =
          states.keys().filter(|(project, _)| project == &key.0).count() >= MAX_REMOTE_V1_STATES_PER_PROJECT;
        if project_full {
          let victim = {
            let jobs = self.remote_v1_jobs.lock().unwrap_or_else(|error| error.into_inner());
            let leases = self.v1_leases.lock().unwrap_or_else(|error| error.into_inner());
            let now = self.now();
            let mut best: Option<((String, String), DateTime<Utc>)> = None;
            for (candidate, slot) in states.iter() {
              if project_full && candidate.0 != key.0 {
                continue;
              }
              if jobs.contains_key(candidate) {
                continue;
              }
              if leases
                .get(candidate)
                .is_some_and(|lease| lease.refs > 0 || lease.until.is_some_and(|until| until > now))
              {
                continue;
              }
              let Ok(slot) = slot.try_lock() else {
                continue;
              };
              let touched = slot.last_touched;
              if best.as_ref().is_none_or(|(_, oldest)| touched < *oldest) {
                best = Some((candidate.clone(), touched));
              }
            }
            best.map(|(candidate, _)| candidate)
          };
          match victim {
            | Some(victim) => {
              states.remove(&victim);
            },
            | None => return Ok(RemoteV1State::capacity_outcome()),
          }
        }
      }
      states.entry(key.clone()).or_insert_with(|| Arc::new(Mutex::new(RemoteV1State::new()))).clone()
    };
    let snapshot = {
      let mut state = state.lock().unwrap_or_else(|error| error.into_inner());
      state.last_touched = self.now();
      // 確定した輸送の失敗は、完了から10秒の間だけ共有します。確認済みの窓や
      // 成功時刻とは別に持つため、成功の共有より先に判定します。
      if let Some((failed_at, failure)) = &state.last_failure {
        if self.now() - *failed_at < chrono::Duration::seconds(10) {
          return Err(failure.to_status());
        }
      }
      // 完了から 10 秒以内の結果は、同じ窓を待つ全員で共有します。時刻はサービスの
      // 時計（注入された壁時計）で測ります。
      if let Some((done, outcome)) = &state.last_outcome {
        if self.now() - *done < chrono::Duration::seconds(10) {
          return Ok(outcome.clone());
        }
      }
      if state.backoff_until.is_some_and(|until| until > self.now()) {
        return Ok(state.held_outcome());
      }
      state.clone()
    };
    // 実行中の組があれば参加し、無ければ状態の写しを使って新しい組を作ります。
    let (waiter, mut outcome_rx) = {
      let mut jobs =
        self.remote_v1_jobs.lock().map_err(|_| Status::internal("共有取得の表を取得できませんでした。"))?;
      if let Some(entry) = jobs.get_mut(&key) {
        entry.waiters = entry.waiters.saturating_add(1);
        let waiter =
          V1Waiter { jobs: self.remote_v1_jobs.clone(), key: key.clone(), generation: entry.generation };
        (waiter, entry.outcome.clone())
      } else {
        let generation = NEXT_V1_JOB_GENERATION.fetch_add(1, Ordering::Relaxed);
        let (sender, receiver) = tokio::sync::watch::channel(None);
        jobs.insert(key.clone(), V1JobEntry { generation, waiters: 1, handle: None, outcome: receiver.clone() });
        let waiter = V1Waiter { jobs: self.remote_v1_jobs.clone(), key: key.clone(), generation };
        let handle = tokio::spawn(run_v1_job(V1Job {
          jobs: self.remote_v1_jobs.clone(),
          key: key.clone(),
          generation,
          state_slot: state.clone(),
          snapshot,
          source: self.read_source(&target.resolved),
          cwd: target.resolved.cwd.clone(),
          run_slug: run_slug.clone(),
          local_failure,
          clock: self.clock.clone(),
          sender,
        }));
        if let Some(entry) = jobs.get_mut(&key) {
          if entry.generation == generation {
            entry.handle = Some(handle);
          }
        }
        (waiter, receiver)
      }
    };
    // 組の結果を待ちます。待ちの上限は、到着からの45秒とクライアントの残り期限の
    // 短い方です。自分の期限へ達したら、組はほかの待ち手のために残し、確認済みの
    // 窓を保持して返します。future が落ちればガードが参照だけを外します（最後の
    // 待ち手なら組を片付けます）。
    let wait_limit = client_timeout.map_or(Duration::from_secs(45), |timeout| timeout.min(Duration::from_secs(45)));
    let wait_deadline = tokio::time::Instant::now() + wait_limit;
    let result = loop {
      if let Some(result) = outcome_rx.borrow().clone() {
        break result;
      }
      match tokio::time::timeout_at(wait_deadline, outcome_rx.changed()).await {
        | Ok(Ok(())) => {},
        | Ok(Err(_)) | Err(_) => {
          // 組が結果を残さずに終わった場合と、自分の期限へ達した場合は、
          // 確認済みの窓を保持して返します。
          let state = state.lock().unwrap_or_else(|error| error.into_inner());
          return Ok(state.held_outcome());
        },
      }
    };
    drop(waiter);
    match &*result {
      | Ok(outcome) => Ok(outcome.clone()),
      | Err(shared) => Err(shared.to_status()),
    }
  }
}

/// 共有取得の組の世代番号。
static NEXT_V1_JOB_GENERATION: AtomicU64 = AtomicU64::new(1);

/// 待ち手へ配るための、Status の写し。
#[derive(Clone)]
struct SharedStatus {
  code:     tonic::Code,
  message:  String,
  metadata: tonic::metadata::MetadataMap,
}

impl SharedStatus {
  fn capture(status: &Status) -> Self {
    SharedStatus { code: status.code(), message: status.message().to_owned(), metadata: status.metadata().clone() }
  }

  fn to_status(&self) -> Status {
    Status::with_metadata(self.code, self.message.clone(), self.metadata.clone())
  }
}

/// 共有取得（1組）の結果。
type V1JobResult = Result<V1Outcome, SharedStatus>;

/// 実行中の共有取得。
pub(super) struct V1JobEntry {
  generation: u64,
  waiters:    usize,
  handle:     Option<tokio::task::JoinHandle<()>>,
  outcome:    tokio::sync::watch::Receiver<Option<Arc<V1JobResult>>>,
}

/// 実行中の共有取得の表。(プロジェクト, run) ごとにサービスが持ちます。
pub(super) type V1Jobs = Arc<Mutex<HashMap<(String, String), V1JobEntry>>>;

/// 共有取得への参加を表すガード。落ちると自分の参照だけを外し、最後の待ち手が
/// 離れたら実行中の取得を片付けます（後続ページも遅着結果の反映も行いません）。
struct V1Waiter {
  jobs:       V1Jobs,
  key:        (String, String),
  generation: u64,
}

impl Drop for V1Waiter {
  fn drop(&mut self) {
    let mut handle = None;
    if let Ok(mut jobs) = self.jobs.lock() {
      let is_current = jobs.get(&self.key).is_some_and(|entry| entry.generation == self.generation);
      if is_current {
        if let Some(entry) = jobs.get_mut(&self.key) {
          entry.waiters = entry.waiters.saturating_sub(1);
        }
        if jobs.get(&self.key).is_some_and(|entry| entry.waiters == 0) {
          handle = jobs.remove(&self.key).and_then(|mut entry| entry.handle.take());
        }
      }
    }
    if let Some(handle) = handle {
      handle.abort();
    }
  }
}

/// 共有取得の組1回分。開始から45秒の予算を持ち、遅い参加者は期限を延ばしません。
struct V1Job {
  jobs:          V1Jobs,
  key:           (String, String),
  generation:    u64,
  state_slot:    Arc<Mutex<RemoteV1State>>,
  snapshot:      RemoteV1State,
  source:        ReadSource,
  cwd:           std::path::PathBuf,
  run_slug:      RunSlug,
  local_failure: RunReadFailure,
  clock:         super::Clock,
  sender:        tokio::sync::watch::Sender<Option<Arc<V1JobResult>>>,
}

/// 共有取得の組を実行する。実送信の前に生きた待ち手と世代を確かめ、完了時は
/// 権利の確認→結果の採用→登録の終了を同じ鍵のもとで一括に行ってから、結果を
/// 待ち手へ配ります。全員が離脱した組の遅着結果は反映しません。
async fn run_v1_job(job: V1Job) {
  let V1Job { jobs, key, generation, state_slot, snapshot, source, cwd, run_slug, local_failure, clock, sender } = job;
  {
    let Ok(mut jobs) = jobs.lock() else {
      return;
    };
    let live = jobs.get(&key).is_some_and(|entry| entry.generation == generation && entry.waiters > 0);
    if !live {
      if jobs.get(&key).is_some_and(|entry| entry.generation == generation) {
        jobs.remove(&key);
      }
      return;
    }
  }
  let fetched = tokio::time::timeout(
    Duration::from_secs(45),
    fetch_remote_v1(snapshot, source, cwd, run_slug, local_failure, clock.clone()),
  )
  .await;
  let result: V1JobResult = {
    let Ok(mut jobs) = jobs.lock() else {
      return;
    };
    if !jobs.get(&key).is_some_and(|entry| entry.generation == generation) {
      return;
    }
    let result = match fetched {
      | Ok((mut new_state, result)) => {
        new_state.last_touched = (clock)();
        // 確定した輸送の失敗は、確認済みの窓や成功時刻とは別に記録し、10秒の
        // 共有に使います。成功したら失敗の記録は消します。
        new_state.last_failure = match &result {
          | Ok(_) => None,
          | Err(status) => Some(((clock)(), SharedStatus::capture(status))),
        };
        let mapped = result.map_err(|status| SharedStatus::capture(&status));
        *state_slot.lock().unwrap_or_else(|error| error.into_inner()) = new_state;
        mapped
      },
      | Err(_) => {
        // 組の予算を使い切った場合は未確認として、確認済みの窓を保持します。
        let mut state = state_slot.lock().unwrap_or_else(|error| error.into_inner());
        state.last_touched = (clock)();
        Ok(state.mark_unconfirmed((clock)()))
      },
    };
    jobs.remove(&key);
    result
  };
  let _ = sender.send(Some(Arc::new(result)));
}

/// 状態の写しに対して末尾確認の取得を行い、更新後の状態と結果を返す。
async fn fetch_remote_v1(
  mut state: RemoteV1State,
  mut source: ReadSource,
  cwd: std::path::PathBuf,
  run_slug: RunSlug,
  local_failure: RunReadFailure,
  clock: super::Clock,
) -> (RemoteV1State, Result<V1Outcome, Status>) {
  if state.unconfirmed && state.hint_total.is_some() {
    let result = fetch_remote_v1_hint(&mut state, &mut source, &cwd, &run_slug, local_failure, &clock).await;
    return (state, result);
  }
  // 全体確認: まず先頭ページを読み、末尾へ届かなければ末尾の1件だけを取り直します。
  let mut hint = state.hint_total;
  let first = match source.read_remote_run_page(&cwd, &run_slug, 0, 50).await {
    | Ok(value) => value,
    | Err(error) => return (state, Err(remote_failure_status(local_failure, &error))),
  };
  let Some(first) = validate_page(&first, &run_slug, 0, 50, &mut hint) else {
    state.hint_total = hint.or(state.hint_total);
    let outcome = state.mark_unconfirmed((clock)());
    return (state, Ok(outcome));
  };
  state.hint_total = Some(first.total);
  if first.total == 0 {
    if !first.rows.is_empty() {
      let outcome = state.mark_unconfirmed((clock)());
      return (state, Ok(outcome));
    }
    let window = ConfirmedWindow {
      epoch:           fresh_v1_epoch(),
      records:         Vec::new(),
      oldest:          1,
      next:            0,
      omitted:         false,
      total:           0,
      last_row_json:   String::new(),
      last_success_at: (clock)(),
    };
    let outcome = state.confirm(window);
    return (state, Ok(outcome));
  }
  let end = first.rows.len() as u64;
  if end == first.total {
    let records: Vec<RunLogRecord> =
      first.rows.iter().enumerate().map(|(index, row)| remote_record(row, index as u64)).collect();
    let last_row_json = first.rows.last().map(Value::to_string).unwrap_or_default();
    let outcome = confirm_remote(&mut state, records, first.total, last_row_json, (clock)());
    return (state, Ok(outcome));
  }
  if end > first.total {
    let outcome = state.mark_unconfirmed((clock)());
    return (state, Ok(outcome));
  }
  let mut hint2 = Some(first.total);
  let second = match source.read_remote_run_page(&cwd, &run_slug, first.total - 1, 1).await {
    | Ok(value) => value,
    | Err(error) => return (state, Err(remote_failure_status(local_failure, &error))),
  };
  let Some(second) = validate_page(&second, &run_slug, first.total - 1, 1, &mut hint2) else {
    state.hint_total = hint2.or(state.hint_total);
    let outcome = state.mark_unconfirmed((clock)());
    return (state, Ok(outcome));
  };
  if second.total != first.total || second.rows.len() != 1 {
    state.hint_total = Some(second.total);
    let outcome = state.mark_unconfirmed((clock)());
    return (state, Ok(outcome));
  }
  let records = vec![remote_record(&second.rows[0], first.total - 1)];
  let last_row_json = second.rows[0].to_string();
  {
    let outcome = confirm_remote(&mut state, records, first.total, last_row_json, (clock)());
    (state, Ok(outcome))
  }
}

/// 未確認の次の取得。ヒントの位置の1件だけで末尾を確かめます。
async fn fetch_remote_v1_hint(
  state: &mut RemoteV1State,
  source: &mut ReadSource,
  cwd: &std::path::Path,
  run_slug: &RunSlug,
  local_failure: RunReadFailure,
  clock: &super::Clock,
) -> Result<V1Outcome, Status> {
  let now = (clock)();
  let hint = state.hint_total.expect("ヒントの総件数があります");
  let offset = hint.saturating_sub(1);
  let value = match source.read_remote_run_page(cwd, run_slug, offset, 1).await {
    | Ok(value) => value,
    | Err(error) => return Err(remote_failure_status(local_failure, &error)),
  };
  let mut seen_total = state.hint_total;
  let page = validate_page(&value, run_slug, offset, 1, &mut seen_total);
  state.hint_total = seen_total.or(state.hint_total);
  let Some(page) = page else {
    return Ok(state.mark_unconfirmed(now));
  };
  if page.total != hint {
    return Ok(state.mark_unconfirmed(now));
  }
  if hint == 0 {
    if !page.rows.is_empty() {
      return Ok(state.mark_unconfirmed(now));
    }
    let window = ConfirmedWindow {
      epoch:           fresh_v1_epoch(),
      records:         Vec::new(),
      oldest:          1,
      next:            0,
      omitted:         false,
      total:           0,
      last_row_json:   String::new(),
      last_success_at: now,
    };
    return Ok(state.confirm(window));
  }
  if page.rows.len() != 1 {
    return Ok(state.mark_unconfirmed(now));
  }
  let row_json = page.rows[0].to_string();
  if let Some(confirmed) = &state.confirmed {
    if confirmed.total == hint && confirmed.last_row_json == row_json {
      let mut adopted = confirmed.clone();
      adopted.last_success_at = now;
      return Ok(state.confirm(adopted));
    }
  }
  let records = vec![remote_record(&page.rows[0], hint - 1)];
  Ok(confirm_remote(state, records, hint, row_json, now))
}

/// 確認できた窓を記録する。前回と同じ履歴なら世代を保ちます。
fn confirm_remote(
  state: &mut RemoteV1State,
  records: Vec<RunLogRecord>,
  total: u64,
  last_row_json: String,
  now: DateTime<Utc>,
) -> V1Outcome {
  let (records, trimmed) = trim_window(records);
  let oldest = records.first().map_or(1, |record| u64::try_from(record.sequence).unwrap_or(1));
  let next = records.last().map_or(0, |record| u64::try_from(record.sequence).unwrap_or(0));
  let omitted = trimmed || oldest > 1;
  let epoch = match &state.confirmed {
    | Some(previous)
      if previous.total == total && previous.last_row_json == last_row_json && previous.records == records =>
    {
      previous.epoch
    },
    | _ => fresh_v1_epoch(),
  };
  let window = ConfirmedWindow { epoch, records, oldest, next, omitted, total, last_row_json, last_success_at: now };
  state.confirm(window)
}
