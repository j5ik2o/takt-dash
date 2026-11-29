//! #483：WatchState の接続が終わるとき、理由を 1 行の INFO のログに出す。毎秒の送信の行は出さない。
//!
//! ログの欄（本番の実装が満たす形）:
//! - `reason`：
//!   - `client_closed`：受け手（BFF）が閉じた
//!   - `shutdown`：停止の合図
//!   - `superseded`：同じ画面の新しい試行に置き換えられた
//!   - `expired_send_queue`：送信の列が空かないまま寿命が切れた
//!   - `expired_after_assembly`：組み立ての後に寿命が切れていた
//!   - `send_failed`：送信の失敗
//! - `screen`・`attempt`：要求の値。要求の無い接続も同じ欄を出す（値は問わない）。
//! - `duration_ms`：接続の長さ（ミリ秒）。
//!
//! 受け手が落ちると、送信の失敗（`reserve`・`send` の `Err`）と切断（`closed`）が同時に選べる
//! ようになり、`select!` は乱数でどちらかを選ぶ。送信を待つ間の切断は、どちらの理由も受ける。

use super::*;

const RECEIVER_GONE_DURING_A_SEND: &[&str] = &["client_closed", "send_failed"];

/// 行の `key=値` の値。値の引用符は外す。欄が無ければ `None`。
fn field<'a>(line: &'a str, key: &str) -> Option<&'a str> {
  let needle = format!("{key}=");
  let (index, _) = line.match_indices(&needle).find(|(index, _)| line[..*index].ends_with([' ', '{']))?;
  let value = line[index + needle.len()..].split([' ', '}']).next().unwrap_or_default();
  Some(value.trim_matches('"'))
}

/// 取り込んだログのうち、接続の終わりの行（`reason` の欄を持つ行）。
fn end_lines(logs: &CapturedLogs) -> Vec<String> {
  logs.contents().lines().filter(|line| field(line, "reason").is_some()).map(str::to_owned).collect()
}

/// 終わりの行がちょうど 1 本で、INFO で、欄がそろい、理由が `reasons`
/// のどれかであることを確かめる。
fn assert_one_end_line(logs: &CapturedLogs, reasons: &[&str]) -> String {
  let lines = end_lines(logs);
  assert_eq!(lines.len(), 1, "接続の終わりの理由の行はちょうど 1 本です（{reasons:?}）。ログ:\n{}", logs.contents());
  let line = lines[0].clone();
  assert!(line.contains(" INFO "), "終わりの行は INFO です: {line}");
  let reason = field(&line, "reason").unwrap_or_default();
  assert!(reasons.contains(&reason), "理由は {reasons:?} のどれかです: {line}");
  for key in ["screen", "attempt"] {
    assert!(field(&line, key).is_some(), "{key} の欄があります: {line}");
  }
  assert!(
    field(&line, "duration_ms").is_some_and(|value| value.parse::<u64>().is_ok()),
    "duration_ms は整数です: {line}"
  );
  line
}

/// 画面 [`SCREEN_A`] の要求のある接続の終わりの行を確かめる。
fn assert_demand_end(logs: &CapturedLogs, reasons: &[&str], attempt: u64) {
  let line = assert_one_end_line(logs, reasons);
  assert_eq!(field(&line, "screen"), Some(SCREEN_A), "要求の画面を出します: {line}");
  assert_eq!(field(&line, "attempt"), Some(attempt.to_string().as_str()), "要求の試行を出します: {line}");
}

/// 時計を少しだけ進めて、送信タスクに順番を回す。組み立てを止めている間も使える。
async fn let_the_sender_run() {
  tokio::time::advance(Duration::from_millis(10)).await;
}

// ===== 要求のある接続 =====

#[tokio::test(start_paused = true)]
async fn a_demand_closed_between_sends_logs_client_closed_once_and_nothing_per_send() {
  let (logs, _guard) = capture_logs();
  let harness = seeded_harness();
  let service = demand::service(&harness, None);
  let mut stream = open(&service, request(ONE_SECOND, SCREEN_A, 2)).await;
  let _ = next_state(&mut stream).await;
  let after_initial = logs.contents();
  for _ in 0..5 {
    let _ = next_state(&mut stream).await;
  }
  assert_eq!(logs.contents(), after_initial, "毎秒の送信では INFO の行を増やしません");

  drop(stream);
  let_the_sender_run().await;
  assert_eq!(harness.change_receiver_count(), 0, "送信タスクは終わっています");
  assert_demand_end(&logs, &["client_closed"], 2);
}

