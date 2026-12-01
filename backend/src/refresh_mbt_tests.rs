//! `specs/quint/refresh-demand/refreshDemand.qnt`（`fixed`）の `--mbt` トレースを
//! 実コードの [`RefreshDemand`] / [`DemandGuard`] へリプレイする Quint MBT テスト。

use std::{collections::BTreeMap, time::Duration};

use quint_connect::{quint_run, switch, Driver, Result, State, Step};
use serde::Deserialize;
use tokio::{sync::watch, time::Instant};

use super::{ttl, Attempt, DemandGuard, Expired, RefreshDemand, ScreenId, Stale};

const NONE: i64 = -1;
const DEFAULT_CONFIG_INTERVAL: i64 = 30;
const MAX_CONNS: i64 = 6;
const SCREENS: [i64; 2] = [0, 1];
const SCREEN_IDS: [&str; 2] = ["00000000000000000000000000000000", "00000000000000000000000000000001"];

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize)]
#[serde(tag = "tag")]
enum Phase {
  Unused,
  Requested,
  Assembling,
  Live,
  Closed,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize)]
#[serde(tag = "tag")]
enum CloseReason {
  NotClosed,
  ClientGone,
  Superseded,
  Rejected,
  Expired,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConnState {
  screen:              i64,
  attempt:             i64,
  rate:                i64,
  phase:               Phase,
  client_closed:       bool,
  stalled:             bool,
  assembling:          bool,
  held:                bool,
  sends:               i64,
  last_sent_at:        i64,
  applied:             i64,
  floor_epoch_at_send: i64,
  late_sends:          i64,
  reason:              CloseReason,
  releases:            i64,
  superseded_by:       i64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize)]
struct EntryState {
  conn:     i64,
  attempt:  i64,
  rate:     i64,
  deadline: i64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize)]
struct ClientState {
  visible: bool,
  rate:    i64,
  attempt: i64,
  live:    i64,
}

#[derive(Debug, Eq, PartialEq, Deserialize)]
struct RefreshDemandState {
  #[serde(rename = "fixed::refreshDemand::now")]
  now:                   i64,
  #[serde(rename = "fixed::refreshDemand::minRead")]
  min_read:              i64,
  #[serde(rename = "fixed::refreshDemand::configInterval")]
  config_interval:       i64,
  #[serde(rename = "fixed::refreshDemand::floorEpoch")]
  floor_epoch:           i64,
  #[serde(rename = "fixed::refreshDemand::clients")]
  clients:               BTreeMap<i64, ClientState>,
  #[serde(rename = "fixed::refreshDemand::conns")]
  conns:                 BTreeMap<i64, ConnState>,
  #[serde(rename = "fixed::refreshDemand::nextConn")]
  next_conn:             i64,
  #[serde(rename = "fixed::refreshDemand::registry")]
  registry:              BTreeMap<i64, EntryState>,
  #[serde(rename = "fixed::refreshDemand::lastReadAt")]
  last_read_at:          i64,
  #[serde(rename = "fixed::refreshDemand::capturedInterval")]
  captured_interval:     i64,
  #[serde(rename = "fixed::refreshDemand::lastDemandChangeAt")]
  last_demand_change_at: i64,
}

struct ConnSlot {
  state: ConnState,
  guard: Option<DemandGuard>,
}

impl ConnSlot {
  fn unused() -> Self {
    Self {
      state: ConnState {
        screen:              NONE,
        attempt:             0,
        rate:                0,
        phase:               Phase::Unused,
        client_closed:       false,
        stalled:             false,
        assembling:          false,
        held:                false,
        sends:               0,
        last_sent_at:        0,
        applied:             0,
        floor_epoch_at_send: 0,
        late_sends:          0,
        reason:              CloseReason::NotClosed,
        releases:            0,
        superseded_by:       NONE,
      },
      guard: None,
    }
  }
}

struct RefreshDemandDriver {
  base:                  Instant,
  demand:                RefreshDemand,
  notify_rx:             watch::Receiver<()>,
  entry_id_to_conn:      BTreeMap<u64, i64>,
  now:                   i64,
  config_interval:       i64,
  floor_epoch:           i64,
  clients:               BTreeMap<i64, ClientState>,
  conns:                 BTreeMap<i64, ConnSlot>,
  next_conn:             i64,
  last_read_at:          i64,
  captured_interval:     i64,
  last_demand_change_at: i64,
}

