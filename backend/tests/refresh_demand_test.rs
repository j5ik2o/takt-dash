//! issue #40 の PR 1b：画面が求める更新間隔の登録簿 `RefreshDemand`（`backend/src/refresh.rs`）。
//!
//! 設計 `docs/design/issue-40.md` の D6・D7・D16・D17 と、テストにできる性質の E10・P2 を確かめる。
//! 時刻はどれも引数で渡す `tokio::time::Instant`（D17）で、実時間を待たない。
//!
//! 境界は Quint（`specs/quint/refresh-demand/refreshDemand.qnt`）に合わせる。
//! - 断るのは、同じ画面に「もっと大きい」試行が登録済みのときだけ（`isStale` の `>`）。
//! - 期限ちょうどの登録は切れている（`expired = now >= deadline`）。
//! - 切れた登録は `effective` が数えず、`touch` も延ばさない。
//!
//! 登録の有無は、公開の口だけで見る（`effective`、`subscribe`、
//! 古い試行の `acquire` が断られるか）。

use std::{
  collections::{BTreeMap, BTreeSet},
  time::Duration,
};

use proptest::prelude::*;
use takt_dash_backend::{
  refresh::{ttl, Attempt, DemandGuard, RefreshDemand, ScreenId, MAX_REFRESH_MS, MIN_REFRESH_MS, TTL_FACTOR, TTL_MIN},
  takt_dash::v1::RefreshRate,
};
use tokio::time::Instant;

const SCREEN_A: &str = "0123456789abcdef0123456789abcdef";
const SCREEN_B: &str = "fedcba9876543210fedcba9876543210";
const CONFIG_30S: Duration = Duration::from_secs(30);

fn secs(value: u64) -> Duration {
  Duration::from_secs(value)
}

fn screen(text: &str) -> ScreenId {
  ScreenId::try_from(text).expect("32 文字の 16 進は画面の識別子です")
}

fn attempt(value: u64) -> Attempt {
  Attempt::try_from(value).expect("1 以上の試行番号です")
}

fn acquire(demand: &RefreshDemand, text: &str, number: u64, rate: Duration, now: Instant) -> DemandGuard {
  demand.acquire(screen(text), attempt(number), rate, now).expect("新しい試行は登録できます")
}

/// その画面に `number` より大きい試行が登録済みか。古い試行を出して断られるかで見る。断られなければ
/// 登録してしまうので、すぐ落として元に戻す。
fn has_attempt_above(demand: &RefreshDemand, text: &str, number: u64, now: Instant) -> bool {
  match demand.acquire(screen(text), attempt(number), secs(10), now) {
    | Err(_) => true,
    | Ok(guard) => {
      drop(guard);
      false
    },
  }
}

// ===== 数値の置き場所 =====

#[test]
fn ttl_constants_match_the_design_and_the_refresh_rate_enum() {
  assert_eq!(TTL_FACTOR, 3);
  assert_eq!(TTL_MIN, secs(15), "寿命の下限は要求なしの再送の間隔（WATCH_RESEND_INTERVAL、15 秒）と同じ");
  assert_eq!(MIN_REFRESH_MS, RefreshRate::OneSecond as u32);
  assert_eq!(MAX_REFRESH_MS, RefreshRate::TenSeconds as u32);
  assert_eq!((MIN_REFRESH_MS, MAX_REFRESH_MS), (1000, 10000));
}

#[test]
fn ttl_is_three_times_applied_but_never_below_fifteen_seconds() {
  // 寿命 = max(3 × applied, 15 秒)（D7）。1・2・5 秒と、下限で 3 秒になった接続は 15 秒、
  // 10 秒は 30 秒。
  assert_eq!(ttl(secs(1)), secs(15));
  assert_eq!(ttl(secs(2)), secs(15));
  assert_eq!(ttl(secs(3)), secs(15));
  assert_eq!(ttl(secs(5)), secs(15));
  assert_eq!(ttl(Duration::from_millis(5001)), Duration::from_millis(15003));
  assert_eq!(ttl(secs(10)), secs(30));
  // 上限の 30 秒は、画面の見張り（40 秒）より短い。
  assert!(ttl(Duration::from_millis(u64::from(MAX_REFRESH_MS))) < secs(40));
}

// ===== 識別子と試行番号 =====

