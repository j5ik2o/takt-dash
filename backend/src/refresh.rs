//! issue #40 の PR 1b：画面が求める更新間隔の登録簿。
//!
//! 画面ごとの要求（画面の識別子・試行番号・レート）を 1 つだけ持ち、poller が読む間隔
//! （[`RefreshDemand::effective`]）と、各接続が送る間隔（[`RefreshDemand::applied_for`]）を決める。
//! 時刻はすべて `tokio::time::Instant` で引数から受け取り、実時計を読まない（設計 D17）。
//! 境界は Quint（`specs/quint/refresh-demand/refreshDemand.qnt`）に合わせる。
//! - 断るのは、同じ画面にもっと大きい試行が登録済みのときだけ（`isStale` の `>`）。
//! - 期限ちょうどの登録は切れている（`now >= deadline`）。
//! - 切れた登録は `effective` が数えず、`touch` も延ばさない。登録そのものは guard が
//!   落ちるまで残り、その間に来た古い試行は断る。

use std::{
  collections::BTreeMap,
  sync::{Arc, Mutex},
  time::Duration,
};

use tokio::{sync::watch, time::Instant};

use crate::{grpc::WATCH_RESEND_INTERVAL, takt_dash::v1::RefreshRate};

/// 要求の寿命を求めるとき、予定した送信間隔へ掛ける倍率（設計 D7）。
pub const TTL_FACTOR: u32 = 3;
/// 要求の寿命の下限。要求なしの再送の間隔と同じ（設計 D7）。
pub const TTL_MIN: Duration = WATCH_RESEND_INTERVAL;
/// 画面が選べる更新間隔の最小値（ミリ秒）。proto の `RefreshRate` が正。
pub const MIN_REFRESH_MS: u32 = RefreshRate::OneSecond as u32;
/// 画面が選べる更新間隔の最大値（ミリ秒）。proto の `RefreshRate` が正。
pub const MAX_REFRESH_MS: u32 = RefreshRate::TenSeconds as u32;

/// 要求の寿命。予定した送信間隔の 3 倍と下限の大きいほう（設計 D7）。
pub fn ttl(applied: Duration) -> Duration {
  applied.checked_mul(TTL_FACTOR).unwrap_or(Duration::MAX).max(TTL_MIN)
}

/// 画面の識別子。32 文字の小文字 16 進だけを受ける。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ScreenId(String);

impl ScreenId {
  pub fn as_str(&self) -> &str {
    &self.0
  }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidScreenId(String);

impl std::fmt::Display for InvalidScreenId {
  fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    write!(formatter, "画面の識別子 {} は 32 文字の小文字 16 進ではありません。", self.0)
  }
}

impl std::error::Error for InvalidScreenId {}

impl TryFrom<&str> for ScreenId {
  type Error = InvalidScreenId;

  fn try_from(text: &str) -> Result<Self, Self::Error> {
    let valid = text.len() == 32 && text.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte));
    if valid {
      Ok(ScreenId(text.to_owned()))
    } else {
      Err(InvalidScreenId(text.to_owned()))
    }
  }
}

/// 試行番号。1 以上だけを受ける。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Attempt(u64);

impl Attempt {
  pub fn get(&self) -> u64 {
    self.0
  }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidAttempt(u64);

impl std::fmt::Display for InvalidAttempt {
  fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    write!(formatter, "試行番号 {} は 1 以上ではありません。", self.0)
  }
}

impl std::error::Error for InvalidAttempt {}

impl TryFrom<u64> for Attempt {
  type Error = InvalidAttempt;

  fn try_from(value: u64) -> Result<Self, Self::Error> {
    if value >= 1 {
      Ok(Attempt(value))
    } else {
      Err(InvalidAttempt(value))
    }
  }
}

/// もっと大きい試行が登録済みのため、古い試行の登録を断った。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stale;

impl std::fmt::Display for Stale {
  fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    write!(formatter, "同じ画面にもっと大きい試行が登録済みです。")
  }
}

impl std::error::Error for Stale {}

/// 期限が切れた要求への `touch` を断った。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Expired;

impl std::fmt::Display for Expired {
  fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    write!(formatter, "要求の期限が切れています。")
  }
}

impl std::error::Error for Expired {}

struct Entry {
  id:         u64,
  attempt:    u64,
  rate:       Duration,
  deadline:   Arc<Mutex<Instant>>,
  superseded: watch::Sender<bool>,
}

struct Inner {
  entries:  BTreeMap<ScreenId, Entry>,
  min_read: Duration,
  next_id:  u64,
}

/// 画面ごとの要求の登録簿。複製は同じ登録簿を共有する。
#[derive(Clone)]
pub struct RefreshDemand {
  inner:  Arc<Mutex<Inner>>,
  notify: watch::Sender<()>,
}

impl Default for RefreshDemand {
  fn default() -> Self {
    Self::new()
  }
}

impl RefreshDemand {
  pub fn new() -> Self {
    let (notify, _) = watch::channel(());
    RefreshDemand {
      inner: Arc::new(Mutex::new(Inner {
        entries:  BTreeMap::new(),
        min_read: Duration::from_millis(u64::from(MIN_REFRESH_MS)),
        next_id:  0,
      })),
      notify,
    }
  }