#[tokio::test(start_paused = true)]
async fn a_demand_closed_during_a_periodic_assembly_logs_client_closed() {
  let (logs, _guard) = capture_logs();
  let harness = seeded_harness();
  let mut gate = AssemblyGate::holding(2);
  let service = demand::service(&harness, Some(gate.assembler.clone()));
  let stream = open_and_hold_the_first_periodic_assembly(&harness, &service, &mut gate).await;

  drop(stream);
  let_the_sender_run().await;
  assert_eq!(harness.change_receiver_count(), 0, "送信タスクは終わっています");
  assert_demand_end(&logs, &["client_closed"], 2);

  gate.release();
  tokio::time::sleep(Duration::from_secs(5)).await;
  assert_demand_end(&logs, &["client_closed"], 2);
}

#[tokio::test(start_paused = true)]
async fn a_demand_closed_while_a_send_waits_for_room_logs_that_the_receiver_is_gone() {
  // 送信の失敗と切断の分岐のどちらが選ばれても行が出ることを見るため、32 回繰り返す。
  let harness = seeded_harness();
  for _ in 0..32 {
    let (logs, _guard) = capture_logs();
    let (assembler, calls) = counting_assembler();
    let service = demand::service(&harness, Some(assembler));
    let stream = open_and_block_the_first_periodic_send(&service, &calls, 2).await;
    assert_eq!(end_lines(&logs), Vec::<String>::new(), "開いている間は終わりの行を出しません");

    drop(stream);
    let_the_sender_run().await;
    assert_eq!(harness.change_receiver_count(), 0, "送信タスクは終わっています");
    assert_demand_end(&logs, RECEIVER_GONE_DURING_A_SEND, 2);
  }
}

#[tokio::test(start_paused = true)]
async fn a_demand_stopped_between_sends_logs_shutdown() {
  let (logs, _guard) = capture_logs();
  let harness = seeded_harness();
  let service = demand::service(&harness, None);
  let mut stream = open(&service, request(ONE_SECOND, SCREEN_A, 2)).await;
  let _ = next_state(&mut stream).await;

  let _ = service.stop.send(true);
  assert_ends(&mut stream, "停止の合図でストリームは終わります").await;
  assert_demand_end(&logs, &["shutdown"], 2);
}

#[tokio::test(start_paused = true)]
async fn a_demand_stopped_during_a_periodic_assembly_logs_shutdown() {
  let (logs, _guard) = capture_logs();
  let harness = seeded_harness();
  let mut gate = AssemblyGate::holding(2);
  let service = demand::service(&harness, Some(gate.assembler.clone()));
  let _stream = open_and_hold_the_first_periodic_assembly(&harness, &service, &mut gate).await;

  let _ = service.stop.send(true);
  let_the_sender_run().await;
  assert_eq!(harness.change_receiver_count(), 0, "送信タスクは終わっています");
  assert_demand_end(&logs, &["shutdown"], 2);
  gate.release();
}

#[tokio::test(start_paused = true)]
async fn a_demand_stopped_while_a_send_waits_for_room_logs_shutdown() {
  let (logs, _guard) = capture_logs();
  let harness = seeded_harness();
  let (assembler, calls) = counting_assembler();
  let service = demand::service(&harness, Some(assembler));
  let _stream = open_and_block_the_first_periodic_send(&service, &calls, 2).await;

  let _ = service.stop.send(true);
  let_the_sender_run().await;
  assert_eq!(harness.change_receiver_count(), 0, "送信タスクは終わっています");
  assert_demand_end(&logs, &["shutdown"], 2);
}

#[tokio::test(start_paused = true)]
async fn a_demand_superseded_between_sends_logs_superseded_for_the_old_attempt_only() {
  let (logs, _guard) = capture_logs();
  let harness = seeded_harness();
  let service = demand::service(&harness, None);
  let mut old = open(&service, request(TEN_SECONDS, SCREEN_A, 1)).await;
  let _ = next_state(&mut old).await;

  let mut new = open(&service, request(TWO_SECONDS, SCREEN_A, 2)).await;
  let _ = next_state(&mut new).await;
  assert_ends(&mut old, "置き換えられた古いストリームは終わります").await;
  assert_demand_end(&logs, &["superseded"], 1);
}

