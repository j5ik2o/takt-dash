//! backend の停止：定期読み取りの周期の打ち切りと、停止の上限。
//!
//! 上限の並びは、`specs/quint/backend-shutdown-deadline/` の仕様と同じです。

use std::time::Duration;

use tokio::{sync::watch, time::Instant};

use super::{CycleReport, Poller};
use crate::{config::DEFAULT_INTERVAL_SECONDS, mcp::SHUTDOWN_DEADLINE};

/// 停止の合図のあと、途中の定期読み取りの周期が終わるのを待つ上限。ふだんの周期はこの時間で
/// 終わり、その周期の出来事を記録してから止まります。周期は道具を何回か呼び、上限は 1 回ごと
/// なので、周期の全体は長く続きえます。それを超えたら周期を打ち切ります。
pub const CYCLE_GRACE: Duration = Duration::from_secs(2);

/// 停止の合図から、backend が終わるまでの上限。`main` が、gRPC サーバーの穏やかな停止と
/// 定期読み取りの停止をこの時間で打ち切ります。
pub const STOP_DEADLINE: Duration = Duration::from_secs(18);

/// 停止の全体の上限のあと、tokio のランタイムを捨てるときに、始まった `spawn_blocking` の終わりを
/// 待つ上限。`main` が `Runtime::shutdown_timeout` に渡します。
pub const RUNTIME_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(1);

/// launchd が SIGTERM のあと SIGKILL するまでの時間（plist の `ExitTimeOut` の既定）。本番の
/// backend は `~/Library/LaunchAgents/com.ideoplus.taktdash-backend.plist` で動き、plist に
/// `ExitTimeOut` がありません。plist に足すなら、この値も合わせて直します。
pub const LAUNCHD_EXIT_TIMEOUT: Duration = Duration::from_secs(20);

const _: () = assert!(
  CYCLE_GRACE.as_secs() + SHUTDOWN_DEADLINE.as_secs() < STOP_DEADLINE.as_secs()
    && STOP_DEADLINE.as_secs() + RUNTIME_SHUTDOWN_TIMEOUT.as_secs() < LAUNCHD_EXIT_TIMEOUT.as_secs(),
  "周期を待つ上限と閉じる段の上限は停止の全体の上限に収め、それを launchd の SIGKILL より前に終えます"
);

/// サイクルがプロジェクトごとに起動した読み取りタスク。
///
/// 停止のときにサイクルの future を捨てたら、タスクも中断します。[`tokio::task::JoinHandle`] を
/// 捨てるだけではタスクは走り続け、読み取りハンドルやクライアントの鍵を持ったままになります。
/// すると停止の段が鍵を取れず、応答するサーバーのセッションも閉じられません。
pub(super) struct ReadTask<T>(tokio::task::JoinHandle<T>);

impl<T: Send + 'static> ReadTask<T> {
  pub(super) fn spawn(task: impl std::future::Future<Output = T> + Send + 'static) -> Self {
    ReadTask(tokio::spawn(task))
  }
}

impl<T> std::future::Future for ReadTask<T> {
  type Output = Result<T, tokio::task::JoinError>;