impl Default for RefreshDemandDriver {
  fn default() -> Self {
    let demand = RefreshDemand::new();
    let notify_rx = demand.subscribe();
    let mut driver = Self {
      base: Instant::now(),
      demand,
      notify_rx,
      entry_id_to_conn: BTreeMap::new(),
      now: 0,
      config_interval: DEFAULT_CONFIG_INTERVAL,
      floor_epoch: 0,
      clients: BTreeMap::new(),
      conns: BTreeMap::new(),
      next_conn: 0,
      last_read_at: 0,
      captured_interval: DEFAULT_CONFIG_INTERVAL,
      last_demand_change_at: 0,
    };
    driver.reset();
    driver
  }
}

impl State<RefreshDemandDriver> for RefreshDemandState {
  fn from_driver(driver: &RefreshDemandDriver) -> Result<Self> {
    let inner = driver.demand.inner.lock().expect("登録簿のロックが壊れています");
    let min_read = secs_i64(inner.min_read);
    let registry = SCREENS
      .iter()
      .map(|&screen| {
        let entry = match inner.entries.get(&screen_id(screen)) {
          | None => EntryState { conn: NONE, attempt: 0, rate: 0, deadline: 0 },
          | Some(entry) => {
            let conn = *driver.entry_id_to_conn.get(&entry.id).expect("登録済み guard の接続 ID が記録されています");
            let deadline = driver.secs_since_base(*entry.deadline.lock().expect("期限のロックが壊れています"));
            EntryState {
              conn,
              attempt: i64::try_from(entry.attempt).expect("試行番号が i64 に収まります"),
              rate: secs_i64(entry.rate),
              deadline,
            }
          },
        };
        (screen, entry)
      })
      .collect();
    drop(inner);

    let conns = driver.conns.iter().map(|(&id, slot)| (id, slot.state.clone())).collect();

    Ok(Self {
      now: driver.now,
      min_read,
      config_interval: driver.config_interval,
      floor_epoch: driver.floor_epoch,
      clients: driver.clients.clone(),
      conns,
      next_conn: driver.next_conn,
      registry,
      last_read_at: driver.last_read_at,
      captured_interval: driver.captured_interval,
      last_demand_change_at: driver.last_demand_change_at,
    })
  }
}

impl Driver for RefreshDemandDriver {
  type State = RefreshDemandState;

  fn step(&mut self, step: &Step) -> Result {
    switch!(step {
      init => self.reset(),
      step => self.reset(),
      connect(s) => self.connect(s),
      arrive(id) => self.arrive(id),
      initialSend(id) => self.initial_send(id),
      beginSend(id) => self.begin_send(id),
      deliver(id) => self.deliver(id),
      stall(id) => self.stall(id),
      changeRate(s, r) => self.change_rate(s, r),
      hide(s) => self.hide(s),
      show(s) => self.show(s),
      releaseArrives(id) => self.release_arrives(id),
      expire(s) => self.expire(s),
      configChange(m, i) => self.config_change(m, i),
      pollerRead => self.poller_read(),
      tick(d) => self.tick(d),
    })
  }
}

impl RefreshDemandDriver {
  fn reset(&mut self) {
    self.conns.clear();
    self.entry_id_to_conn.clear();
    self.demand = RefreshDemand::new();
    self.notify_rx = self.demand.subscribe();
    self.now = 0;
    self.config_interval = DEFAULT_CONFIG_INTERVAL;
    self.floor_epoch = 0;
    self.clients =
      SCREENS.iter().map(|&s| (s, ClientState { visible: true, rate: 1, attempt: 0, live: NONE })).collect();
    self.conns = (0..MAX_CONNS).map(|id| (id, ConnSlot::unused())).collect();
    self.next_conn = 0;
    self.last_read_at = 0;
    self.captured_interval = DEFAULT_CONFIG_INTERVAL;
    self.last_demand_change_at = 0;
  }

  fn instant(&self) -> Instant {
    self.base + secs_duration(self.now)
  }

  fn secs_since_base(&self, instant: Instant) -> i64 {
    secs_i64(instant.saturating_duration_since(self.base))
  }

  fn assert_notified(&mut self, context: &str) {
    assert!(self.notify_rx.has_changed().expect("通知チャネルが生きています"), "{context} で購読通知が届くべきです");
    self.notify_rx.borrow_and_update();
  }

  fn assert_not_notified(&self, context: &str) {
    assert!(
      !self.notify_rx.has_changed().expect("通知チャネルが生きています"),
      "{context} で不要な購読通知が届きました"
    );
  }

  fn connect(&mut self, screen: i64) {
    let client = self.clients.get_mut(&screen).expect("画面が存在します");
    let id = self.next_conn;
    self.next_conn += 1;
    client.attempt += 1;
    client.live = id;
    let attempt = client.attempt;
    let rate = client.rate;

    let slot = self.conns.get_mut(&id).expect("接続スロットが存在します");
    *slot = ConnSlot::unused();
    slot.state.screen = screen;
    slot.state.attempt = attempt;
    slot.state.rate = rate;
    slot.state.phase = Phase::Requested;
  }

