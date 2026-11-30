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
  collections::HashMap,
  sync::{
    atomic::{AtomicU64, Ordering},
    Arc, Mutex,
  },
  time::{SystemTime, UNIX_EPOCH},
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
    read_run_updates, read_run_updates_v1, LogCursor, PublicRecord, RunLogHandle, RunReadFailure, RunUpdates,
  },
  takt_dash::v1::{GetRunUpdatesResponse, RunLogLine, RunLogRecord, RunSessionActivity},
};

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

// ---------------------------------------------------------------------------
// v1（記録の窓）
// ---------------------------------------------------------------------------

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
}

/// v1 の入場を保持するガード。落ちると参照だけを外します。
pub(super) struct V1Admission {
  leases: Arc<Mutex<HashMap<(String, String), V1Lease>>>,
  key:    (String, String),
}

impl Drop for V1Admission {
  fn drop(&mut self) {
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
pub(super) type RemoteV1States =
  Arc<tokio::sync::Mutex<HashMap<(String, String), Arc<tokio::sync::Mutex<RemoteV1State>>>>>;

/// 遠隔 run の v1 の状態。(プロジェクト, run) ごとにサービスが持ちます。
pub(super) struct RemoteV1State {
  confirmed:     Option<ConfirmedWindow>,
  hint_total:    Option<u64>,
  unconfirmed:   bool,
  backoff_until: Option<DateTime<Utc>>,
  backoff_step:  u32,
  last_outcome:  Option<(DateTime<Utc>, V1Outcome)>,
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

/// ページ応答を検証する。要約の runSlug、集合名、offset、総件数、返却件数、次ページの
/// 位置がすべて一致したときだけ採用します。総件数だけは、検証に失敗した応答からも
/// ヒントとして読みます（呼び出し側が `hint` へ反映します）。
fn validate_page(value: &Value, run_slug: &RunSlug, offset: u64, limit: u64, hint: &mut Option<u64>) -> Option<Page> {
  let page = value.get("stepLogPage")?;
  if let Some(total) = page.get("totalCount").and_then(Value::as_u64) {
    if total < (1 << 53) {
      *hint = Some(total);
    }
  }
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
  let end = offset + rows.len() as u64;
  let next_offset = page.get("nextOffset");
  if end < total {
    if next_offset.and_then(Value::as_u64) != Some(end) {
      return None;
    }
  } else if end == total {
    if next_offset.is_some_and(|next| !next.is_null()) {
      return None;
    }
  } else {
    return None;
  }
  Some(Page { total, rows })
}

/// 遠隔の stepLogs の1行から公開記録を作る。番号は上流の行番号 + 1 です。
fn remote_record(row: &Value, index: u64) -> RunLogRecord {
  let step = row.get("step").and_then(Value::as_str).unwrap_or_default();
  let timestamp = row.get("timestamp").and_then(Value::as_str);
  let recorded_at =
    timestamp.and_then(|text| DateTime::parse_from_rfc3339(text).ok()).map(|time| time.with_timezone(&Utc));
  let mut public = json!({
    "type": "step_complete",
    "step": crate::run_log::public_text(step),
    "persona": crate::run_log::public_text(row.get("persona").and_then(Value::as_str).unwrap_or_default()),
    "status": crate::run_log::public_text(row.get("status").and_then(Value::as_str).unwrap_or_default()),
    "iteration": row.get("iteration").cloned().unwrap_or(Value::Null),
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
  /// v1 の窓の入場を取る。プロジェクトごとに 32 枠で、参照か lease がある枠は保護します。
  pub(super) fn admit_v1(&self, project: &str, run_slug: &RunSlug) -> Result<V1Admission, Status> {
    let key = (project.to_owned(), run_slug.as_str().to_owned());
    let now = self.now();
    let mut leases = self.v1_leases.lock().map_err(|_| Status::internal("v1 の入場記録を取得できませんでした。"))?;
    leases.retain(|_, lease| lease.refs > 0 || lease.until.is_some_and(|until| until > now));
    if let Some(lease) = leases.get_mut(&key) {
      lease.refs += 1;
      return Ok(V1Admission { leases: self.v1_leases.clone(), key });
    }
    let protected = leases.keys().filter(|(name, _)| name == project).count();
    if protected >= 32 {
      return Err(Status::resource_exhausted("同時に開ける記録の窓が上限に達しています。"));
    }
    leases.insert(key.clone(), V1Lease { refs: 1, until: None });
    Ok(V1Admission { leases: self.v1_leases.clone(), key })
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
    source: &mut ReadSource,
    run_slug: RunSlug,
    after: Option<LogCursor>,
  ) -> Result<GetRunUpdatesResponse, Status> {
    let project = target.resolved.project.as_str();
    let _admission = self.admit_v1(project, &run_slug)?;
    let local = read_run_updates_v1(run_logs, run_slug.clone(), after).await;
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
        let outcome = self.remote_v1_poll(target, source, &run_slug, failure).await?;
        if !outcome.tail_unconfirmed {
          self.renew_v1_lease(project, &run_slug);
        }
        Ok(outcome.into_response(&run_slug, after))
      },
      | Err(failure) => Err(run_read_failure_status(failure)),
    }
  }

  /// 遠隔 run の v1 の窓を、末尾確認の共有状態を使って取得する。
  async fn remote_v1_poll(
    &self,
    target: &RunTarget,
    source: &mut ReadSource,
    run_slug: &RunSlug,
    local_failure: RunReadFailure,
  ) -> Result<V1Outcome, Status> {
    let key = (target.resolved.project.as_str().to_owned(), run_slug.as_str().to_owned());
    let state = {
      let mut states = self.remote_v1.lock().await;
      states.entry(key).or_insert_with(|| Arc::new(tokio::sync::Mutex::new(RemoteV1State::new()))).clone()
    };
    let mut state = state.lock().await;
    // 完了から 10 秒以内の結果は、同じ窓を待つ全員で共有します。時刻はサービスの時計
    // （注入された壁時計）で測ります。
    if let Some((done, outcome)) = &state.last_outcome {
      if self.now() - *done < chrono::Duration::seconds(10) {
        return Ok(outcome.clone());
      }
    }
    if state.backoff_until.is_some_and(|until| until > self.now()) {
      return Ok(state.held_outcome());
    }
    let cwd = target.resolved.cwd.clone();
    if state.unconfirmed && state.hint_total.is_some() {
      return self.remote_v1_hint(&mut state, source, &cwd, run_slug, local_failure).await;
    }
    // 全体確認: まず先頭ページを読み、末尾へ届かなければ末尾の1件だけを取り直します。
    let mut hint = state.hint_total;
    let first = match source.read_remote_run_page(&cwd, run_slug, 0, 50).await {
      | Ok(value) => value,
      | Err(error) => return Err(remote_failure_status(local_failure, &error)),
    };
    let Some(first) = validate_page(&first, run_slug, 0, 50, &mut hint) else {
      state.hint_total = hint.or(state.hint_total);
      return Ok(state.mark_unconfirmed(self.now()));
    };
    state.hint_total = Some(first.total);
    if first.total == 0 {
      if !first.rows.is_empty() {
        return Ok(state.mark_unconfirmed(self.now()));
      }
      let window = ConfirmedWindow {
        epoch:           fresh_v1_epoch(),
        records:         Vec::new(),
        oldest:          1,
        next:            0,
        omitted:         false,
        total:           0,
        last_row_json:   String::new(),
        last_success_at: self.now(),
      };
      return Ok(state.confirm(window));
    }
    let end = first.rows.len() as u64;
    if end == first.total {
      let records: Vec<RunLogRecord> =
        first.rows.iter().enumerate().map(|(index, row)| remote_record(row, index as u64)).collect();
      let last_row_json = first.rows.last().map(Value::to_string).unwrap_or_default();
      return Ok(self.confirm_remote(&mut state, records, first.total, last_row_json));
    }
    if end > first.total {
      return Ok(state.mark_unconfirmed(self.now()));
    }
    let mut hint2 = Some(first.total);
    let second = match source.read_remote_run_page(&cwd, run_slug, first.total - 1, 1).await {
      | Ok(value) => value,
      | Err(error) => return Err(remote_failure_status(local_failure, &error)),
    };
    let Some(second) = validate_page(&second, run_slug, first.total - 1, 1, &mut hint2) else {
      state.hint_total = hint2.or(state.hint_total);
      return Ok(state.mark_unconfirmed(self.now()));
    };
    if second.total != first.total || second.rows.len() != 1 {
      state.hint_total = Some(second.total);
      return Ok(state.mark_unconfirmed(self.now()));
    }
    let records = vec![remote_record(&second.rows[0], first.total - 1)];
    let last_row_json = second.rows[0].to_string();
    Ok(self.confirm_remote(&mut state, records, first.total, last_row_json))
  }

  /// 未確認の次の取得グループ。ヒントの位置の1件だけで末尾を確かめます。
  async fn remote_v1_hint(
    &self,
    state: &mut RemoteV1State,
    source: &mut ReadSource,
    cwd: &std::path::Path,
    run_slug: &RunSlug,
    local_failure: RunReadFailure,
  ) -> Result<V1Outcome, Status> {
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
      return Ok(state.mark_unconfirmed(self.now()));
    };
    if page.total != hint {
      return Ok(state.mark_unconfirmed(self.now()));
    }
    if hint == 0 {
      if !page.rows.is_empty() {
        return Ok(state.mark_unconfirmed(self.now()));
      }
      let window = ConfirmedWindow {
        epoch:           fresh_v1_epoch(),
        records:         Vec::new(),
        oldest:          1,
        next:            0,
        omitted:         false,
        total:           0,
        last_row_json:   String::new(),
        last_success_at: self.now(),
      };
      return Ok(state.confirm(window));
    }
    if page.rows.len() != 1 {
      return Ok(state.mark_unconfirmed(self.now()));
    }
    let row_json = page.rows[0].to_string();
    if let Some(confirmed) = &state.confirmed {
      if confirmed.total == hint && confirmed.last_row_json == row_json {
        let mut adopted = confirmed.clone();
        adopted.last_success_at = self.now();
        return Ok(state.confirm(adopted));
      }
    }
    let records = vec![remote_record(&page.rows[0], hint - 1)];
    Ok(self.confirm_remote(state, records, hint, row_json))
  }

  /// 確認できた窓を記録する。前回と同じ履歴なら世代を保ちます。
  fn confirm_remote(
    &self,
    state: &mut RemoteV1State,
    records: Vec<RunLogRecord>,
    total: u64,
    last_row_json: String,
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
    let window =
      ConfirmedWindow { epoch, records, oldest, next, omitted, total, last_row_json, last_success_at: self.now() };
    state.confirm(window)
  }
}