#[test]
fn screen_id_accepts_only_32_lowercase_hex_characters() {
  assert!(ScreenId::try_from(SCREEN_A).is_ok());
  assert!(ScreenId::try_from(SCREEN_B).is_ok());
  for invalid in [
    "",
    "0123456789abcdef0123456789abcde",
    "0123456789abcdef0123456789abcdef0",
    "0123456789ABCDEF0123456789ABCDEF",
    "0123456789abcdef0123456789abcdeg",
    "0123456789abcdef-123456789abcdef",
    " 0123456789abcdef0123456789abcde",
    "０123456789abcdef0123456789abcde",
  ] {
    assert!(ScreenId::try_from(invalid).is_err(), "{invalid:?} は画面の識別子ではありません");
  }
}

#[test]
fn attempt_starts_at_one() {
  assert!(Attempt::try_from(0u64).is_err(), "試行番号 0 は受けません");
  assert!(Attempt::try_from(1u64).is_ok());
  assert!(Attempt::try_from(u64::MAX).is_ok());
}

// ===== E10 =====

#[test]
fn without_demand_effective_is_the_configured_interval() {
  let demand = RefreshDemand::new();
  let now = Instant::now();
  assert_eq!(demand.effective(CONFIG_30S, now), CONFIG_30S);
  assert_eq!(demand.effective(secs(1), now), secs(1));
}

#[test]
fn effective_is_the_minimum_of_live_demands_floored_by_min_read_and_capped_by_config() {
  let demand = RefreshDemand::new();
  let now = Instant::now();
  let _five = acquire(&demand, SCREEN_A, 1, secs(5), now);
  assert_eq!(demand.effective(CONFIG_30S, now), secs(5));
  let _two = acquire(&demand, SCREEN_B, 1, secs(2), now);
  assert_eq!(demand.effective(CONFIG_30S, now), secs(2), "画面ごとの要求の最小値で読みます");
  // intervalSeconds のほうが短ければ、設定が勝つ（D16）。
  assert_eq!(demand.effective(secs(1), now), secs(1));
}

#[test]
fn effective_follows_the_design_examples_of_d16() {
  // intervalSeconds = 30、下限 5 秒、要求 1 秒 → 5 秒。
  let demand = RefreshDemand::new();
  let now = Instant::now();
  demand.set_min_read(secs(5));
  let guard = acquire(&demand, SCREEN_A, 1, secs(1), now);
  assert_eq!(demand.effective(CONFIG_30S, now), secs(5));
  // intervalSeconds = 1、下限 5 秒、要求 1 秒 → 1 秒（下限は画面の要求にだけ掛かる）。
  assert_eq!(demand.effective(secs(1), now), secs(1));
  // 要求なし → intervalSeconds。
  drop(guard);
  assert_eq!(demand.effective(CONFIG_30S, now), CONFIG_30S);
}

#[test]
fn applied_is_the_request_floored_by_the_current_min_read() {
  let demand = RefreshDemand::new();
  let now = Instant::now();
  let one = acquire(&demand, SCREEN_A, 1, secs(1), now);
  let ten = acquire(&demand, SCREEN_B, 1, secs(10), now);
  assert_eq!(demand.applied_for(&one), secs(1), "下限の初期値は 1000 ms");
  assert_eq!(demand.applied_for(&ten), secs(10));

  demand.set_min_read(secs(3));
  assert_eq!(demand.applied_for(&one), secs(3), "applied = max(要求, minReadIntervalMs)");
  assert_eq!(demand.applied_for(&ten), secs(10));
  assert_eq!(demand.effective(CONFIG_30S, now), secs(3));

  demand.set_min_read(Duration::from_millis(1000));
  assert_eq!(demand.applied_for(&one), secs(1), "下限を下げれば次の計算から戻ります");
}

#[test]
fn a_newer_attempt_replaces_the_registration_and_notifies_the_old_guard() {
  let demand = RefreshDemand::new();
  let now = Instant::now();
  let old = acquire(&demand, SCREEN_A, 1, secs(10), now);
  assert!(!old.is_superseded());
  let new = acquire(&demand, SCREEN_A, 2, secs(2), now);
  assert!(old.is_superseded(), "置き換えられた古い guard は印を持ちます");
  assert!(!new.is_superseded());
  assert_eq!(demand.effective(CONFIG_30S, now), secs(2), "同じ画面は 1 つの要求だけを持ちます");

  // 待てる future も終わる（送信タスクの select! の分岐）。
  let runtime = tokio::runtime::Builder::new_current_thread().enable_time().build().expect("ランタイムを作れます");
  runtime.block_on(async {
    tokio::time::timeout(secs(1), old.superseded()).await.expect("置き換えの通知は待たずに届きます");
  });
}

