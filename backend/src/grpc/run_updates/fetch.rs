//! 遠隔 v1 の共有取得（issue #80 A1）。
//!
//! (プロジェクト, run, 用途) ごとに1組だけが上流を読み、待ち手は結果を
//! 共有します。待ち手は自分の参照だけを持ち、最後の待ち手が離れたら組を
//! 片付けます。組は開始から45秒の予算を持ち、遅い参加者は期限を延ばしません。

use std::{
  collections::HashMap,
  sync::{atomic::AtomicU64, Arc, Mutex},
  time::Duration,
};

use tonic::Status;

use super::remote::{fetch_remote_v1, RemoteV1State, V1Outcome};
use crate::{domain::RunSlug, grpc::resolve::ReadSource, run_progress::RunReadFailure};

/// 共有取得の組の世代番号。
pub(super) static NEXT_V1_JOB_GENERATION: AtomicU64 = AtomicU64::new(1);

/// 待ち手へ配るための、Status の写し。
#[derive(Clone)]
pub(super) struct SharedStatus {
  code:     tonic::Code,
  message:  String,
  metadata: tonic::metadata::MetadataMap,
}

impl SharedStatus {
  pub(super) fn capture(status: &Status) -> Self {
    SharedStatus { code: status.code(), message: status.message().to_owned(), metadata: status.metadata().clone() }
  }

  pub(super) fn to_status(&self) -> Status {
    Status::with_metadata(self.code, self.message.clone(), self.metadata.clone())
  }
}

/// 共有取得（1組）の結果。
pub(super) type V1JobResult = Result<V1Outcome, SharedStatus>;

/// 実行中の共有取得。
pub(in crate::grpc) struct V1JobEntry {
  pub(super) generation: u64,
  pub(super) waiters:    usize,
  pub(super) handle:     Option<tokio::task::JoinHandle<()>>,
  pub(super) outcome:    tokio::sync::watch::Receiver<Option<Arc<V1JobResult>>>,
}

/// 実行中の共有取得の表。(プロジェクト, run) ごとにサービスが持ちます。
pub(in crate::grpc) type V1Jobs = Arc<Mutex<HashMap<(String, String), V1JobEntry>>>;

/// 共有取得への参加を表すガード。落ちると自分の参照だけを外し、最後の待ち手が
/// 離れたら実行中の取得を片付けます（後続ページも遅着結果の反映も行いません）。
pub(super) struct V1Waiter {
  pub(super) jobs:       V1Jobs,
  pub(super) key:        (String, String),
  pub(super) generation: u64,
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
pub(super) struct V1Job {
  pub(super) jobs:          V1Jobs,
  pub(super) key:           (String, String),
  pub(super) generation:    u64,
  pub(super) state_slot:    Arc<Mutex<RemoteV1State>>,
  pub(super) snapshot:      RemoteV1State,
  pub(super) source:        ReadSource,
  pub(super) cwd:           std::path::PathBuf,
  pub(super) run_slug:      RunSlug,
  pub(super) local_failure: RunReadFailure,
  pub(super) clock:         crate::grpc::Clock,
  pub(super) sender:        tokio::sync::watch::Sender<Option<Arc<V1JobResult>>>,
}

/// 共有取得の組を実行する。実送信の前に生きた待ち手と世代を確かめ、完了時は
/// 権利の確認→結果の採用→登録の終了を同じ鍵のもとで一括に行ってから、結果を
/// 待ち手へ配ります。全員が離脱した組の遅着結果は反映しません。
pub(super) async fn run_v1_job(job: V1Job) {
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
        // 組の予算を使い切った場合は、設計657856cの177行に従い、期限切れとして
        // 分類した失敗を共有します。確認済みの窓そのものは変えず、失敗は確定
        // した輸送の失敗と同じく10秒の共有へ記録します。
        let mut state = state_slot.lock().unwrap_or_else(|error| error.into_inner());
        state.last_touched = (clock)();
        let status = crate::grpc::failure::classified_status(
          tonic::Code::DeadlineExceeded,
          "takt-mcp からの取得に時間がかかっています。",
          crate::grpc::failure::UPSTREAM_SLOW,
        );
        let shared = SharedStatus::capture(&status);
        state.last_failure = Some(((clock)(), shared.clone()));
        Err(shared)
      },
    };
    jobs.remove(&key);
    result
  };
  let _ = sender.send(Some(Arc::new(result)));
}