  fn poll(mut self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> std::task::Poll<Self::Output> {
    std::pin::Pin::new(&mut self.0).poll(cx)
  }
}

impl<T> Drop for ReadTask<T> {
  fn drop(&mut self) {
    // 終わったタスクへの中断は何もしません。
    self.0.abort();
  }
}

impl Poller {
  /// 次の周期までの待機に使う基準間隔。全プロジェクトがアイドルかつ異常が無いときは
  /// `idleIntervalSeconds`、それ以外は `intervalSeconds` を返します。
  pub fn wait_interval(&self) -> Duration {
    if self.idle_wait {
      self.idle_interval
    } else {
      self.config_interval
    }
  }
}

/// 詰まりの後の待ち（#40 の設計 4）：`min(読み取り間隔, 基数 × 2^(n−1))`。
pub(super) fn stall_wait(stalls: u32, base: Duration, config_interval: Duration) -> Duration {
  if stalls == 0 {
    return Duration::ZERO;
  }
  let mut wait = base;
  for _ in 1..stalls {
    wait = wait.saturating_mul(2);
    if wait >= config_interval {
      return config_interval;
    }
  }
  wait.min(config_interval)
}

/// 次の周期の開始時刻（#40 の設計 4）。待ちの基数は 5 秒固定です。
///
/// 時間切れが無ければ「前の周期の開始 + 実効間隔」。n 回続いたら、要求がある
/// 間は「前の周期の終わり + `stall_wait(n)`」との遅いほう。要求が無いときは
/// `stall_wait` を「前の周期の開始 + 読み取り間隔」で頭打ちにするため、
/// 今の本番（開始 + 実効間隔）より遅くはなりません。
pub fn next_cycle_at(
  started: Instant,
  ended: Instant,
  effective: Duration,
  stalls: u32,
  config_interval: Duration,
) -> Instant {
  next_cycle_at_with_base(started, ended, effective, stalls, config_interval, Duration::from_secs(5))
}

pub(super) fn next_cycle_at_with_base(
  started: Instant,
  ended: Instant,
  effective: Duration,
  stalls: u32,
  config_interval: Duration,
  base: Duration,
) -> Instant {
  let nominal = started + effective;
  if stalls == 0 || effective >= config_interval {
    return nominal;
  }
  nominal.max(ended + stall_wait(stalls, base, config_interval))
}

/// 読み取りサイクルを周期実行する。停止の合図が立つまで回ります。
///
/// 各サイクルの設定解決は 1 回で、read_cycle_once が返す間隔をそのまま次の待機に使います。
/// 設定読み込みに失敗したサイクルは既定の間隔で待ちます。待機中も停止要求を監視し、
/// 要求を受けたら間隔の満了を待たずにループを抜けて子プロセスを終了します。
///
/// サイクルの途中で停止要求を受けたら、サイクルが終わるのを [`CYCLE_GRACE`] まで待ち、
/// それでも終わらなければサイクルを打ち切ります。打ち切りは `await` の境目で起き、出来事の記録
/// （1 回ずつ同期で書く）の途中では起きません。
pub async fn run_until_stopped(poller: &mut Poller, mut stop: watch::Receiver<bool>) {
  'run: while !*stop.borrow() {
    let started = tokio::time::Instant::now();
    let Some(cycle) = cycle_until_grace(poller, &mut stop).await else {
      tracing::warn!(
        grace_secs = CYCLE_GRACE.as_secs_f64(),
        "停止要求を受けたあと定期読み取りのサイクルが終わらないため、サイクルを打ち切ります。"
      );
      break;
    };
    let base = match cycle {
      | Ok(report) => {
        tracing::debug!(
          projects_read = report.projects_read,
          projects_failed = report.projects_failed,
          events_recorded = report.events_recorded,
          "定期読み取りの1サイクルを終えました。"
        );
        poller.wait_interval()
      },
      | Err(error) => {
        tracing::warn!(error = %error, "定期読み取りの1サイクルを完了できませんでした。");
        Duration::from_secs(DEFAULT_INTERVAL_SECONDS)
      },
    };
    // 待ちは単調時計（tokio::time::Instant）で数える（設計 D17）。要求の登録・解放・下限の
    // 変更の通知を受けたら、今の effective で期限を計算し直す（短くなれば切り上げ、
    // 長くなれば前の周期の開始から待ち直す。Quint の pollerNotLate）。
    // 詰まりの後の待ちは、要求の変化で期限を計算し直しても残します（設計 4 の 3）。
    let cycle_started = poller.last_cycle_started.unwrap_or(started);
    let cycle_ended = poller.last_cycle_ended.unwrap_or_else(tokio::time::Instant::now);
    'wait: loop {
      let mut demand_changes = poller.refresh_demand.subscribe();
      let effective = poller.refresh_demand.effective(base, tokio::time::Instant::now());
      let deadline = next_cycle_at_with_base(
        cycle_started,
        cycle_ended,
        effective,
        poller.stall_count,
        base,
        poller.stall_backoff_base,
      );
      tokio::select! {
        _ = tokio::time::sleep_until(deadline) => break 'wait,
        changed = demand_changes.changed() => {
          if changed.is_err() {
            break 'wait;
          }
        }
        _ = wait_for_stop(&mut stop) => break 'run,
      }
    }
  }
  poller.shutdown().await;
}