#[tokio::test(start_paused = true)]
async fn a_demand_superseded_during_a_periodic_assembly_logs_superseded() {
  let (logs, _guard) = capture_logs();
  let harness = seeded_harness();
  let mut gate = AssemblyGate::holding(2);
  let service = demand::service(&harness, Some(gate.assembler.clone()));
  let mut old = open(&service, request(ONE_SECOND, SCREEN_A, 1)).await;
  let _ = next_state(&mut old).await;
  gate.wait_entered().await;

  let mut new = open(&service, request(TWO_SECONDS, SCREEN_A, 2)).await;
  let _ = next_state(&mut new).await;
  gate.release();
  assert_ends(&mut old, "置き換えられた古い接続は、組み立ての後に送らずに終わります").await;
  assert_demand_end(&logs, &["superseded"], 1);
}

#[tokio::test(start_paused = true)]
async fn a_demand_superseded_while_a_send_waits_for_room_logs_superseded() {
  // 空きと置き換えが同時に選べるので、どちらの分岐でも同じ理由が出ることを 64 回で見る。
  let harness = seeded_harness();
  for _ in 0..64 {
    let (logs, _guard) = capture_logs();
    let (assembler, calls) = counting_assembler();
    let service = demand::service(&harness, Some(assembler));
    let mut old = open_and_block_the_first_periodic_send(&service, &calls, 1).await;

    let _newer = service
      .demand
      .acquire(
        ScreenId::try_from(SCREEN_A).expect("画面の識別子です"),
        Attempt::try_from(2).expect("試行番号です"),
        Duration::from_secs(2),
        tokio::time::Instant::now(),
      )
      .expect("新しい試行は登録できます");
    let _ = old.as_mut().try_recv().expect("列にあるのは初期状態です");
    assert_ends(&mut old, "置き換えの後にできた空きへ、古い接続の状態を送りません").await;
    assert_demand_end(&logs, &["superseded"], 1);
  }
}

#[tokio::test(start_paused = true)]
async fn a_demand_expired_on_a_full_send_queue_logs_expired_send_queue() {
  let (logs, _guard) = capture_logs();
  let harness = seeded_harness();
  let service = demand::service(&harness, None);
  let start = tokio::time::Instant::now();
  let _unread = open(&service, request(ONE_SECOND, SCREEN_A, 2)).await;

  tokio::time::sleep_until(start + Duration::from_millis(14_500)).await;
  assert_eq!(end_lines(&logs), Vec::<String>::new(), "寿命の中は終わりの行を出しません");
  tokio::time::sleep_until(start + Duration::from_millis(15_500)).await;
  assert_eq!(harness.change_receiver_count(), 0, "送信タスクは終わっています");
  assert_demand_end(&logs, &["expired_send_queue"], 2);
}

#[tokio::test(start_paused = true)]
async fn a_demand_whose_room_appears_only_after_expiry_logs_expired_send_queue() {
  // 空きと期限切れが同時に選べるので、どちらの分岐でも同じ理由が出ることを 64 回で見る。
  let harness = seeded_harness();
  for _ in 0..64 {
    let (logs, _guard) = capture_logs();
    let (assembler, calls) = counting_assembler();
    let service = demand::service(&harness, Some(assembler));
    let start = tokio::time::Instant::now();
    let mut stream = open_and_block_the_first_periodic_send(&service, &calls, 2).await;
    tokio::time::sleep_until(start + Duration::from_millis(14_500)).await;

    let rest = advance_clock_only(Duration::from_secs(1)).await;
    let _ = stream.as_mut().try_recv().expect("列にあるのは初期状態です");
    rest.await;
    assert_ends(&mut stream, "寿命の後にできた空きへ、期限切れの接続の状態を送りません").await;
    assert_demand_end(&logs, &["expired_send_queue"], 2);
  }
}

#[tokio::test(start_paused = true)]
async fn a_demand_expired_during_a_periodic_assembly_logs_expired_after_assembly() {
  let harness = seeded_harness();
  for _ in 0..16 {
    let (logs, _guard) = capture_logs();
    let mut gate = AssemblyGate::holding(2);
    let service = demand::service(&harness, Some(gate.assembler.clone()));
    let mut stream = open_and_hold_the_first_periodic_assembly(&harness, &service, &mut gate).await;

    tokio::time::advance(Duration::from_secs(16)).await;
    gate.release();
    assert_ends(&mut stream, "期限を過ぎた要求は、組み立ての後に送らずに閉じます").await;
    assert_demand_end(&logs, &["expired_after_assembly"], 2);
  }
}

// ===== 要求の無い接続（従来の経路） =====

