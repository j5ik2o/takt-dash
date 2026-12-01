//! 遠隔 run の v1 の状態と、takt_get_run のページ応答の検証・取得（issue #80 A1）。
//!
//! 状態は確認済みの窓・総件数のヒント・未確認の印・確定した輸送の失敗を、
//! 成功の共有とは別に持ちます。ページ応答は、要約の run・集合名・offset・
//! 総件数・返却件数・各行の index・次ページの位置がすべて一致したときだけ
//! 採用し、末尾の確認が取れたときだけ窓を確定します。

use std::{
  collections::HashMap,
  sync::{Arc, Mutex},
};

use chrono::{DateTime, Utc};
use prost::Message as _;
use serde_json::Value;
use tonic::Status;

use super::{
  fetch::SharedStatus,
  response::{activity_proto, fresh_v1_epoch, record_json_len, to_record},
};
use crate::{
  domain::RunSlug,
  grpc::{
    mapping::optional_timestamp, resolve::ReadSource, run_detail::remote_failure_status, PUBLIC_PROJECTION_VERSION,
  },
  run_log::SessionActivity,
  run_progress::{LogCursor, PublicRecord, RunReadFailure},
  takt_dash::v1::{GetRunUpdatesResponse, RunLogRecord},
};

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
  /// 確定した時点で、末尾行の識別値に縮約がかかっていたか。縮約された値は
  /// 同一行の証明に使えません。
  tail_reduced:    bool,
  last_success_at: DateTime<Utc>,
}

/// 遠隔 v1 の1回の取得結果。確認済みの窓か、未確認のまま保持する窓です。
#[derive(Clone)]
pub(super) struct V1Outcome {
  epoch: u64,
  records: Vec<RunLogRecord>,
  oldest: u64,
  next: u64,
  omitted: bool,
  pub(super) tail_unconfirmed: bool,
  last_success_at: Option<DateTime<Utc>>,
}

impl V1Outcome {
  pub(super) fn into_response(self, run_slug: &RunSlug, after: Option<LogCursor>) -> GetRunUpdatesResponse {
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
      public_projection_version: PUBLIC_PROJECTION_VERSION,
      last_success_at: optional_timestamp(self.last_success_at),
      tail_unconfirmed: self.tail_unconfirmed,
    }
  }
}

/// 遠隔 run の v1 状態の共有表。(プロジェクト, run) ごとにサービスが持ちます。
/// 状態の置き場は標準の Mutex で、共有取得の完了時に、取得の表と同じ鍵のもとで
/// 権利の確認・結果の採用・登録の終了を一括で行います。
pub(in crate::grpc) type RemoteV1States = Arc<Mutex<HashMap<super::admission::V1Key, Arc<Mutex<RemoteV1State>>>>>;

/// プロジェクトごとに保持する遠隔 run の v1 状態の上限。ローカルの v1 の枠と
/// 入場の上限（[`TaktDashServiceImpl::admit_v1`]）に合わせた32件です。
/// プロジェクトをまたぐ固定の全体上限は置きません。
pub(super) const MAX_REMOTE_V1_STATES_PER_PROJECT: usize = 32;