#[test]
fn the_same_attempt_number_is_not_rejected() {
  // Quint の isStale は「もっと大きい試行」だけを断る（>）。
  let demand = RefreshDemand::new();
  let now = Instant::now();
  let first = acquire(&demand, SCREEN_A, 3, secs(10), now);
  let again = demand.acquire(screen(SCREEN_A), attempt(3), secs(2), now).expect("同じ番号は断りません");
  assert!(first.is_superseded());
  assert_eq!(demand.effective(CONFIG_30S, now), secs(2));
  drop(again);
}

#[test]
fn an_older_attempt_is_rejected_and_leaves_the_registration_as_is() {
  let demand = RefreshDemand::new();
  let now = Instant::now();
  let new = acquire(&demand, SCREEN_A, 5, secs(2), now);
  let mut changes = demand.subscribe();
  changes.borrow_and_update();
  let stale = demand.acquire(screen(SCREEN_A), attempt(4), secs(1), now);
  assert!(stale.is_err(), "同じ画面にもっと大きい試行があれば断ります");
  assert_eq!(demand.effective(CONFIG_30S, now), secs(2), "断った要求は数えません");
  assert!(!new.is_superseded(), "断っても新しい登録は置き換わりません");
  assert!(!changes.has_changed().expect("登録簿は生きています"), "断っても通知しません");
  // 別の画面は関係ない。
  let _other = acquire(&demand, SCREEN_B, 1, secs(5), now);
}

#[test]
fn dropping_the_guard_releases_the_registration() {
  let demand = RefreshDemand::new();
  let now = Instant::now();
  let guard = acquire(&demand, SCREEN_A, 2, secs(1), now);
  assert!(has_attempt_above(&demand, SCREEN_A, 1, now));
  drop(guard);
  assert_eq!(demand.effective(CONFIG_30S, now), CONFIG_30S);
  assert!(!has_attempt_above(&demand, SCREEN_A, 1, now), "解放した後は古い番号も登録できます");
}

#[test]
fn dropping_a_superseded_guard_keeps_the_newer_registration() {
  let demand = RefreshDemand::new();
  let now = Instant::now();
  let old = acquire(&demand, SCREEN_A, 1, secs(10), now);
  let new = acquire(&demand, SCREEN_A, 2, secs(1), now);
  drop(old);
  assert_eq!(demand.effective(CONFIG_30S, now), secs(1), "古い guard の解放は新しい要求を消しません");
  assert!(has_attempt_above(&demand, SCREEN_A, 1, now));
  drop(new);
  assert_eq!(demand.effective(CONFIG_30S, now), CONFIG_30S);
}

#[test]
fn the_deadline_is_now_plus_ttl_of_applied() {
  let demand = RefreshDemand::new();
  let now = Instant::now();
  let one = acquire(&demand, SCREEN_A, 1, secs(1), now);
  let ten = acquire(&demand, SCREEN_B, 1, secs(10), now);
  assert_eq!(one.deadline(), now + secs(15), "1 秒の要求の寿命は 15 秒");
  assert_eq!(ten.deadline(), now + secs(30), "10 秒の要求の寿命は 30 秒");
}

#[test]
fn effective_does_not_count_a_registration_at_or_after_its_deadline() {
  let demand = RefreshDemand::new();
  let now = Instant::now();
  let guard = acquire(&demand, SCREEN_A, 1, secs(1), now);
  let deadline = guard.deadline();
  assert_eq!(demand.effective(CONFIG_30S, deadline - Duration::from_millis(1)), secs(1));
  assert_eq!(demand.effective(CONFIG_30S, deadline), CONFIG_30S, "期限ちょうどの登録は切れたものとして数えません");
  assert_eq!(demand.effective(CONFIG_30S, deadline + secs(1)), CONFIG_30S);
}