/// 1 サイクルを実行する。停止要求を受けたら、サイクルの終わりを [`CYCLE_GRACE`] まで待ち、
/// 待ち切れなければ `None` を返します（サイクルの future は捨てます）。
async fn cycle_until_grace(
  poller: &mut Poller,
  stop: &mut watch::Receiver<bool>,
) -> Option<Result<CycleReport, crate::config::ConfigError>> {
  let mut cycle = std::pin::pin!(poller.read_cycle_once());
  let finished = tokio::select! {
    result = &mut cycle => Some(result),
    _ = wait_for_stop(stop) => None,
  };
  match finished {
    | Some(result) => Some(result),
    | None => tokio::time::timeout(CYCLE_GRACE, cycle).await.ok(),
  }
}

/// `run` を実行し、停止の合図から `deadline` が過ぎたら打ち切って `None` を返す。
///
/// `main` が、gRPC サーバーと定期読み取りの停止の全体を [`STOP_DEADLINE`] で打ち切るために
/// 使います。合図を送る側が合図を送らずに消えたときは、打ち切りません。
pub async fn run_until_stop_deadline<F: std::future::Future>(
  run: F,
  mut stop: watch::Receiver<bool>,
  deadline: Duration,
) -> Option<F::Output> {
  let deadline_after_stop = async move {
    while !*stop.borrow() {
      if stop.changed().await.is_err() {
        std::future::pending::<()>().await;
      }
    }
    tokio::time::sleep(deadline).await;
  };
  // 同時に終わったときは、終わった `run` の結果を返します。
  tokio::select! {
    biased;
    output = run => Some(output),
    _ = deadline_after_stop => None,
  }
}

async fn wait_for_stop(stop: &mut watch::Receiver<bool>) {
  while !*stop.borrow() {
    if stop.changed().await.is_err() {
      return;
    }
  }
}

#[cfg(test)]
mod stop_deadline_tests {
  //! 停止の全体の上限（`run_until_stop_deadline`）を、止めた時計で確かめる。

  use std::time::Duration;

  use proptest::prelude::*;

  use super::run_until_stop_deadline;

  proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]

    /// `run_until_stop_deadline` は、`run` が終わる時刻と、合図から `deadline` が過ぎる時刻の
    /// 早いほうで返る。合図が無ければ `run` の終わりまで待つ。
    #[test]
    fn returns_at_the_earlier_of_the_run_end_and_the_stop_deadline(
      run_secs in 0u64..=60,
      signal_secs in proptest::option::of(0u64..=60),
      deadline_secs in 1u64..=30,
    ) {
      let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .start_paused(true)
        .build()
        .expect("テストの tokio ランタイムを作れます");
      runtime.block_on(async {
        let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
        if let Some(signal_secs) = signal_secs {
          tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(signal_secs)).await;
            let _ = stop_tx.send(true);
            std::future::pending::<()>().await;
          });
        } else {
          // 合図を送らずに送り手が消えても、打ち切りません。
          drop(stop_tx);
        }
        let started = tokio::time::Instant::now();
        let run = async {
          tokio::time::sleep(Duration::from_secs(run_secs)).await;
          "finished"
        };
        let output = run_until_stop_deadline(run, stop_rx, Duration::from_secs(deadline_secs)).await;
        let elapsed = started.elapsed();

        let cut_at = signal_secs.map(|signal| signal + deadline_secs);
        match cut_at {
          | Some(cut_at) if cut_at < run_secs => {
            prop_assert_eq!(output, None);
            prop_assert_eq!(elapsed, Duration::from_secs(cut_at));
          },
          | _ => {
            prop_assert_eq!(output, Some("finished"));
            prop_assert_eq!(elapsed, Duration::from_secs(run_secs));
          },
        }
        Ok(())
      })?;
    }
  }
}

#[cfg(all(test, feature = "quint-mbt"))]
#[path = "poller_tiers_mbt_tests.rs"]
mod tiers_mbt_tests;