  fn arrive(&mut self, id: i64) {
    let slot = self.conns.get_mut(&id).expect("接続が存在します");
    assert_eq!(slot.state.phase, Phase::Requested);
    slot.state.phase = Phase::Assembling;
  }

  fn initial_send(&mut self, id: i64) {
    let (screen, attempt, rate) = {
      let slot = self.conns.get(&id).expect("接続が存在します");
      assert_eq!(slot.state.phase, Phase::Assembling);
      (slot.state.screen, slot.state.attempt, slot.state.rate)
    };

    let attempt_val = Attempt::try_from(u64::try_from(attempt).expect("試行番号は正です")).expect("有効な試行番号です");
    let now = self.instant();
    match self.demand.acquire(screen_id(screen), attempt_val, secs_duration(rate), now) {
      | Err(Stale) => {
        self.assert_not_notified("古い試行の acquire 拒否");
        let slot = self.conns.get_mut(&id).expect("接続が存在します");
        slot.state.phase = Phase::Closed;
        slot.state.reason = CloseReason::Rejected;
      },
      | Ok(guard) => {
        self.assert_notified("新しい試行の acquire 成功");
        self.entry_id_to_conn.insert(guard.id, id);
        let applied = self.demand.applied_for(&guard);
        assert_eq!(guard.deadline(), now + ttl(applied));

        // 置き換えられた古い接続は `DemandGuard::is_superseded()` が立つので閉じる。
        // 古い guard の Drop は所有者チェックにより新しい登録を消さないことも検証する。
        let superseded_ids: Vec<i64> = self
          .conns
          .iter()
          .filter_map(|(&other_id, slot)| {
            (other_id != id && slot.guard.as_ref().is_some_and(DemandGuard::is_superseded)).then_some(other_id)
          })
          .collect();
        for old_id in superseded_ids {
          let old_slot = self.conns.get_mut(&old_id).expect("置き換え対象の接続が存在します");
          old_slot.guard.take();
          old_slot.state.phase = Phase::Closed;
          old_slot.state.reason = CloseReason::Superseded;
          old_slot.state.releases += 1;
          old_slot.state.superseded_by = attempt;
          self.assert_not_notified("置き換え済み guard の Drop");
        }

        let slot = self.conns.get_mut(&id).expect("接続が存在します");
        slot.state.phase = Phase::Live;
        slot.state.held = true;
        slot.state.sends = 1;
        slot.state.last_sent_at = self.now;
        slot.state.applied = secs_i64(applied);
        slot.state.floor_epoch_at_send = self.floor_epoch;
        slot.guard = Some(guard);
        self.last_demand_change_at = self.now;
      },
    }
  }

  fn begin_send(&mut self, id: i64) {
    let slot = self.conns.get_mut(&id).expect("接続が存在します");
    assert_eq!(slot.state.phase, Phase::Live);
    slot.state.assembling = true;
  }

  fn deliver(&mut self, id: i64) {
    let now = self.instant();
    let (applied, touch_result) = {
      let slot = self.conns.get(&id).expect("接続が存在します");
      assert_eq!(slot.state.phase, Phase::Live);
      assert!(slot.state.assembling);
      let guard = slot.guard.as_ref().expect("Live 接続は DemandGuard を持ちます");
      let applied = self.demand.applied_for(guard);
      (applied, self.demand.touch(guard, applied, now))
    };

    match touch_result {
      | Err(Expired) => {
        let slot = self.conns.get_mut(&id).expect("接続が存在します");
        slot.guard.take();
        slot.state.phase = Phase::Closed;
        slot.state.reason = CloseReason::Expired;
        slot.state.releases += 1;
        self.assert_notified("組み立て後の期限切れによる guard の Drop");
        self.last_demand_change_at = self.now;
      },
      | Ok(()) => {
        self.assert_not_notified("期限内 deliver の touch");
        let slot = self.conns.get_mut(&id).expect("接続が存在します");
        slot.state.assembling = false;
        slot.state.sends += 1;
        slot.state.last_sent_at = self.now;
        slot.state.applied = secs_i64(applied);
        slot.state.floor_epoch_at_send = self.floor_epoch;
      },
    }
  }

  fn stall(&mut self, id: i64) {
    let slot = self.conns.get_mut(&id).expect("接続が存在します");
    assert_eq!(slot.state.phase, Phase::Live);
    slot.state.stalled = true;
  }