  /// 要求を登録する。同じ画面にもっと大きい試行があれば `Stale` で断り、登録簿は変えず、
  /// 購読へも通知しない。それ以外は登録を置き換え、古い登録へ置き換えを通知する。
  pub fn acquire(
    &self,
    screen: ScreenId,
    attempt: Attempt,
    rate: Duration,
    now: Instant,
  ) -> Result<DemandGuard, Stale> {
    let mut inner = self.inner.lock().expect("登録簿の鍵を取れます");
    if let Some(entry) = inner.entries.get(&screen) {
      if entry.attempt > attempt.get() {
        return Err(Stale);
      }
    }
    if let Some(entry) = inner.entries.get(&screen) {
      let _ = entry.superseded.send(true);
    }
    inner.next_id += 1;
    let id = inner.next_id;
    let deadline = Arc::new(Mutex::new(now + ttl(rate.max(inner.min_read))));
    let (superseded, receiver) = watch::channel(false);
    let guard = DemandGuard {
      demand: self.clone(),
      screen: screen.clone(),
      id,
      rate,
      deadline: deadline.clone(),
      superseded: receiver,
    };
    inner.entries.insert(screen, Entry { id, attempt: attempt.get(), rate, deadline, superseded });
    drop(inner);
    let _ = self.notify.send(());
    Ok(guard)
  }

  /// 送信の完了で要求の寿命を延ばす。持ち主で期限の前なら延ばし、それ以外は何もしない。
  /// 期限ちょうど・期限後は `Expired` で、寿命は変えない。
  pub fn touch(&self, guard: &DemandGuard, applied: Duration, now: Instant) -> Result<(), Expired> {
    let inner = self.inner.lock().expect("登録簿の鍵を取れます");
    let Some(entry) = inner.entries.get(&guard.screen) else {
      return Err(Expired);
    };
    if entry.id != guard.id {
      return Err(Expired);
    }
    let mut deadline = entry.deadline.lock().expect("期限の鍵を取れます");
    if now >= *deadline {
      return Err(Expired);
    }
    *deadline = now + ttl(applied);
    Ok(())
  }

  /// その guard の接続が予定する送信間隔。要求と現在の下限の大きいほう（設計 D6）。
  pub fn applied_for(&self, guard: &DemandGuard) -> Duration {
    let inner = self.inner.lock().expect("登録簿の鍵を取れます");
    guard.rate.max(inner.min_read)
  }

  /// 読み取り間隔の下限を差し替える（poller が周期ごとに設定から呼ぶ）。
  pub fn set_min_read(&self, min_read: Duration) {
    {
      let mut inner = self.inner.lock().expect("登録簿の鍵を取れます");
      inner.min_read = min_read;
    }
    let _ = self.notify.send(());
  }

  /// poller が次に読むまでの間隔（設計 D16）。
  ///
  /// 期限が `now` より後の登録だけを数え、その最小の要求へ下限を掛け、設定の間隔で抑える。
  pub fn effective(&self, config: Duration, now: Instant) -> Duration {
    let inner = self.inner.lock().expect("登録簿の鍵を取れます");
    let live = inner
      .entries
      .values()
      .filter(|entry| *entry.deadline.lock().expect("期限の鍵を取れます") > now)
      .map(|entry| entry.rate)
      .min();
    match live {
      | None => config,
      | Some(rate) => config.min(inner.min_read.max(rate)),
    }
  }

  /// 登録・解放・下限の変更の通知を受ける。
  pub fn subscribe(&self) -> watch::Receiver<()> {
    self.notify.subscribe()
  }

  fn release(&self, screen: &ScreenId, id: u64) {
    let removed = {
      let mut inner = self.inner.lock().expect("登録簿の鍵を取れます");
      match inner.entries.get(screen) {
        | Some(entry) if entry.id == id => {
          inner.entries.remove(screen);
          true
        },
        | _ => false,
      }
    };
    if removed {
      let _ = self.notify.send(());
    }
  }
}

/// 登録の持ち主。落ちると、登録がまだ自分のものなら外して通知する。
pub struct DemandGuard {
  demand:     RefreshDemand,
  screen:     ScreenId,
  id:         u64,
  rate:       Duration,
  deadline:   Arc<Mutex<Instant>>,
  superseded: watch::Receiver<bool>,
}

impl DemandGuard {
  /// この要求の現在の期限。
  pub fn deadline(&self) -> Instant {
    *self.deadline.lock().expect("期限の鍵を取れます")
  }

  /// 同じ画面の同じか新しい試行に置き換えられたか。
  pub fn is_superseded(&self) -> bool {
    *self.superseded.borrow()
  }

  /// 置き換えられるまで待つ。すでに置き換えられていればすぐ返る。
  pub async fn superseded(&self) {
    if self.is_superseded() {
      return;
    }
    let mut receiver = self.superseded.clone();
    // 送り手が落ちた場合も、印が立っていれば上の確認で返っている。ここで Err になるのは
    // 印が立たないまま登録が消えた場合で、その接続はほかの分岐（切断・停止）で終わる。
    let _ = receiver.changed().await;
  }
}

impl Drop for DemandGuard {
  fn drop(&mut self) {
    self.demand.release(&self.screen, self.id);
  }
}

#[cfg(all(test, feature = "quint-mbt"))]
#[path = "refresh_mbt_tests.rs"]
mod mbt_tests;