#[tokio::test(start_paused = true)]
async fn a_connection_without_demand_closed_between_sends_logs_client_closed_once_and_nothing_per_send() {
  let (logs, _guard) = capture_logs();
  let harness = seeded_harness();
  let service = demand::service(&harness, None);
  let mut stream = open(&service, WatchStateRequest::default()).await;
  let _ = next_state(&mut stream).await;
  let after_initial = logs.contents();
  for _ in 0..3 {
    let _ = next_state(&mut stream).await;
  }
  assert_eq!(logs.contents(), after_initial, "再送では INFO の行を増やしません");

  drop(stream);
  let_the_sender_run().await;
  assert_eq!(harness.change_receiver_count(), 0, "送信タスクは終わっています");
  assert_one_end_line(&logs, &["client_closed"]);
}

#[tokio::test(start_paused = true)]
async fn a_connection_without_demand_stopped_between_sends_logs_shutdown() {
  let (logs, _guard) = capture_logs();
  let harness = seeded_harness();
  let service = demand::service(&harness, None);
  let mut stream = open(&service, WatchStateRequest::default()).await;
  let _ = next_state(&mut stream).await;

  let _ = service.stop.send(true);
  assert_ends(&mut stream, "停止の合図でストリームは終わります").await;
  assert_one_end_line(&logs, &["shutdown"]);
}

/// 要求の無い接続を読まずに開き、変化を送り続けて、列（容量 16）が埋まった送信の待ちまで進める。
async fn open_and_block_a_send_without_demand(
  harness: &GrpcHarness,
  service: &DemandService,
  calls: &AtomicUsize,
) -> StateStream {
  let stream = open(service, WatchStateRequest::default()).await;
  for _ in 0..32 {
    let _ = harness.changes.send(());
    tokio::time::sleep(Duration::from_millis(10)).await;
  }
  assert_eq!(calls.load(Ordering::SeqCst), 17, "初回と 16 回の組み立てが済み、送信が空きを待っています");
  stream
}

#[tokio::test(start_paused = true)]
async fn a_connection_without_demand_stopped_while_a_send_waits_logs_shutdown() {
  let (logs, _guard) = capture_logs();
  let harness = seeded_harness();
  let (assembler, calls) = counting_assembler();
  let service = demand::service(&harness, Some(assembler));
  let _stream = open_and_block_a_send_without_demand(&harness, &service, &calls).await;

  let _ = service.stop.send(true);
  let_the_sender_run().await;
  assert_eq!(harness.change_receiver_count(), 0, "送信タスクは終わっています");
  assert_one_end_line(&logs, &["shutdown"]);
}

#[tokio::test(start_paused = true)]
async fn a_connection_without_demand_closed_while_a_send_waits_logs_that_the_receiver_is_gone() {
  // 送信の失敗と切断の分岐のどちらが選ばれても行が出ることを見るため、32 回繰り返す。
  let harness = seeded_harness();
  for _ in 0..32 {
    let (logs, _guard) = capture_logs();
    let (assembler, calls) = counting_assembler();
    let service = demand::service(&harness, Some(assembler));
    let stream = open_and_block_a_send_without_demand(&harness, &service, &calls).await;

    drop(stream);
    let_the_sender_run().await;
    assert_eq!(harness.change_receiver_count(), 0, "送信タスクは終わっています");
    assert_one_end_line(&logs, RECEIVER_GONE_DURING_A_SEND);
  }
}

// ===== 接続の長さ =====

#[tokio::test]
async fn the_end_line_reports_how_long_the_connection_lasted() {
  // 実時間で 300 ms 開いた接続の長さを確かめる。どの時計で測るかは問わない。
  let harness = seeded_harness();
  for watch in [request(ONE_SECOND, SCREEN_A, 2), WatchStateRequest::default()] {
    let (logs, _guard) = capture_logs();
    let service = demand::service(&harness, None);
    let mut stream = open(&service, watch).await;
    let _ = next_state(&mut stream).await;
    tokio::time::sleep(Duration::from_millis(300)).await;

    drop(stream);
    for _ in 0..500 {
      if harness.change_receiver_count() == 0 {
        break;
      }
      tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(harness.change_receiver_count(), 0, "送信タスクは終わっています");
    let line = assert_one_end_line(&logs, &["client_closed"]);
    let duration_ms: u64 = field(&line, "duration_ms").and_then(|value| value.parse().ok()).expect("整数です");
    assert!((300..60_000).contains(&duration_ms), "300 ms 開いた接続の長さです: {line}");
  }
}