  fn detach_client_live(&mut self, live: i64) {
    if live != NONE {
      let slot = self.conns.get_mut(&live).expect("接続が存在します");
      if slot.state.phase != Phase::Closed {
        slot.state.client_closed = true;
      }
    }
  }

  fn change_rate(&mut self, screen: i64, rate: i64) {
    let live = {
      let client = self.clients.get_mut(&screen).expect("画面が存在します");
      let live = client.live;
      client.rate = rate;
      client.live = NONE;
      live
    };
    self.detach_client_live(live);
  }

  fn hide(&mut self, screen: i64) {
    let live = {
      let client = self.clients.get_mut(&screen).expect("画面が存在します");
      let live = client.live;
      client.visible = false;
      client.live = NONE;
      live
    };
    self.detach_client_live(live);
  }

  fn show(&mut self, screen: i64) {
    let client = self.clients.get_mut(&screen).expect("画面が存在します");
    client.visible = true;
  }

  fn release_arrives(&mut self, id: i64) {
    let dropped_guard = {
      let slot = self.conns.get_mut(&id).expect("接続が存在します");
      let had_guard = slot.guard.take().is_some();
      slot.state.phase = Phase::Closed;
      slot.state.reason = CloseReason::ClientGone;
      if slot.state.held {
        slot.state.releases += 1;
      }
      had_guard
    };
    if dropped_guard {
      self.assert_notified("クライアント切断による guard の Drop");
    } else {
      self.assert_not_notified("未登録接続の releaseArrives");
    }
    self.last_demand_change_at = self.now;
  }

  fn expire(&mut self, screen: i64) {
    let now = self.instant();
    let expired_id = self
      .conns
      .iter()
      .find_map(|(&id, slot)| (slot.state.screen == screen && slot.guard.is_some()).then_some(id))
      .expect("寿命切れ対象の guard が登録されています");

    {
      let slot = self.conns.get(&expired_id).expect("接続が存在します");
      let guard = slot.guard.as_ref().expect("guard が存在します");
      assert!(now >= guard.deadline(), "寿命切れ時刻に到達しています");
      assert_eq!(self.demand.touch(guard, self.demand.applied_for(guard), now), Err(Expired));
    }

    let slot = self.conns.get_mut(&expired_id).expect("接続が存在します");
    slot.guard.take();
    slot.state.phase = Phase::Closed;
    slot.state.reason = CloseReason::Expired;
    slot.state.releases += 1;
    self.assert_notified("寿命切れによる guard の Drop");
    self.last_demand_change_at = self.now;
  }

  fn config_change(&mut self, min_read: i64, config_interval: i64) {
    let prev_min_read = secs_i64(self.demand.inner.lock().expect("登録簿のロックが壊れています").min_read);
    self.demand.set_min_read(secs_duration(min_read));
    self.assert_notified("set_min_read による下限変更");
    if min_read != prev_min_read {
      self.floor_epoch += 1;
    }
    self.config_interval = config_interval;
    self.last_demand_change_at = self.now;
  }

  fn poller_read(&mut self) {
    let eff = secs_i64(self.demand.effective(secs_duration(self.config_interval), self.instant()));
    assert!(self.now >= self.last_read_at + eff, "pollerRead の期限に到達しています");
    self.last_read_at = self.now;
    self.captured_interval = eff;
  }

  fn tick(&mut self, delta: i64) {
    let eff = secs_i64(self.demand.effective(secs_duration(self.config_interval), self.instant()));
    let mut limit = self.last_read_at + eff;
    for slot in self.conns.values() {
      if !slot.state.assembling {
        if let Some(guard) = slot.guard.as_ref() {
          limit = limit.min(self.secs_since_base(guard.deadline()));
        }
      }
    }
    self.now = (self.now + delta).min(limit);
  }
}

fn screen_id(screen: i64) -> ScreenId {
  let index = usize::try_from(screen).expect("画面インデックスが非負です");
  ScreenId::try_from(SCREEN_IDS[index]).expect("テスト用の画面 ID は有効です")
}

fn secs_duration(secs: i64) -> Duration {
  Duration::from_secs(u64::try_from(secs).expect("秒数が非負です"))
}

fn secs_i64(duration: Duration) -> i64 {
  i64::try_from(duration.as_secs()).expect("秒数が i64 に収まります")
}

#[quint_run(
  spec = "../specs/quint/refresh-demand/refreshDemand.qnt",
  main = "fixed",
  max_samples = 50,
  max_steps = 150,
  seed = "0x40"
)]
fn mbt_refresh_demand_matches_spec() -> impl Driver {
  RefreshDemandDriver::default()
}
