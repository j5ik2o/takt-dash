//! GetRunUpdates の要求の検証と、v0・v1 の応答の組み立て。
//!
//! 要求の続きの位置と残り期限を読み、読み取り結果を proto の応答の形にします。
//! v1 の記録は、protobuf の符号化長と BFF の JSON の大きい側で大きさを決めます。

use std::{
  sync::atomic::{AtomicU64, Ordering},
  time::{Duration, SystemTime, UNIX_EPOCH},
};

use chrono::DateTime;
use prost::Message as _;
use serde_json::Value;
use tonic::Status;

use crate::{
  domain::RunSlug,
  grpc::{
    mapping::optional_timestamp, resolve::ReadSource, run_detail::remote_run_updates, run_read_failure_status,
    PUBLIC_PROJECTION_VERSION,
  },
  run_log::SessionActivity,
  run_progress::{read_run_updates, LogCursor, PublicRecord, RunLogHandle, RunReadFailure, RunUpdates},
  takt_dash::v1::{GetRunUpdatesResponse, RunLogLine, RunLogRecord, RunSessionActivity},
};

/// クライアントが grpc-timeout ヘッダで申告した残り期限を読む。形式は数値
/// （小数つきも可）と単位1文字（H/M/S/m/u/n）です。読めない場合は None を返します。
pub(in crate::grpc) fn client_timeout(metadata: &tonic::metadata::MetadataMap) -> Option<Duration> {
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
  // 桁あふれする申告は、期限として扱わず None を返します（範囲外の Duration を
  // 作ったり、計算で panic したりしないため）。
  let whole: u128 = whole.parse().ok()?;
  let fraction_nanos = if fraction.is_empty() {
    0
  } else {
    let divisor = 10u128.checked_pow(u32::try_from(fraction.len()).ok()?)?;
    fraction.parse::<u128>().ok()?.checked_mul(scale)? / divisor
  };
  let nanos = whole.checked_mul(scale)?.checked_add(fraction_nanos)?;
  u64::try_from(nanos).ok().map(Duration::from_nanos)
}

/// 要求の続きの位置を検証する。世代と番号は両方を送るか両方を省き、どちらも負でない値です。
pub(in crate::grpc) fn parse_log_cursor(
  epoch: Option<i64>,
  after_sequence: Option<i64>,
) -> Result<Option<LogCursor>, Status> {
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
pub(in crate::grpc) async fn read_updates_response(
  run_logs: &RunLogHandle,
  source: &mut ReadSource,
  cwd: &std::path::Path,
  run_slug: RunSlug,
  after: Option<LogCursor>,
  deadline: tokio::time::Instant,
) -> Result<GetRunUpdatesResponse, Status> {
  match read_run_updates(run_logs, run_slug.clone(), after).await {
    | Ok(updates) => Ok(run_updates_response(&run_slug, updates)),
    | Err(RunReadFailure::Missing) => {
      Ok(GetRunUpdatesResponse { run_slug: run_slug.as_str().to_owned(), logs_removed: true, ..Default::default() })
    },
    | Err(failure @ (RunReadFailure::NotListed | RunReadFailure::Unreadable(_) | RunReadFailure::Unsupported(_))) => {
      let updates = remote_run_updates(source, cwd, &run_slug, after, failure, deadline).await?;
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
    public_projection_version: PUBLIC_PROJECTION_VERSION,
    last_success_at:           None,
    tail_unconfirmed:          false,
  }
}

// v1（記録の窓）の組み立て。

/// v1 の窓の世代を作る。起動時刻のミリ秒と割当番号で、JavaScript の安全な整数に収めます。
pub(super) fn fresh_v1_epoch() -> u64 {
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
pub(super) fn record_json_len(record: &RunLogRecord) -> usize {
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
pub(super) fn to_record(record: &PublicRecord) -> RunLogRecord {
  let mut proto = RunLogRecord {
    source:           record.source().to_owned(),
    filename:         record.filename().to_owned(),
    kind:             record.kind().to_owned(),
    recorded_at:      optional_timestamp(record.recorded_at()),
    time_approximate: record.time_approximate(),
    step:             record.step().unwrap_or_default().to_owned(),
    iteration:        record.iteration(),
    sequence:         i64::try_from(record.sequence()).unwrap_or(i64::MAX),
    redacted_json:    record.json().to_owned(),
    truncated:        record.truncated(),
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

pub(super) fn activity_proto(activity: &SessionActivity) -> RunSessionActivity {
  RunSessionActivity {
    latest_tool:    activity.latest_tool.clone(),
    tool_use_count: i64::try_from(activity.tool_use_count).unwrap_or(i64::MAX),
    updated_at:     optional_timestamp(activity.updated_at),
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn client_timeout_rejects_a_duration_out_of_range() {
    let mut metadata = tonic::metadata::MetadataMap::new();
    metadata.insert("grpc-timeout", "1.5S".parse().unwrap());
    assert_eq!(client_timeout(&metadata), Some(Duration::from_millis(1500)));

    metadata.insert("grpc-timeout", format!("{}H", u128::MAX).parse().unwrap());
    assert_eq!(client_timeout(&metadata), None);
  }
}
