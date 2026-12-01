//! GetRunUpdates の要求の検証と応答の組み立て。
//!
//! 本体ログの追記分の読み取りは [`crate::run_progress`] が行い、ここでは proto の要求値を
//! 続きの位置に変換し、読み取り結果を proto の応答の形にします。ローカルで続きを読めない
//! run は、[`super::run_detail`] の takt_get_run 経路へ委ねます。
//!
//! v1（記録の窓）は `record_version` に 1 を明示した要求だけに返します（issue #80 A1）。
//! ローカルの窓は集計が持つ公開記録から、遠隔の窓は takt_get_run のページの末尾確認から
//! 組み立てます。v0 の行とは世代も番号も共有しません。
//!
//! 応答の組み立ては [`response`]、保持枠は [`admission`]、遠隔の状態と取得は
//! [`remote`]、共有取得は [`fetch`] が持ちます。

mod admission;
mod fetch;
mod remote;
mod response;

use std::{
  collections::{HashMap, HashSet},
  sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
  },
};

pub(crate) use admission::RetiredKeys;
use admission::{V1Admission, NEXT_V1_LEASE_ORDER};
pub(super) use admission::{V1Key, V1Lease, V1ProtectedSets, V1RetiredKeys};
use chrono::{DateTime, Utc};
pub(super) use fetch::V1Jobs;
use fetch::{run_v1_job, V1Job, V1JobEntry, V1Waiter, NEXT_V1_JOB_GENERATION};
pub(super) use remote::RemoteV1States;
use remote::{RemoteV1State, V1Outcome, MAX_REMOTE_V1_STATES_PER_PROJECT};
use response::{activity_proto, to_record};
pub(super) use response::{client_timeout, parse_log_cursor, read_updates_response};
use tonic::Status;

use super::{mapping::optional_timestamp, resolve::RunTarget, run_read_failure_status, TaktDashServiceImpl};
use crate::{
  domain::{RunSlug, ServerHost},
  run_progress::{read_run_updates_v1, LogCursor, RunLogHandle, RunReadFailure},
  takt_dash::v1::GetRunUpdatesResponse,
};

fn v1_key(project: &str, host: &ServerHost, run_slug: &RunSlug) -> V1Key {
  (project.to_owned(), host.generation_key(), run_slug.as_str().to_owned())
}

/// その窓の確定した取得の失敗が、いまも共有の期限（失敗から10秒）の中に
/// あるか。入場の候補の判定で、共有が生きている窓の状態を残すために使います。
fn failure_being_shared(
  states: &std::collections::HashMap<V1Key, Arc<Mutex<RemoteV1State>>>,
  key: &V1Key,
  now: DateTime<Utc>,
) -> bool {
  let Some(state) = states.get(key) else {
    return false;
  };
  let state = state.lock().unwrap_or_else(|error| error.into_inner());
  state.last_failure.as_ref().is_some_and(|(failed_at, _)| *failed_at + chrono::Duration::seconds(10) > now)
}

impl TaktDashServiceImpl {
  /// プロジェクトの v1 閲覧保護の集合を返す。無ければ作ります。
  pub(super) fn v1_protected_set(&self, project: &str) -> Arc<Mutex<HashSet<RunSlug>>> {
    let mut sets = self.v1_protected.lock().unwrap_or_else(|error| error.into_inner());
    sets.entry(project.to_owned()).or_insert_with(|| Arc::new(Mutex::new(HashSet::new()))).clone()
  }

  /// 入場・lease の表から、プロジェクトの閲覧保護の集合を作り直す。参照があるか
  /// lease が残っている run だけが残ります。
  fn rebuild_v1_protected(&self, project: &str, leases: &HashMap<V1Key, V1Lease>) {
    let set = self.v1_protected_set(project);
    let Ok(mut guard) = set.lock() else {
      return;
    };
    guard.clear();
    guard.extend(
      leases
        .keys()
        .filter(|(name, _, _)| name == project)
        .filter_map(|(_, _, slug)| RunSlug::try_from(slug.as_str()).ok()),
    );
  }