#[test]
fn touch_before_the_deadline_extends_it_by_ttl_of_applied() {
  let demand = RefreshDemand::new();
  let start = Instant::now();
  let guard = acquire(&demand, SCREEN_A, 1, secs(1), start);
  let later = start + secs(14);
  demand.touch(&guard, secs(1), later).expect("期限の前は延ばせます");
  assert_eq!(guard.deadline(), later + secs(15));
  assert_eq!(demand.effective(CONFIG_30S, start + secs(20)), secs(1), "延ばした寿命の中は数えます");

  // 延ばすときの寿命は、渡した applied から決める（下限で 10 秒になった接続は 30 秒）。
  let again = later + secs(1);
  demand.touch(&guard, secs(10), again).expect("期限の前は延ばせます");
  assert_eq!(guard.deadline(), again + secs(30));
}

#[test]
fn touch_at_or_after_the_deadline_is_expired_and_does_not_extend() {
  let demand = RefreshDemand::new();
  let start = Instant::now();
  let guard = acquire(&demand, SCREEN_A, 1, secs(1), start);
  let deadline = guard.deadline();
  assert!(demand.touch(&guard, secs(1), deadline).is_err(), "期限ちょうどは切れています");
  assert_eq!(guard.deadline(), deadline, "切れた後の touch は延ばしません");
  assert!(demand.touch(&guard, secs(1), deadline + secs(1)).is_err());
  assert_eq!(guard.deadline(), deadline);
  assert_eq!(demand.effective(CONFIG_30S, deadline + secs(1)), CONFIG_30S);
}

#[test]
fn subscribers_are_notified_on_acquire_release_and_min_read_change() {
  let demand = RefreshDemand::new();
  let now = Instant::now();
  let mut changes = demand.subscribe();
  changes.borrow_and_update();

  let guard = acquire(&demand, SCREEN_A, 1, secs(1), now);
  assert!(changes.has_changed().expect("登録簿は生きています"), "登録で通知します");
  changes.borrow_and_update();

  demand.set_min_read(secs(3));
  assert!(changes.has_changed().expect("登録簿は生きています"), "下限の変更で通知します");
  changes.borrow_and_update();

  drop(guard);
  assert!(changes.has_changed().expect("登録簿は生きています"), "解放で通知します");
}

#[test]
fn clones_share_the_same_registry() {
  // main.rs は 1 つの登録簿を ServiceDeps と Poller に渡す（同じものを共有する）。
  let demand = RefreshDemand::new();
  let shared = demand.clone();
  let now = Instant::now();
  let _guard = acquire(&demand, SCREEN_A, 1, secs(2), now);
  assert_eq!(shared.effective(CONFIG_30S, now), secs(2));
  shared.set_min_read(secs(5));
  assert_eq!(demand.effective(CONFIG_30S, now), secs(5));
}

// ===== P2 =====
//
// 任意の acquire・drop・touch・下限の変更・時刻の列で、実物を素直なモデルと照らし合わせる。
// - `effective` は D16 の式（期限が now より後の登録だけ）。
// - 登録を置き換えるのは同じ画面の同じか新しい試行だけで、古い試行は断る。
// - 古い guard の drop は新しい登録を消さない。
// - 期限ちょうど・期限後の touch は延ばさない。

#[derive(Debug, Clone)]
enum Op {
  Acquire { screen: usize, attempt: u64, rate_secs: u64 },
  Drop { slot: usize },
  Touch { slot: usize, applied_secs: u64 },
  SetMinRead { secs: u64 },
  Advance { millis: u64 },
}

fn op() -> impl Strategy<Value = Op> {
  prop_oneof![
    3 => (0usize..2, 1u64..6, prop::sample::select(vec![1u64, 2, 5, 10]))
      .prop_map(|(screen, attempt, rate_secs)| Op::Acquire { screen, attempt, rate_secs }),
    2 => (0usize..8).prop_map(|slot| Op::Drop { slot }),
    2 => (0usize..8, prop::sample::select(vec![1u64, 2, 3, 5, 10]))
      .prop_map(|(slot, applied_secs)| Op::Touch { slot, applied_secs }),
    1 => prop::sample::select(vec![1u64, 3, 5, 10]).prop_map(|secs| Op::SetMinRead { secs }),
    3 => prop::sample::select(vec![0u64, 1, 500, 1000, 4000, 14_999, 15_000, 16_000, 30_000])
      .prop_map(|millis| Op::Advance { millis }),
  ]
}

