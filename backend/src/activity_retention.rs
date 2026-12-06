//! 保持期限を過ぎた出来事を、backend の起動時と1時間ごとに消す仕事。
//!
//! 定期読み取り（poller）の遷移には入れません。poller の記録と再試行は Quint のモデルで守っており、
//! 掃除はそれと独立に動かします。消す処理の失敗は出来事の記録と定期読み取りを止めず、次の刻みで
//! やり直します。

use std::{sync::Arc, time::Duration};

use chrono::Utc;
use tokio::{sync::watch, time::MissedTickBehavior};

use crate::activity::ActivityStore;

/// 掃除の間隔。JST の日が変わったあと、遅くともこの時間で期限を過ぎた日の行が消える。
pub const PURGE_INTERVAL: Duration = Duration::from_secs(60 * 60);

/// 停止の合図を受けるまで、すぐに1回、その後は [`PURGE_INTERVAL`] ごとに期限を過ぎた出来事を消す。
/// 合図の送り手が無くなったときも終わります。
pub async fn purge_expired_until_stopped(activity: Arc<ActivityStore>, mut stop: watch::Receiver<bool>) {
  let mut ticks = tokio::time::interval(PURGE_INTERVAL);
  ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
  let stopped = stop.wait_for(|stopped| *stopped);
  tokio::pin!(stopped);
  loop {
    tokio::select! {
      biased;
      _ = &mut stopped => return,
      _ = ticks.tick() => match activity.purge_expired(Utc::now()) {
        | Ok(0) => {},
        | Ok(purged) => tracing::info!(purged, "保持期限を過ぎた出来事を消しました。"),
        | Err(error) => {
          tracing::warn!(error = %error, "保持期限を過ぎた出来事を消せませんでした。次の刻みでやり直します。")
        },
      },
    }
  }
}