  /// v1 の窓の入場を取る。プロジェクトごとに 32 枠で、参照か lease がある枠は保護します。
  /// 保護の対象は集計と共有する集合へも反映し、窓の追い出しと整理でも守ります。
  ///
  /// 既にある窓の再入場では、ほかの窓を退避させません。新しい窓の入場で枠が
  /// 埋まっている場合は、参照が無く lease が切れた候補のうち最も古い1件だけを、
  /// 入場と一体で退避させます（遠隔の状態とローカルの集計の両方へ退避の鍵を積み
  /// ます）。枠に空きがある入場では退避しません。lease を更新したことがない窓も、
  /// 参照が無ければ候補にします。ただし、確定した取得の失敗を共有している間
  /// （失敗の時刻から10秒）は、状態を残すため候補にしません。成功の lease
  /// （60秒）と確定失敗の共有期限は、従来どおり候補の判定で守ります。候補が
  /// 無ければ上限のエラーを返し、保護中の窓は追い出しません。
  ///
  /// 退避の記録が上限で落ちた鍵の遠隔の状態は、入場と同じ区間で捨てます。
  /// 状態の表と入場の記録は、遠隔の取得側と同じ順序（状態、入場の記録の順）で
  /// 取り、退避の決定から状態の削除までをその区間の中で済ませます。後続の
  /// 取得は、退避前の状態か、状態が無いことのどちらかだけを見て、入場だけが
  /// 済んで状態が残る中間の状態を見ません。入場と状態の削除を分けた手順へ
  /// 戻すと、その RPC の取消で削除が失われることと、後続が中間の状態を
  /// 取得することの両方が起きます。記録だけが落ちて状態が残る組み合わせも
  /// 作りません。
  pub(super) fn admit_v1(&self, project: &str, host: &ServerHost, run_slug: &RunSlug) -> Result<V1Admission, Status> {
    let key = v1_key(project, host, run_slug);
    let now = self.now();
    let mut states = self.remote_v1.lock().unwrap_or_else(|error| error.into_inner());
    let mut leases = self.v1_leases.lock().map_err(|_| Status::internal("v1 の入場記録を取得できませんでした。"))?;
    if let Some(lease) = leases.get_mut(&key) {
      lease.refs += 1;
      self.rebuild_v1_protected(project, &leases);
      return Ok(V1Admission { leases: self.v1_leases.clone(), key, active: Arc::new(AtomicBool::new(true)) });
    }
    let mut pruned = Vec::new();
    let count = leases.keys().filter(|(name, _, _)| name == project).count();
    if count >= 32 {
      let victim = leases
        .iter()
        .filter(|(candidate, lease)| {
          // 確定した取得の失敗は、成功の lease（60秒）の期限と独立に、失敗から
          // 10秒のあいだ退避の候補にしません。最後の待ち手が失敗を回収せずに
          // 離れても保護し、期限が切れた後に初めて候補へ戻します。
          candidate.0 == project
            && lease.refs == 0
            && !failure_being_shared(&states, candidate, now)
            && (lease.until.is_some_and(|until| until <= now) || lease.until.is_none())
        })
        .min_by_key(|(candidate, lease)| (lease.until, lease.order, (*candidate).clone()))
        .map(|(candidate, _)| candidate.clone());
      match victim {
        | Some(victim) => {
          leases.remove(&victim);
          if let Ok(mut keys) = self.remote_v1_retired.lock() {
            pruned = keys.insert(victim.clone());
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
    // 落ちた鍵の遠隔の状態を、状態の表の鍵を持ったまま捨てます。取得側の
    // 状態の参照はこの区間の前か後のどちらかになり、退避済みの窓が再入場へ
    // 渡ることはありません。
    for candidate in &pruned {
      states.remove(candidate);
    }
    Ok(V1Admission { leases: self.v1_leases.clone(), key, active: Arc::new(AtomicBool::new(true)) })
  }

  /// v1 の poll の成功を記録し、完了時点から 60 秒の lease を付けます。
  fn renew_v1_lease(&self, project: &str, host: &ServerHost, run_slug: &RunSlug) {
    let key = v1_key(project, host, run_slug);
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
    deadline: tokio::time::Instant,
  ) -> Result<GetRunUpdatesResponse, Status> {
    let project = target.resolved.project.as_str();
    let host = &target.resolved.host;
    let admission = self.admit_v1(project, host, &run_slug)?;
    // 入場でこの窓の退避が決まっていたら、集計を捨ててから読み直します。退避の
    // 鍵の受け取りと破棄は、読みと同じ集計の鍵の中で行います。同時に再入場した
    // 読みが、退避前の集計と退避後の集計に分かれて別々の世代を返さないためです。
    let retired_keys = self.local_v1_retired.clone();
    let retired_key = v1_key(project, host, &run_slug);
    let retirement = Box::new(move || retired_keys.lock().map(|mut keys| keys.remove(&retired_key)).unwrap_or(false));
    let local = read_run_updates_v1(
      run_logs,
      run_slug.clone(),
      after,
      Some(self.v1_protected_set(project)),
      Some(admission.guard()),
      Some(retirement),
    )
    .await;
    match local {
      | Ok(updates) => {
        self.renew_v1_lease(project, host, &run_slug);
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
      | Err(failure @ (RunReadFailure::NotListed | RunReadFailure::Unreadable(_) | RunReadFailure::Unsupported(_))) => {
        // 遠隔へ切り替える直前に絶対期限を確かめます。ローカルの段で
        // 尽きていたら、遠隔の作業は始めずにローカルの分類で返します
        // （issue #80 A1、設計69・177行）。
        if tokio::time::Instant::now() >= deadline {
          return Err(Status::deadline_exceeded("取得に時間がかかっています。"));
        }
        let outcome = self.remote_v1_poll(target, &run_slug, failure, deadline).await?;
        if !outcome.tail_unconfirmed {
          self.renew_v1_lease(project, host, &run_slug);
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
    deadline: tokio::time::Instant,
  ) -> Result<V1Outcome, Status> {
    let key = v1_key(target.resolved.project.as_str(), &target.resolved.host, run_slug);
    let state = {
      let mut states = self.remote_v1.lock().unwrap_or_else(|error| error.into_inner());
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
          states.keys().filter(|(project, _, _)| project == &key.0).count() >= MAX_REMOTE_V1_STATES_PER_PROJECT;
        if project_full {
          let victim = {
            let jobs = self.remote_v1_jobs.lock().unwrap_or_else(|error| error.into_inner());
            let leases = self.v1_leases.lock().unwrap_or_else(|error| error.into_inner());
            let now = self.now();
            let mut best: Option<(V1Key, DateTime<Utc>)> = None;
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
    // 直近の結果の再確認・状態の写しの取得・組への参加と登録は、組の表から
    // 状態の順で1つの区間にまとめます。写しと登録の間に別の組が完了して
    // 状態を進めていた場合、古い写しで新しい組を作ると、確定した窓が古い
    // 取得で戻ってしまいます。外部の取得はこの区間に入れません。
    let (waiter, mut outcome_rx) = {
      let mut jobs =
        self.remote_v1_jobs.lock().map_err(|_| Status::internal("共有取得の表を取得できませんでした。"))?;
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
    // 組の結果を待ちます。待ちの上限は、要求の受信時点で固定した絶対期限です。
    // ローカル読みや対象の解決に使った時間も含むため、後から来た待ち手が共有組の
    // 上限を伸ばすことはありません。自分の期限へ達したら、組はほかの待ち手の
    // ために残し、遠隔の段で期限へ達したことを期限切れとして分類して返します。
    // 共有の結果や失敗の共有へは広げません。future が落ちればガードが参照だけを
    // 外します（最後の待ち手なら組を片付けます）。
    let wait_deadline = deadline;
    let result = loop {
      if let Some(result) = outcome_rx.borrow().clone() {
        break result;
      }
      match tokio::time::timeout_at(wait_deadline, outcome_rx.changed()).await {
        | Ok(Ok(())) => {},
        | Ok(Err(_)) => {
          // 組が結果を残さずに終わった場合は、確認済みの窓を保持して返します。
          let state = state.lock().unwrap_or_else(|error| error.into_inner());
          return Ok(state.held_outcome());
        },
        | Err(_) => {
          return Err(super::run_detail::remote_timeout_status());
        },
      }
    };
    drop(waiter);
    match &*result {
      | Ok(outcome) => Ok(outcome.clone()),
      | Err(shared) => {
        // 確定した輸送の失敗は、失敗の時刻に10秒を足した期限を lease に残します。
        // 共有が生きている間は枠を守り、切れた後は、成功したことがない窓でも
        // 入場の候補に戻します。成功後の lease（60秒）の方が長い場合はそちらを
        // 保ちます。
        let failed_at = state
          .lock()
          .unwrap_or_else(|error| error.into_inner())
          .last_failure
          .as_ref()
          .map(|(failed_at, _)| *failed_at);
        if let Some(failed_at) = failed_at {
          let until = failed_at + chrono::Duration::seconds(10);
          if let Ok(mut leases) = self.v1_leases.lock() {
            if let Some(lease) = leases.get_mut(&key) {
              if lease.until.is_none_or(|current| current < until) {
                lease.until = Some(until);
              }
            }
          }
        }
        Err(shared.to_status())
      },
    }
  }
}