#[derive(Debug, Clone, Copy)]
struct ModelEntry {
  id:       u64,
  attempt:  u64,
  rate:     Duration,
  deadline: Instant,
}

const SCREENS: [&str; 2] = [SCREEN_A, SCREEN_B];

proptest! {
  #![proptest_config(ProptestConfig::with_cases(256))]

  #[test]
  fn the_registry_matches_a_simple_model(ops in prop::collection::vec(op(), 1..60)) {
    let demand = RefreshDemand::new();
    let mut now = Instant::now();
    let mut min_read = secs(1);
    let mut model: BTreeMap<usize, ModelEntry> = BTreeMap::new();
    // 持っている guard と、それが登録した (画面, id)。
    let mut guards: Vec<(DemandGuard, usize, u64)> = Vec::new();
    let mut next_id = 0u64;
    // 置き換えられた登録の id。
    let mut superseded: BTreeSet<u64> = BTreeSet::new();

    for op in ops {
      match op {
        | Op::Acquire { screen: s, attempt: a, rate_secs } => {
          let rate = secs(rate_secs);
          let result = demand.acquire(screen(SCREENS[s]), attempt(a), rate, now);
          let stale = model.get(&s).is_some_and(|entry| entry.attempt > a);
          prop_assert_eq!(result.is_err(), stale, "断るのは、もっと大きい試行が登録済みのときだけ: {:?}", op);
          if let Ok(guard) = result {
            let applied = rate.max(min_read);
            prop_assert_eq!(guard.deadline(), now + ttl(applied));
            next_id += 1;
            if let Some(previous) = model.get(&s) {
              superseded.insert(previous.id);
            }
            model.insert(s, ModelEntry { id: next_id, attempt: a, rate, deadline: now + ttl(applied) });
            guards.push((guard, s, next_id));
          }
        },
        | Op::Drop { slot } => {
          if slot < guards.len() {
            let (guard, s, id) = guards.remove(slot);
            drop(guard);
            if model.get(&s).is_some_and(|entry| entry.id == id) {
              model.remove(&s);
            }
          }
        },
        | Op::Touch { slot, applied_secs } => {
          if let Some((guard, s, id)) = guards.get(slot) {
            let applied = secs(applied_secs);
            let before = guard.deadline();
            let owner = model.get(s).is_some_and(|entry| entry.id == *id);
            let result = demand.touch(guard, applied, now);
            if owner && now < before {
              prop_assert!(result.is_ok(), "持ち主の期限前の touch は延ばします");
              prop_assert_eq!(guard.deadline(), now + ttl(applied));
              model.get_mut(s).expect("持ち主の登録があります").deadline = now + ttl(applied);
            } else if owner {
              prop_assert!(result.is_err(), "期限ちょうど・期限後の touch は Expired");
              prop_assert_eq!(guard.deadline(), before, "切れた後の touch は延ばしません");
            }
            // 持ち主でない guard の touch は、登録簿に何もしない（下の effective で確かめる）。
          }
        },
        | Op::SetMinRead { secs: value } => {
          min_read = secs(value);
          demand.set_min_read(min_read);
        },
        | Op::Advance { millis } => {
          now += Duration::from_millis(millis);
        },
      }

      // 置き換えられた guard だけが印を持つ（置き換えた側が後で外れても、印は消えない）。
      for (guard, s, id) in &guards {
        let owner = model.get(s).is_some_and(|entry| entry.id == *id);
        prop_assert_eq!(guard.is_superseded(), superseded.contains(id),
          "置き換えの印は、同じ画面の次の登録に置き換えられた guard だけ");
        if owner {
          prop_assert_eq!(demand.applied_for(guard), model[s].rate.max(min_read));
        }
      }

      for config in [secs(1), secs(2), CONFIG_30S] {
        let live = model.values().filter(|entry| entry.deadline > now).map(|entry| entry.rate).min();
        let expected = match live {
          | None => config,
          | Some(rate) => config.min(min_read.max(rate)),
        };
        prop_assert_eq!(demand.effective(config, now), expected, "D16 の式（期限前の登録だけ）");
      }
    }
  }
}