/// 遠隔 run の v1 の状態。(プロジェクト, run) ごとにサービスが持ちます。
#[derive(Clone)]
pub(in crate::grpc) struct RemoteV1State {
  confirmed:                Option<ConfirmedWindow>,
  hint_total:               Option<u64>,
  unconfirmed:              bool,
  pub(super) backoff_until: Option<DateTime<Utc>>,
  backoff_step:             u32,
  pub(super) last_outcome:  Option<(DateTime<Utc>, V1Outcome)>,
  /// 最後に確定した輸送の失敗と、その時刻。確認済みの窓や成功時刻とは別に持ち、
  /// 完了から10秒の間だけ、同じ窓を待つ全員で共有します。
  pub(super) last_failure:  Option<(DateTime<Utc>, SharedStatus)>,
  /// 最後に触れた時刻（サービスの時計）。保持の上限で捨てる候補の判定に使います。
  pub(super) last_touched:  DateTime<Utc>,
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
  pub(super) fn capacity_outcome() -> V1Outcome {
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

  pub(super) fn held_outcome(&self) -> V1Outcome {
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

  pub(super) fn mark_unconfirmed(&mut self, now: DateTime<Utc>) -> V1Outcome {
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
#[derive(Clone)]
struct Page {
  total:     u64,
  rows:      Vec<Value>,
  reduction: Reduction,
}

/// MCP 応答の縮約の状態。TAKT 0.77.0 が応答全体の64 KiB上限で値を短くした
/// ときだけ、ルートに `truncated`・`omissions`・`omittedDetails` が付きます。
/// ページ側の `stepLogPage.truncated` は「全件を含むか」の印であり、位置と
/// 同一性の判断には使いません（issue #80 A1）。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Reduction {
  /// ルートに縮約の印が無い通常の応答。
  None,
  /// 縮約はあるが、比較する行には及ばないことを全件確認できた。
  Clear,
  /// 縮約が、比較する行に及ぶ可能性がある。
  RowAffected,
  /// 縮約の情報が欠落・型不正・詳細不明で、影響を絞れない。
  Unknown,
}

/// 応答ルートの縮約情報を判定する。印がある場合は、省略の一覧が型どおりに
/// 全件読め、詳細の欠落が0の場合だけ影響を判定します。配列の位置は `[]` に
/// 正規化されるため行別の印にはならず、`stepLogs` の行やページそのものに
/// 触れる印は、比較予定の行にも及ぶものとして扱います。
fn reduction_of(value: &Value) -> Reduction {
  match value.get("truncated") {
    | None | Some(Value::Bool(false)) => {
      // 既知の通常形は、3項目とも無い応答だけです。印の一部だけが
      // ある応答は矛盾として、同一性と変化の証拠に使いません。
      if value.get("omissions").is_some() || value.get("omittedDetails").is_some() {
        Reduction::Unknown
      } else {
        Reduction::None
      }
    },
    | Some(Value::Bool(true)) => {
      let Some(omissions) = value.get("omissions").and_then(Value::as_array) else {
        return Reduction::Unknown;
      };
      let Some(details) = value.get("omittedDetails").and_then(Value::as_u64) else {
        return Reduction::Unknown;
      };
      if details > 0 || details >= (1 << 53) {
        return Reduction::Unknown;
      }
      let mut affects = false;
      for omission in omissions {
        let Some(path) = omission.get("path").and_then(Value::as_str) else {
          return Reduction::Unknown;
        };
        let (Some(total_bytes), Some(returned_bytes)) =
          (omission.get("totalBytes").and_then(Value::as_u64), omission.get("returnedBytes").and_then(Value::as_u64))
        else {
          return Reduction::Unknown;
        };
        if returned_bytes > total_bytes {
          return Reduction::Unknown;
        }
        affects = affects
          || path.is_empty()
          || path == "stepLogs"
          || path.starts_with("stepLogs[")
          || path.starts_with("stepLogs.")
          || path == "stepLogPage"
          || path.starts_with("stepLogPage.")
          || path.starts_with("stepLogPage[");
      }
      if affects {
        Reduction::RowAffected
      } else {
        Reduction::Clear
      }
    },
    | Some(_) => Reduction::Unknown,
  }
}

/// このページの末尾行を、同一行の証明に使えるか。証明には、比較する両方の
/// 時点で縮約のない識別値が必要です。
fn identity_usable(page: &Page) -> bool {
  matches!(page.reduction, Reduction::None | Reduction::Clear)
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
  Some(Page { total, rows, reduction: reduction_of(value) })
}

/// 遠隔の stepLogs の1行から公開記録を作る。共通の型付き射影
/// （`PublicRecord::remote_completion`）だけを通します。
fn remote_record(row: &Value, index: u64) -> RunLogRecord {
  to_record(&PublicRecord::remote_completion(row, index))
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

/// 状態の写しに対して末尾確認の取得を行い、更新後の状態と結果を返す。
pub(super) async fn fetch_remote_v1(
  mut state: RemoteV1State,
  mut source: ReadSource,
  cwd: std::path::PathBuf,
  run_slug: RunSlug,
  local_failure: RunReadFailure,
  clock: crate::grpc::Clock,
) -> (RemoteV1State, Result<V1Outcome, Status>) {
  if state.unconfirmed && state.hint_total.is_some() {
    let result = fetch_remote_v1_hint(&mut state, &mut source, &cwd, &run_slug, local_failure, &clock).await;
    return (state, result);
  }
  // 確認済みの窓がある場合は、全体を読み直す前に、確認済みの末尾の位置から
  // 照合します（設計657856cの77–82行）。末尾の1件と総数が前回と同じなら、窓は
  // 変わっていないため、成功時刻だけを完了時点へ進めて同じ窓を採用します。
  // 照合の頁で総数を検証できれば、その総数から求めた末尾の1件までで新しい
  // 窓を確定します。1組の呼び出しは全ての枝で最大2回です。照合の頁が検証を
  // 通らない場合と、検証できた頁の形だけでは確定できない場合は、既存の窓と
  // 鮮度を保ったまま、この組を終えます。
  if let Some(confirmed) = &state.confirmed {
    if confirmed.total >= 1 {
      let offset = confirmed.total - 1;
      let value = match source.read_remote_run_page(&cwd, &run_slug, offset, 50).await {
        | Ok(value) => value,
        | Err(error) => return (state, Err(remote_failure_status(local_failure, &error))),
      };
      let mut seen_total = state.hint_total;
      match validate_page(&value, &run_slug, offset, 50, &mut seen_total) {
        | Some(page) => {
          state.hint_total = seen_total.or(state.hint_total);
          let row_json = if page.rows.len() == 1 { page.rows[0].to_string() } else { String::new() };
          if page.total == confirmed.total && page.rows.len() == 1 && row_json == confirmed.last_row_json {
            if identity_usable(&page) {
              if !confirmed.tail_reduced {
                let mut adopted = confirmed.clone();
                adopted.last_success_at = (clock)();
                let outcome = state.confirm(adopted);
                return (state, Ok(outcome));
              }
              // 前回の末尾は縮約済みで、今は縮約のない完全な末尾が得られました。
              // 縮約済みの旧窓へは連結せず、完全な末尾だけの新しい世代として
              // 確定します（issue #80 A1 の N04）。両側が不明な場合は下で保持します。
              let records = vec![remote_record(&page.rows[0], page.total - 1)];
              state.hint_total = Some(page.total);
              let outcome = confirm_remote(&mut state, records, page.total, row_json, false, (clock)());
              return (state, Ok(outcome));
            }
            // 末尾の表示値が一致しても、どちらかの時点で識別値に縮約が
            // かかっていれば同一行とは確定できません。窓と位置と鮮度を
            // 保って、未確認としてこの組を終えます。
            let outcome = state.mark_unconfirmed((clock)());
            return (state, Ok(outcome));
          }
          if page.total == confirmed.total && page.rows.len() == 1 && !identity_usable(&page) {
            // 総数は同じで、末尾の差は縮約された表示値の範囲でしか
            // 観測できていません。同一性も変化も証明できないため、
            // 新しい世代にはせず、窓と位置と鮮度を保ちます。
            let outcome = state.mark_unconfirmed((clock)());
            return (state, Ok(outcome));
          }
          if page.total == confirmed.total && page.rows.len() == 1 && confirmed.total > 50 {
            // 総数が同じまま末尾だけが作り直された場合。総数が50を超える窓は
            // 末尾の1件だけを持つため、検証済みの照合の頁がそのまま新しい
            // 世代の末尾になり、全体確認へ進まずにこの1回で確定します。
            // 総数が50以下の窓は全件を持つため、末尾だけの窓へは置き換えず、
            // 従来どおり全体確認へ進みます。
            let records = vec![remote_record(&page.rows[0], page.total - 1)];
            state.hint_total = Some(page.total);
            let outcome = confirm_remote(&mut state, records, page.total, row_json, !identity_usable(&page), (clock)());
            return (state, Ok(outcome));
          }
          if page.total == confirmed.total && page.rows.len() == 1 {
            // 総数が同じまま末尾だけが作り直され、窓は全件を持つ短い履歴の
            // 場合。末尾だけの窓へは置き換えません。総数が1件なら照合の頁が
            // そのまま全体です。そうでなければ先頭の頁を2回目として取り、
            // 検証できた総数の末尾まで届いた場合だけ確定します。届かない
            // 場合は、既存の窓を保ってこの組を終えます。
            if offset == 0 {
              let records = vec![remote_record(&page.rows[0], 0)];
              state.hint_total = Some(page.total);
              let outcome =
                confirm_remote(&mut state, records, page.total, row_json, !identity_usable(&page), (clock)());
              return (state, Ok(outcome));
            }
            let first_value = match source.read_remote_run_page(&cwd, &run_slug, 0, 50).await {
              | Ok(value) => value,
              | Err(error) => return (state, Err(remote_failure_status(local_failure, &error))),
            };
            let mut first_hint = Some(page.total);
            let first = validate_page(&first_value, &run_slug, 0, 50, &mut first_hint);
            match first {
              | Some(first) if first.total == page.total && first.rows.len() as u64 == first.total => {
                let records: Vec<RunLogRecord> =
                  first.rows.iter().enumerate().map(|(index, row)| remote_record(row, index as u64)).collect();
                let last_row_json = first.rows.last().map(Value::to_string).unwrap_or_default();
                state.hint_total = Some(first.total);
                let outcome =
                  confirm_remote(&mut state, records, first.total, last_row_json, !identity_usable(&first), (clock)());
                return (state, Ok(outcome));
              },
              | Some(first) if first.total == page.total => {
                // 先頭の頁は検証できたが、大きさの上限で末尾まで届きません
                // でした。2つの応答の行は連結せず、末尾を含む照合の頁の連続
                // 部分（末尾の1件）だけを、省略付きの新しい世代として採用
                // します（設計657856cの77–82行）。
                let records = vec![remote_record(&page.rows[0], page.total - 1)];
                state.hint_total = Some(page.total);
                let outcome =
                  confirm_remote(&mut state, records, page.total, row_json, !identity_usable(&page), (clock)());
                return (state, Ok(outcome));
              },
              | _ => {
                let outcome = state.mark_unconfirmed((clock)());
                return (state, Ok(outcome));
              },
            }
          }
          if page.total == 0 {
            // 空への縮小。照合が先頭からなら、その頁が空の確定です。そうで
            // なければ (0, 1) の頁を2回目として空を確かめます。どちらでも
            // 確かめられなければ、既存の窓を保ってこの組を終えます。
            if offset == 0 && page.rows.is_empty() {
              let outcome = confirm_empty(&mut state, (clock)());
              return (state, Ok(outcome));
            }
            if offset == 0 {
              let outcome = state.mark_unconfirmed((clock)());
              return (state, Ok(outcome));
            }
            let verify_value = match source.read_remote_run_page(&cwd, &run_slug, 0, 1).await {
              | Ok(value) => value,
              | Err(error) => return (state, Err(remote_failure_status(local_failure, &error))),
            };
            let mut verify_hint = Some(0);
            match validate_page(&verify_value, &run_slug, 0, 1, &mut verify_hint) {
              | Some(verify) if verify.total == 0 && verify.rows.is_empty() => {
                state.hint_total = Some(0);
                let outcome = confirm_empty(&mut state, (clock)());
                return (state, Ok(outcome));
              },
              | _ => {
                let outcome = state.mark_unconfirmed((clock)());
                return (state, Ok(outcome));
              },
            }
          }
          if page.total != confirmed.total {
            // 総数が変わった窓の確定。全体確認と同じく、窓は末尾の1件だけを
            // 持ちます。照合の頁が新しい末尾まで届いていればその最後の行が
            // 末尾であり、届いていなければ末尾の1件だけをもう1回で取り直
            // します。照合の頁が空でも、検証できた総数から末尾を取り直し
            // ます（縮小で照合の位置が範囲外になった場合です）。
            let new_total = page.total;
            let reached_tail = !page.rows.is_empty() && offset + page.rows.len() as u64 == new_total;
            let (records, last_row_json, tail_reduced) = if reached_tail {
              let last = page.rows.last().expect("照合の頁に行があります");
              (vec![remote_record(last, new_total - 1)], last.to_string(), !identity_usable(&page))
            } else {
              let tail_value = match source.read_remote_run_page(&cwd, &run_slug, new_total - 1, 1).await {
                | Ok(value) => value,
                | Err(error) => return (state, Err(remote_failure_status(local_failure, &error))),
              };
              let mut tail_hint = Some(new_total);
              let Some(tail_page) = validate_page(&tail_value, &run_slug, new_total - 1, 1, &mut tail_hint) else {
                state.hint_total = tail_hint.or(state.hint_total);
                let outcome = state.mark_unconfirmed((clock)());
                return (state, Ok(outcome));
              };
              if tail_page.total != new_total || tail_page.rows.len() != 1 {
                state.hint_total = Some(tail_page.total);
                let outcome = state.mark_unconfirmed((clock)());
                return (state, Ok(outcome));
              }
              (
                vec![remote_record(&tail_page.rows[0], new_total - 1)],
                tail_page.rows[0].to_string(),
                !identity_usable(&tail_page),
              )
            };
            state.hint_total = Some(new_total);
            let outcome = confirm_remote(&mut state, records, new_total, last_row_json, tail_reduced, (clock)());
            return (state, Ok(outcome));
          }
          // 総数は同じでも、照合の頁の形（行が無い、または検証できた総数を
          // 超える行がある）だけでは確定できません。既存の窓と鮮度を保って
          // この組を終えます。
          let outcome = state.mark_unconfirmed((clock)());
          return (state, Ok(outcome));
        },
        | None => {
          // 照合の頁が検証を通らない場合は、既存の窓と鮮度を保ってこの組を
          // 終えます。全体確認へ進むと、組の上限である2回を超えます。
          state.hint_total = seen_total.or(state.hint_total);
          let outcome = state.mark_unconfirmed((clock)());
          return (state, Ok(outcome));
        },
      }
    }
  }
  // 全体確認: まず先頭ページを読み、末尾へ届かなければ末尾の1件だけを取り直します。
  let mut hint = state.hint_total;
  let first = {
    let value = match source.read_remote_run_page(&cwd, &run_slug, 0, 50).await {
      | Ok(value) => value,
      | Err(error) => return (state, Err(remote_failure_status(local_failure, &error))),
    };
    let Some(page) = validate_page(&value, &run_slug, 0, 50, &mut hint) else {
      state.hint_total = hint.or(state.hint_total);
      let outcome = state.mark_unconfirmed((clock)());
      return (state, Ok(outcome));
    };
    page
  };
  state.hint_total = Some(first.total);
  if first.total == 0 {
    if !first.rows.is_empty() {
      let outcome = state.mark_unconfirmed((clock)());
      return (state, Ok(outcome));
    }
    let outcome = confirm_empty(&mut state, (clock)());
    return (state, Ok(outcome));
  }
  let end = first.rows.len() as u64;
  if end == first.total {
    let records: Vec<RunLogRecord> =
      first.rows.iter().enumerate().map(|(index, row)| remote_record(row, index as u64)).collect();
    let last_row_json = first.rows.last().map(Value::to_string).unwrap_or_default();
    let outcome = confirm_remote(&mut state, records, first.total, last_row_json, !identity_usable(&first), (clock)());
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
    let outcome = confirm_remote(&mut state, records, first.total, last_row_json, !identity_usable(&second), (clock)());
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
  clock: &crate::grpc::Clock,
) -> Result<V1Outcome, Status> {
  let hint = state.hint_total.expect("ヒントの総件数があります");
  let offset = hint.saturating_sub(1);
  let value = match source.read_remote_run_page(cwd, run_slug, offset, 1).await {
    | Ok(value) => value,
    | Err(error) => return Err(remote_failure_status(local_failure, &error)),
  };
  // 成功時刻・共有・未確認の戻しは、取得が完了した時点の時刻で測ります。
  // 開始時点の時刻を使うと、遅い取得ほど共有が早く切れてしまいます。
  let now = (clock)();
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
    return Ok(confirm_empty(state, now));
  }
  if page.rows.len() != 1 {
    return Ok(state.mark_unconfirmed(now));
  }
  let row_json = page.rows[0].to_string();
  if let Some(confirmed) = &state.confirmed {
    if confirmed.total == hint && confirmed.last_row_json == row_json {
      if identity_usable(&page) {
        if !confirmed.tail_reduced {
          let mut adopted = confirmed.clone();
          adopted.last_success_at = now;
          return Ok(state.confirm(adopted));
        }
        // 縮約済みの旧末尾より、縮約のない完全な末尾が得られました。旧窓へ
        // 連結せず、完全な末尾だけの新しい世代として確定します。
        let records = vec![remote_record(&page.rows[0], hint - 1)];
        return Ok(confirm_remote(state, records, hint, row_json, false, now));
      }
      // 表示値が一致しても、縮約のため同一行とは確定できません。
      return Ok(state.mark_unconfirmed(now));
    }
  }
  if let Some(confirmed) = &state.confirmed {
    if confirmed.total == hint && !identity_usable(&page) {
      // ヒントの再照会でも、縮約された値の差だけでは変化を確定しません。
      return Ok(state.mark_unconfirmed(now));
    }
  }
  let records = vec![remote_record(&page.rows[0], hint - 1)];
  Ok(confirm_remote(state, records, hint, row_json, !identity_usable(&page), now))
}

/// 空の窓を記録する。空から空への確認は世代を保ち、記録がある窓から
/// 空への変化は新しい世代で reset します。
fn confirm_empty(state: &mut RemoteV1State, now: DateTime<Utc>) -> V1Outcome {
  let epoch = match &state.confirmed {
    | Some(previous) if previous.total == 0 => previous.epoch,
    | _ => fresh_v1_epoch(),
  };
  let window = ConfirmedWindow {
    epoch,
    records: Vec::new(),
    oldest: 1,
    next: 0,
    omitted: false,
    total: 0,
    last_row_json: String::new(),
    tail_reduced: false,
    last_success_at: now,
  };
  state.confirm(window)
}

/// 確認できた窓を記録する。前回と同じ履歴なら世代を保ちます。ただし、
/// どちらかの時点で末尾の識別値に縮約がかかっていた場合は、同じ履歴とは
/// 証明できないため世代を保ちません。
fn confirm_remote(
  state: &mut RemoteV1State,
  records: Vec<RunLogRecord>,
  total: u64,
  last_row_json: String,
  tail_reduced: bool,
  now: DateTime<Utc>,
) -> V1Outcome {
  let (records, trimmed) = trim_window(records);
  let oldest = records.first().map_or(1, |record| u64::try_from(record.sequence).unwrap_or(1));
  let next = records.last().map_or(0, |record| u64::try_from(record.sequence).unwrap_or(0));
  let omitted = trimmed || oldest > 1;
  let epoch = match &state.confirmed {
    | Some(previous)
      if previous.total == total
        && previous.last_row_json == last_row_json
        && previous.records == records
        && !tail_reduced
        && !previous.tail_reduced =>
    {
      previous.epoch
    },
    | _ => fresh_v1_epoch(),
  };
  let window =
    ConfirmedWindow { epoch, records, oldest, next, omitted, total, last_row_json, tail_reduced, last_success_at: now };
  state.confirm(window)
}
