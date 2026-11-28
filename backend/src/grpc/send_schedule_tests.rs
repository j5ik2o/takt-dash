//! issue #40 の PR 1b：要求のある接続の送信の期限 `send_schedule`（設計 D4・不変条件 4、P3）。
//!
//! `send_schedule(now, last_sent, interval, dirty) -> SendDecision` は純粋関数で、`watch_state` の
//! 送信タスクはその結果で `sleep_until` する。`last_sent` は前の送信の完了、`interval` はその送信で
//! 予定した `applied`。期限（`last_sent + interval`）に、変化の有無によらず 1 回送る。
//! 変化（`dirty`）は期限まで合流させ、期限を早めない。
//!
//! `grpc/mod.rs` に次の 1 行を置いて読む：
//! `#[cfg(test)] #[path = "send_schedule_tests.rs"] mod send_schedule_tests;`

use std::time::Duration;

use proptest::prelude::*;
use tokio::time::Instant;

use super::{send_schedule, SendDecision};

fn secs(value: u64) -> Duration {
  Duration::from_secs(value)
}

#[test]
fn before_the_deadline_it_waits_until_last_sent_plus_interval() {
  let sent = Instant::now();
  for dirty in [false, true] {
    match send_schedule(sent, sent, secs(1), dirty) {
      | SendDecision::WaitUntil(deadline) => assert_eq!(deadline, sent + secs(1)),
      | SendDecision::SendNow => panic!("送った直後は送りません（dirty = {dirty}）"),
    }
    match send_schedule(sent + Duration::from_millis(999), sent, secs(1), dirty) {
      | SendDecision::WaitUntil(deadline) => assert_eq!(deadline, sent + secs(1), "変化は期限を早めません"),
      | SendDecision::SendNow => panic!("期限の前は送りません（dirty = {dirty}）"),
    }
  }
}

#[test]
fn at_or_after_the_deadline_it_sends_with_or_without_changes() {
  let sent = Instant::now();
  for dirty in [false, true] {
    assert!(
      matches!(send_schedule(sent + secs(5), sent, secs(5), dirty), SendDecision::SendNow),
      "期限ちょうどに送ります（dirty = {dirty}）"
    );
    assert!(
      matches!(send_schedule(sent + secs(9), sent, secs(5), dirty), SendDecision::SendNow),
      "期限を過ぎていればすぐ送ります（dirty = {dirty}）"
    );
  }
}

#[derive(Debug, Clone)]
struct Step {
  /// 前の出来事からの経過（ミリ秒）。
  gap_ms:      u64,
  /// この時刻に変化が届くか。
  change:      bool,
  /// 次に送るときに予定する間隔（下限の変更で送るたびに変わりうる。D6）。
  interval_ms: u64,
}

fn step() -> impl Strategy<Value = Step> {
  (
    prop::sample::select(vec![0u64, 1, 100, 499, 500, 999, 1000, 1001, 2500, 4000, 10_000]),
    any::<bool>(),
    prop::sample::select(vec![1000u64, 2000, 3000, 5000, 10_000]),
  )
    .prop_map(|(gap_ms, change, interval_ms)| Step { gap_ms, change, interval_ms })
}

proptest! {
  #![proptest_config(ProptestConfig::with_cases(512))]

  /// P3：任意の変化の到着と時刻の列で、間隔より速く送らず、最後の変化を落とさない。
  ///
  /// 送信タスクを素直に写したループで回す：変化の到着か、`WaitUntil` の期限で起き、`send_schedule`
  /// が `SendNow` なら、その時刻に組み立てて送る（止めた時計と同じく、組み立てと送信は 0 秒）。
  #[test]
  fn sends_are_never_faster_than_the_interval_and_no_change_is_dropped(
    steps in prop::collection::vec(step(), 1..80),
  ) {
    let start = Instant::now();
    let mut last_sent = start;
    let mut interval = Duration::from_millis(steps[0].interval_ms);
    let mut dirty = false;
    // (送った時刻, その送信の前に予定した間隔)
    let mut sends: Vec<(Instant, Duration)> = vec![(start, interval)];
    let mut changes: Vec<Instant> = Vec::new();
    let mut now = start;

    // 期限までに起きる出来事を順に処理する。
    let wake = |now: Instant,
                    last_sent: &mut Instant,
                    interval: &mut Duration,
                    dirty: &mut bool,
                    sends: &mut Vec<(Instant, Duration)>,
                    next_interval: Duration|
     -> Result<(), TestCaseError> {
      match send_schedule(now, *last_sent, *interval, *dirty) {
        | SendDecision::SendNow => {
          prop_assert!(now >= *last_sent + *interval, "期限の前に送りません");
          sends.push((now, *interval));
          *last_sent = now;
          *interval = next_interval;
          *dirty = false;
        },
        | SendDecision::WaitUntil(deadline) => {
          prop_assert!(deadline > now, "待つのは今より後の時刻まで");
          prop_assert_eq!(deadline, *last_sent + *interval, "待つのは前の送信から間隔まで");
        },
      }
      Ok(())
    };

    for step in &steps {
      let target = now + Duration::from_millis(step.gap_ms);
      let next_interval = Duration::from_millis(step.interval_ms);
      // 期限が出来事より先に来るなら、期限で起きる。
      while last_sent + interval <= target {
        now = last_sent + interval;
        wake(now, &mut last_sent, &mut interval, &mut dirty, &mut sends, next_interval)?;
      }
      now = target;
      if step.change {
        changes.push(now);
        dirty = true;
      }
      wake(now, &mut last_sent, &mut interval, &mut dirty, &mut sends, next_interval)?;
    }
    // 列の後も、期限まで時計を進めて 1 回起きる。
    now = last_sent + interval;
    let same_interval = interval;
    wake(now, &mut last_sent, &mut interval, &mut dirty, &mut sends, same_interval)?;

    for pair in sends.windows(2) {
      let ((previous, _), (next, planned)) = (pair[0], pair[1]);
      prop_assert!(next - previous >= planned, "間隔より速く送りません: {:?} < {:?}", next - previous, planned);
      prop_assert_eq!(next - previous, planned, "期限に送り、遅らせません");
    }
    for change in changes {
      let delivered = sends.iter().find(|(sent, _)| *sent >= change);
      prop_assert!(delivered.is_some(), "変化の後に必ず送ります（最後の変化を落とさない）");
      let (sent, planned) = delivered.expect("上で確かめました");
      prop_assert!(*sent - change <= *planned, "変化は、その時点の期限までに送ります");
    }
  }
}
