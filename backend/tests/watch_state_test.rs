//! gRPC の WatchState が接続時に即時に全件を返し、その後の定期読み取りで状態が変わったときに
//! 新しい DashboardState
//! を同じストリームへ送り、サーバーを止めるとストリームが終わることを検証する。

mod common;
mod grpc_harness;
mod watch_state_end_log;

use std::{
  path::Path,
  sync::atomic::{AtomicUsize, Ordering},
};

use chrono::Utc;
use common::*;
use grpc_harness::{client, start_server, GrpcHarness};
use serde_json::json;
use takt_dash_backend::{
  config::{ServerMeta, Thresholds},
  domain::{SilentMinutes, StaleMinutes},
  model::{ExecutionStatus, GoalStatus, ProjectSnapshot},
  poller::Poller,
  takt_dash::v1::WatchStateRequest,
};
use tokio::time::{timeout, Duration};
use tokio_stream::StreamExt;
use tonic::Request;

fn project_dir() -> &'static Path {
  Path::new("/abs/takt-dash")
}

fn goal_state(goal_id: &str) -> serde_json::Value {
  json!({
    "goals": [ { "id": goal_id, "status": "created", "executionStatus": "active", "objective": format!("ゴール {goal_id}"), "integrationBranch": format!("takt/{goal_id}") } ]
  })
}

/// ストアに現在の状態を入れ、poller を繋いだ土台を作る。
fn seeded_harness() -> GrpcHarness {
  let harness =
    GrpcHarness::builder().single_project(project("takt-dash", project_dir()), server_meta(), goal_state("g1")).build();
  let snapshot = ProjectSnapshot {
    goals: vec![goal("g1", GoalStatus::Created, ExecutionStatus::Active)],
    tasks: vec![],
    inquiries: vec![],
    runs: vec![],
    notifications: vec![],
    proposals: vec![],
    ..ProjectSnapshot::empty()
  };
  harness.store.record_success("takt-dash", snapshot, time("2026-11-13T12:00:00Z"));
  harness
}

#[tokio::test]
async fn watch_state_sends_the_current_state_immediately_then_follows_changes_on_the_same_stream() {
  let harness = seeded_harness();
  let server = start_server(&harness).await;
  let mut client = client(server.address).await;

  let mut stream =
    client.watch_state(WatchStateRequest::default()).await.expect("状態ストリーミングへ接続できます").into_inner();

  // 接続直後に、現在の全件を即時に返す。
  let first = timeout(Duration::from_secs(5), stream.message())
    .await
    .expect("初回の全件は即時に届きます")
    .expect("ストリームから読めます")
    .expect("初回の状態があります");
  assert_eq!(first.goals.len(), 1, "初回は現在の全件を返します");
  assert_eq!(first.goals[0].goal_id, "g1");

  // 同じストリームを開いたまま、定期読み取りで状態を変える。
  let mut poller = Poller::new(
    harness.config_path().to_path_buf(),
    harness.activity.clone(),
    harness.store.clone(),
    harness.changes.clone(),
    harness.registry.clone(),
  );
  harness.rewrite_state(goal_state("g2"));
  poller.read_cycle_once().await.expect("状態を変えるサイクルを実行できます");

  let second = timeout(Duration::from_secs(5), stream.message())
    .await
    .expect("状態が変われば新しい状態が届きます")
    .expect("ストリームから読めます")
    .expect("変化後の状態があります");
  let goal_ids: Vec<&str> = second.goals.iter().map(|goal| goal.goal_id.as_str()).collect();
  assert_eq!(goal_ids, vec!["g2"], "同じストリームで変化後の状態へ追従します");

  poller.shutdown().await;
  server.stop().await;
}

#[tokio::test]
async fn watch_state_does_not_resend_when_a_cycle_leaves_the_state_unchanged() {
  struct StaticNormalSampler;
  impl takt_dash_backend::host_load::HostLoadSampler for StaticNormalSampler {
    fn sample_raw(
      &mut self,
    ) -> Result<takt_dash_backend::host_load::RawHostMetrics, takt_dash_backend::host_load::HostLoadError> {
      Ok(takt_dash_backend::host_load::RawHostMetrics {
        cpu_ticks:          None,
        memory_used_bytes:  1024,
        memory_total_bytes: 4096,
        load_avg:           [1.0, 1.0, 1.0],
        cpu_logical_cores:  8,
      })
    }
  }

  let harness = seeded_harness();
  let config = takt_dash_backend::config::load_config(harness.config_path()).expect("設定を読めます");
  harness.store.set_server_hosts(config.server_hosts.clone());
  harness.store.set_host_load(Some(takt_dash_backend::host_load::HostLoadSample::Ok {
    sampled_at:         time("2026-11-13T12:00:00Z"),
    level:              takt_dash_backend::host_load::HostLoadLevel::Normal,
    cpu_usage_percent:  None,
    memory_used_bytes:  1024,
    memory_total_bytes: 4096,
    load_avg_1m:        1.0,
    load_avg_5m:        1.0,
    load_avg_15m:       1.0,
    cpu_logical_cores:  8,
  }));
  let server = start_server(&harness).await;
  let mut client = client(server.address).await;

  let mut stream =
    client.watch_state(WatchStateRequest::default()).await.expect("状態ストリーミングへ接続できます").into_inner();
  let _first = timeout(Duration::from_secs(5), stream.message())
    .await
    .expect("初回の全件は即時に届きます")
    .expect("ストリームから読めます")
    .expect("初回の状態があります");

  // 状態を変えないサイクルを回す。
  let mut poller = Poller::new(
    harness.config_path().to_path_buf(),
    harness.activity.clone(),
    harness.store.clone(),
    harness.changes.clone(),
    harness.registry.clone(),
  )
  .with_host_load_sampler(Box::new(StaticNormalSampler));
  poller.read_cycle_once().await.expect("状態を変えないサイクルを実行できます");

  let unsent = timeout(Duration::from_millis(500), stream.message()).await;
  assert!(unsent.is_err(), "状態が変わっていないサイクルでは何も送りません: {unsent:?}");

  poller.shutdown().await;
  server.stop().await;
}

#[tokio::test]
async fn watch_state_stream_ends_when_the_server_stops() {
  let harness = seeded_harness();
  let server = start_server(&harness).await;
  let mut client = client(server.address).await;

  let mut stream =
    client.watch_state(WatchStateRequest::default()).await.expect("状態ストリーミングへ接続できます").into_inner();
  let _first = timeout(Duration::from_secs(5), stream.message())
    .await
    .expect("初回の全件は即時に届きます")
    .expect("ストリームから読めます")
    .expect("初回の状態があります");

  server.stop().await;

  // サーバーを止めるとストリームは終わり、それ以上の状態は届きません。
  let ended = timeout(Duration::from_secs(5), stream.message()).await.expect("ストリームは終わります");
  match ended {
    | Ok(None) => {},
    | Err(status) => panic!("サーバー停止でストリームは終わる必要がありますが、エラーが届きました: {status:?}"),
    | Ok(Some(state)) => panic!("サーバー停止後に状態が届きました: {state:?}"),
  }

  // クライアント側も終了したことを観測する。以降の受信は None です。
  let after = timeout(Duration::from_secs(5), stream.message()).await;
  if let Ok(Ok(Some(state))) = after {
    panic!("終端後に状態が届きました: {state:?}");
  }
}

#[tokio::test]
async fn watch_state_sends_the_current_thresholds_after_a_config_change() {
  // 同じ接続を開いたまま設定の閾値を書き換え、変化通知後の第2メッセージの thresholds が
  // 変更後の値になることを観測する。接続時にキャプチャした旧値を再利用すると失敗する。
  let harness = seeded_harness();
  let server = start_server(&harness).await;
  let mut client = client(server.address).await;

  let mut stream =
    client.watch_state(WatchStateRequest::default()).await.expect("状態ストリーミングへ接続できます").into_inner();
  let first = timeout(Duration::from_secs(5), stream.message())
    .await
    .expect("初回の全件は即時に届きます")
    .expect("ストリームから読めます")
    .expect("初回の状態があります");
  assert_eq!(
    first.thresholds.expect("閾値があります").pending_decision_stale_minutes,
    240,
    "初回は接続時の閾値を返します"
  );

  // 設定の閾値を滞留 1 分・無音 3 分へ書き換え、定期読み取りの1サイクルを回す。
  harness.rewrite_thresholds(Thresholds {
    pending_decision_stale_minutes: StaleMinutes::try_from(1).expect("テストの閾値は有効です"),
    run_log_silent_minutes:         SilentMinutes::try_from(3).expect("テストの閾値は有効です"),
    mergeable_pr_stale_minutes:     takt_dash_backend::domain::MergeablePrStaleMinutes::try_from(30)
      .expect("テストの閾値は有効です"),
    connection_failure_count:       1,
    connection_delay_seconds:       3,
  });
  let mut poller = Poller::new(
    harness.config_path().to_path_buf(),
    harness.activity.clone(),
    harness.store.clone(),
    harness.changes.clone(),
    harness.registry.clone(),
  );
  poller.read_cycle_once().await.expect("閾値を変えるサイクルを実行できます");

  let second = timeout(Duration::from_secs(5), stream.message())
    .await
    .expect("閾値が変われば新しい状態が届きます")
    .expect("ストリームから読めます")
    .expect("変化後の状態があります");
  let thresholds = second.thresholds.expect("閾値があります");
  assert_eq!(
    thresholds.pending_decision_stale_minutes, 1,
    "変化通知後の閾値は変更後の値を返します（接続時の旧値ではありません）"
  );
  assert_eq!(thresholds.run_log_silent_minutes, 3, "無音の閾値も変更後に追随します");

  poller.shutdown().await;
  server.stop().await;
}

#[tokio::test]
async fn watch_state_sends_the_current_server_meta_after_a_config_change() {
  // 同じ接続を開いたまま設定のサーバー表示情報を書き換え、変化通知後の第2メッセージの servers が
  // 変更後の値になることを観測する。起動時だけ server_meta を読み込む実装では、
  // 変化通知そのものが届かず、旧値のままになる。
  let harness = seeded_harness();
  let server = start_server(&harness).await;
  let mut client = client(server.address).await;

  let mut stream =
    client.watch_state(WatchStateRequest::default()).await.expect("状態ストリーミングへ接続できます").into_inner();
  let first = timeout(Duration::from_secs(5), stream.message())
    .await
    .expect("初回の全件は即時に届きます")
    .expect("ストリームから読めます")
    .expect("初回の状態があります");
  assert_eq!(first.servers[0].name, "j5ik2o-mac-mini", "初回は接続時のサーバー表示情報を返します");

  // 設定のサーバー表示情報を書き換え、定期読み取りの1サイクルを回す。
  harness
    .rewrite_server_meta("mac-mini", ServerMeta { name: "renamed-mini".to_owned(), kind: "Mac Studio".to_owned() });
  let mut poller = Poller::new(
    harness.config_path().to_path_buf(),
    harness.activity.clone(),
    harness.store.clone(),
    harness.changes.clone(),
    harness.registry.clone(),
  );
  poller.read_cycle_once().await.expect("サーバー表示情報を変えるサイクルを実行できます");

  let second = timeout(Duration::from_secs(5), stream.message())
    .await
    .expect("サーバー表示情報が変われば新しい状態が届きます")
    .expect("ストリームから読めます")
    .expect("変化後の状態があります");
  assert_eq!(second.servers.len(), 1, "設定にあるサーバーだけを返します");
  assert_eq!(second.servers[0].name, "renamed-mini", "変化通知後のサーバー名は変更後の値です");
  assert_eq!(second.servers[0].kind, "Mac Studio", "種類も変更後に追随します");

  poller.shutdown().await;
  server.stop().await;
}

#[tokio::test]
async fn watch_state_task_ends_when_the_client_disconnects() {
  // クライアント側のストリームを drop すると、送信タスクは変化通知や停止通知を待たずに
  // 購読を解除する。変化通知を送らずに receiver_count の復帰を観測する。切断を検知せず
  // 次の変化通知まで残る実装では失敗する。
  let harness = seeded_harness();
  let server = start_server(&harness).await;
  let mut client = client(server.address).await;

  let mut stream =
    client.watch_state(WatchStateRequest::default()).await.expect("状態ストリーミングへ接続できます").into_inner();
  let _first = timeout(Duration::from_secs(5), stream.message())
    .await
    .expect("初回の全件は即時に届きます")
    .expect("ストリームから読めます")
    .expect("初回の状態があります");
  assert_eq!(harness.change_receiver_count(), 1, "接続中は購読者が 1 人います");

  // クライアントのストリームを drop して切断する。変化通知は送らない。
  drop(stream);

  // 送信タスクが自分で切断を検知して終了するのを待つ。
  let mut ended = false;
  for _ in 0..50 {
    tokio::time::sleep(Duration::from_millis(100)).await;
    if harness.change_receiver_count() == 0 {
      ended = true;
      break;
    }
  }
  assert!(ended, "変化通知を送らなくても、クライアント切断で WatchState の送信タスクが終了し購読が解除されます");

  server.stop().await;
}

#[tokio::test]
async fn watch_state_task_ends_when_the_server_stops_while_a_send_is_waiting() {
  // 送信のバッファを満たし、状態の送信が相手の受信待ちで詰まっている間にサーバーを止める。
  // 送信の待機中も停止通知を監視する実装では、送信の完了を待たずに送信タスクが終了する。
  // 停止通知を送信の後でしか見ない実装では、購読者が残り続ける。
  use takt_dash_backend::{
    grpc::{ServiceDeps, TaktDashServiceImpl},
    takt_dash::v1::takt_dash_service_server::TaktDashService,
  };
  use tokio::sync::watch;

  let harness = seeded_harness();
  let (stop, stop_rx) = watch::channel(false);
  let conversation = std::sync::Arc::new(takt_dash_backend::conversation::ConversationReader::new(
    takt_dash_backend::conversation::ConversationPaths::from_home(harness.home()),
  ));
  let service = TaktDashServiceImpl::new(ServiceDeps {
    store: harness.store.clone(),
    activity: harness.activity.clone(),
    config_path: harness.config_path().to_path_buf(),
    conversation,
    changes: harness.changes.clone(),
    shutdown: stop_rx,
    registry: harness.registry.clone(),
    refresh_demand: takt_dash_backend::refresh::RefreshDemand::new(),
  });

  let response = service.watch_state(Request::new(WatchStateRequest::default())).await.expect("購読を開始できます");
  // クライアントをまだ読まず、送信タスクの送信をバッファで詰まらせる。変化通知を送り続けて
  // 送信が待ちに入るのを確実にする。
  let stream = response.into_inner();
  assert_eq!(harness.change_receiver_count(), 1, "接続中は購読者が 1 人います");
  let mut drained = 0;
  while drained < 64 {
    let _ = harness.changes.send(());
    drained += 1;
    tokio::time::sleep(Duration::from_millis(10)).await;
  }

  // 送信が詰まっている間に停止する。
  let _ = stop.send(true);

  let mut ended = false;
  for _ in 0..50 {
    tokio::time::sleep(Duration::from_millis(100)).await;
    if harness.change_receiver_count() == 0 {
      ended = true;
      break;
    }
  }
  drop(stream);
  assert!(ended, "送信の待機中でも停止通知で WatchState の送信タスクが終了し購読が解除されます");
}

#[tokio::test]
async fn watch_state_resends_the_current_state_when_the_deadline_elapses_without_changes() {
  // 状態が変わらなくても、送信から一定時間が経過すると同じストリームへ次の状態が届く。
  // 変化通知だけで送る実装では、期限到達の再配信を観測できないので失敗する。
  let harness = seeded_harness();
  let server = start_server(&harness).await;
  let mut client = client(server.address).await;

  let mut stream =
    client.watch_state(WatchStateRequest::default()).await.expect("状態ストリーミングへ接続できます").into_inner();
  let first = timeout(Duration::from_secs(5), stream.message())
    .await
    .expect("初回の全件は即時に届きます")
    .expect("ストリームから読めます")
    .expect("初回の状態があります");

  // 変化通知を送らずに、再配信の期限が来るのを待つ。期限の既定値より十分に長く待つ。
  let resent = timeout(Duration::from_secs(60), stream.message())
    .await
    .expect("期限到達で次の状態が届きます")
    .expect("ストリームから読めます")
    .expect("期限到達の再配信の状態があります");
  assert_eq!(resent.goals.len(), first.goals.len(), "状態が変わらなくても現在の全件を再配信します");
  assert_eq!(resent.goals[0].goal_id, "g1");

  server.stop().await;
}

#[tokio::test]
async fn watch_state_sends_added_server_metadata_after_a_config_change() {
  // サーバーの表示情報だけを設定で変えたとき、同じストリームの第2メッセージの servers が
  // 新しい内容になることを観測する。起動時にキャプチャした servers を返し続ける実装や、
  // 変化指紋が servers を見ない実装では失敗する。
  let harness = seeded_harness();
  let server = start_server(&harness).await;
  let mut client = client(server.address).await;

  let mut stream =
    client.watch_state(WatchStateRequest::default()).await.expect("状態ストリーミングへ接続できます").into_inner();
  let first = timeout(Duration::from_secs(5), stream.message())
    .await
    .expect("初回の全件は即時に届きます")
    .expect("ストリームから読めます")
    .expect("初回の状態があります");
  assert_eq!(first.servers.len(), 1, "接続時は設定の1サーバーを返します");
  assert_eq!(first.servers[0].name, "j5ik2o-mac-mini");

  harness.rewrite_servers(|servers| {
    servers["mac-mini"] = json!({ "name": "j5ik2o-mac-mini-renamed", "kind": "Mac mini", "concurrency": 8 });
  });
  let mut poller = Poller::new(
    harness.config_path().to_path_buf(),
    harness.activity.clone(),
    harness.store.clone(),
    harness.changes.clone(),
    harness.registry.clone(),
  );
  poller.read_cycle_once().await.expect("サーバー情報を変えるサイクルを実行できます");

  let second = timeout(Duration::from_secs(5), stream.message())
    .await
    .expect("サーバー情報が変われば新しい状態が届きます")
    .expect("ストリームから読めます")
    .expect("変化後の状態があります");
  assert_eq!(second.servers[0].name, "j5ik2o-mac-mini-renamed", "変化通知後の servers は新しい設定の表示名を返します");

  poller.shutdown().await;
  server.stop().await;
}

/// running なタスクを持つ mock の状態。run 自体は保存場所（`meta.json` と本体ログ）から読む。
fn running_task_state(started_at: &str) -> serde_json::Value {
  json!({
    "tasks": [ { "name": "implement", "status": "running", "runSlug": "run-1", "startedAt": started_at } ]
  })
}

#[tokio::test]
async fn watch_state_reassembles_and_returns_the_new_run_log_silent() {
  // 同じ WatchState ストリームを開いたまま、run の最終ログ（本体ログの更新時刻）を閾値外へ変えて
  // poller を1サイクル回す。変化通知後に再 assemble した状態が新しい無音を返す。
  // 通知時に以前の assemble 結果を再利用する実装では、古い無音のままになる。
  let recent = Utc::now() - chrono::Duration::minutes(5);
  let stale = Utc::now() - chrono::Duration::minutes(300);
  let harness = GrpcHarness::builder()
    .single_project(project("takt-dash", project_dir()), server_meta(), running_task_state(&stale.to_rfc3339()))
    .build();
  let fixture = RunFixture::new(harness.project_dir());
  fixture.write_tasks(&[RunTaskLine { run_slug: Some("run-1"), source_run_slug: None }]);
  fixture.write_meta("run-1", &running_meta("implement", 1, "development-core", &stale.to_rfc3339()));
  fixture.append_records("run-1", &[workflow_start_record("development-core")]);
  let snapshot = ProjectSnapshot {
    goals: vec![],
    tasks: vec![],
    inquiries: vec![],
    runs: vec![run("run-1", "implement", recent)],
    notifications: vec![],
    proposals: vec![],
    ..ProjectSnapshot::empty()
  };
  harness.store.record_success("takt-dash", snapshot, Utc::now());

  let server = start_server(&harness).await;
  let mut client = client(server.address).await;
  let mut stream =
    client.watch_state(WatchStateRequest::default()).await.expect("状態ストリーミングへ接続できます").into_inner();

  let first = timeout(Duration::from_secs(5), stream.message())
    .await
    .expect("初回の全件は即時に届きます")
    .expect("ストリームから読めます")
    .expect("初回の状態があります");
  assert_eq!(first.runs.len(), 1);
  assert!(!first.runs[0].log_silent, "5分前なら10分の閾値の内側で無音ではありません");

  // 同じ run の本体ログの更新時刻を閾値外へ変え、同じストリームを開いたまま poller
  // を1サイクル回す。
  fixture.set_body_log_modified("run-1", stale);
  let mut poller = Poller::new(
    harness.config_path().to_path_buf(),
    harness.activity.clone(),
    harness.store.clone(),
    harness.changes.clone(),
    harness.registry.clone(),
  );
  poller.read_cycle_once().await.expect("無音が閾値を跨いだサイクルを実行できます");

  let second = timeout(Duration::from_secs(5), stream.message())
    .await
    .expect("変化通知後の状態が届きます")
    .expect("ストリームから読めます")
    .expect("変化後の状態があります");
  assert_eq!(second.runs.len(), 1);
  assert!(second.runs[0].log_silent, "再 assemble した状態は新しい無音を返します");

  poller.shutdown().await;
  server.stop().await;
}

#[tokio::test]
async fn watch_state_sends_the_write_only_change_when_only_the_write_server_changes() {
  // 書き込み先（writeServer）だけが変わる設定変更でも、新しい状態が届くことを観測する。
  // 書き込み先はサーバーの「書き込み専用」の印を決めるため、表示情報やスナップショットが
  // 変わらなくても変化として扱わなければならない。
  let harness = seeded_harness();
  // 書き込み先の候補サーバーを、最初から設定へ登録しておく（表示情報と接続先）。
  // この時点では、どのプロジェクトもこのサーバーへ書き込まない。
  let config_path = harness.config_path().to_path_buf();
  let text = std::fs::read_to_string(&config_path).expect("設定を読めます");
  let mut config: serde_json::Value = serde_json::from_str(&text).expect("設定を解析できます");
  config["servers"]["write-only"] = json!({ "name": "書き込み専用サーバー", "kind": "Mac mini" });
  config["mcpServers"]["write-only"] = config["mcpServers"]["mac-mini"].clone();
  std::fs::write(&config_path, config.to_string()).expect("設定ファイルを書けます");
  let mut poller = Poller::new(
    harness.config_path().to_path_buf(),
    harness.activity.clone(),
    harness.store.clone(),
    harness.changes.clone(),
    harness.registry.clone(),
  );
  poller.read_cycle_once().await.expect("候補サーバーを登録するサイクルを実行できます");

  let server = start_server(&harness).await;
  let mut client = client(server.address).await;
  let mut stream =
    client.watch_state(WatchStateRequest::default()).await.expect("状態ストリーミングへ接続できます").into_inner();
  let first = timeout(Duration::from_secs(5), stream.message())
    .await
    .expect("初回の全件は即時に届きます")
    .expect("ストリームから読めます")
    .expect("初回の状態があります");
  let write_only_of = |state: &takt_dash_backend::takt_dash::v1::DashboardState| {
    state.servers.iter().find(|server| server.server_id == "write-only").map(|server| server.write_only)
  };
  assert_eq!(write_only_of(&first), Some(false), "未使用の登録は書き込み専用ではありません");

  // writeServer だけを変える。サーバーの表示情報もスナップショットも変わらない。
  let text = std::fs::read_to_string(&config_path).expect("設定を読めます");
  let mut config: serde_json::Value = serde_json::from_str(&text).expect("設定を解析できます");
  config["projects"][0]["writeServer"] = json!("write-only");
  std::fs::write(&config_path, config.to_string()).expect("設定ファイルを書けます");
  poller.read_cycle_once().await.expect("writeServer を変えるサイクルを実行できます");

  let second = timeout(Duration::from_secs(5), stream.message())
    .await
    .expect("writeServer の変化だけでも新しい状態が届きます")
    .expect("ストリームから読めます")
    .expect("変化後の状態があります");
  assert_eq!(write_only_of(&second), Some(true), "書き込み先として使われ始めたサーバーは書き込み専用になります");

  poller.shutdown().await;
  server.stop().await;
}

// ===== issue #40 の PR 1b：画面が更新間隔を求める接続 =====
// 設計の D4・D6・D7、E11・E12・E21・E22・E25・E26・E29。
//
// どれも `service.watch_state` を同じプロセスで呼び（実ソケットと h2 の窓を通らない）、止めた時計
// （`start_paused`）で間隔と寿命を確かめる。止めた時計では、組み立て（`spawn_blocking`）に
// かかる時間は 0 で、組み立てを止めている間は時計が勝手に進まないので、`advance` で進める。
// 登録の有無は、登録簿の公開の口（`effective` と、古い試行の `acquire` が断られるか）だけで見る。

mod demand {
  use std::{
    sync::{
      atomic::{AtomicUsize, Ordering},
      mpsc, Arc, Mutex,
    },
    time::Duration,
  };

  use takt_dash_backend::{
    grpc::{RunsAssembler, ServiceDeps, TaktDashServiceImpl},
    refresh::{Attempt, RefreshDemand, ScreenId},
    takt_dash::v1::{DashboardState, WatchStateRequest},
  };
  use tokio::sync::watch;
  use tokio_stream::{wrappers::ReceiverStream, StreamExt};

  use super::grpc_harness::GrpcHarness;

  pub const SCREEN_A: &str = "0123456789abcdef0123456789abcdef";
  pub const SCREEN_B: &str = "fedcba9876543210fedcba9876543210";
  pub const CONFIG_30S: Duration = Duration::from_secs(30);

  pub type StateStream = ReceiverStream<Result<DashboardState, tonic::Status>>;

  /// 登録簿を共有するサービスと、停止の合図の送り手。
  pub struct DemandService {
    pub service: Arc<TaktDashServiceImpl>,
    pub demand:  RefreshDemand,
    pub stop:    watch::Sender<bool>,
  }

  pub fn service(harness: &GrpcHarness, assembler: Option<RunsAssembler>) -> DemandService {
    let demand = RefreshDemand::new();
    service_with(harness, demand, assembler)
  }

  pub fn service_with(harness: &GrpcHarness, demand: RefreshDemand, assembler: Option<RunsAssembler>) -> DemandService {
    let (stop, stop_rx) = watch::channel(false);
    let conversation = Arc::new(takt_dash_backend::conversation::ConversationReader::new(
      takt_dash_backend::conversation::ConversationPaths::from_home(harness.home()),
    ));
    let service = TaktDashServiceImpl::new(ServiceDeps {
      store: harness.store.clone(),
      activity: harness.activity.clone(),
      config_path: harness.config_path().to_path_buf(),
      conversation,
      changes: harness.changes.clone(),
      shutdown: stop_rx,
      registry: harness.registry.clone(),
      refresh_demand: demand.clone(),
    });
    let service = match assembler {
      | Some(assembler) => service.with_state_assembler(assembler),
      | None => service,
    };
    DemandService { service: Arc::new(service), demand, stop }
  }

  pub fn request(rate_ms: i32, screen: &str, attempt: u64) -> WatchStateRequest {
    WatchStateRequest { refresh_rate: rate_ms, screen: screen.to_owned(), attempt }
  }

  /// 次の状態を受ける。止めた時計では、次の送信の期限まで時計が進む。
  pub async fn next_state(stream: &mut StateStream) -> DashboardState {
    tokio::time::timeout(Duration::from_secs(120), stream.next())
      .await
      .expect("次の状態が届きます")
      .expect("ストリームは続いています")
      .expect("状態です")
  }

  /// ストリームが、状態を送らずに終わる。
  pub async fn assert_ends(stream: &mut StateStream, why: &str) {
    let next = tokio::time::timeout(Duration::from_secs(120), stream.next()).await.expect("ストリームは終わります");
    assert!(next.is_none(), "{why}: {next:?}");
  }

  /// その画面に `attempt` より大きい試行が登録されているか。古い番号の `acquire` が
  /// 断られるかで見る。断られなければ登録してしまうので、すぐ落とす。
  pub fn has_attempt_above(demand: &RefreshDemand, screen: &str, attempt: u64) -> bool {
    let result = demand.acquire(
      ScreenId::try_from(screen).expect("画面の識別子です"),
      Attempt::try_from(attempt).expect("試行番号です"),
      Duration::from_secs(10),
      tokio::time::Instant::now(),
    );
    match result {
      | Err(_) => true,
      | Ok(guard) => {
        drop(guard);
        false
      },
    }
  }

  /// 呼ばれた回数を数えるだけの組み立ての関数。runs は空で返す。
  pub fn counting_assembler() -> (RunsAssembler, Arc<AtomicUsize>) {
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let assembler: RunsAssembler = Arc::new(move |_views, _store, _now| {
      counter.fetch_add(1, Ordering::SeqCst);
      Vec::new()
    });
    (assembler, calls)
  }

  /// 指定した回（1 始まり）の組み立てだけを、`release` まで止める組み立ての関数（設計の
  /// `with_state_assembler`）。runs は空で返す（この試験は runs を見ない）。
  pub struct AssemblyGate {
    pub assembler: RunsAssembler,
    pub calls:     Arc<AtomicUsize>,
    call:          usize,
    entered:       tokio::sync::mpsc::UnboundedReceiver<usize>,
    release:       mpsc::Sender<()>,
  }

  impl AssemblyGate {
    pub fn holding(call: usize) -> Self {
      let calls = Arc::new(AtomicUsize::new(0));
      let (entered_tx, entered) = tokio::sync::mpsc::unbounded_channel();
      let (release, release_rx) = mpsc::channel::<()>();
      let release_rx = Mutex::new(release_rx);
      let counter = calls.clone();
      let assembler: RunsAssembler = Arc::new(move |_views, _store, _now| {
        let n = counter.fetch_add(1, Ordering::SeqCst) + 1;
        if n == call {
          let _ = entered_tx.send(n);
          let _ = release_rx.lock().expect("門の鍵を取れます").recv();
        }
        Vec::new()
      });
      AssemblyGate { assembler, calls, call, entered, release }
    }

    /// 止める回の組み立てが始まるまで待つ。止めた時計で 120 秒のうちに始まらなければ、
    /// 待っていた回の番号を示して落ちる（組み立てが呼ばれなくなる回帰で、テストを終わらせる）。
    pub async fn wait_entered(&mut self) {
      match tokio::time::timeout(Duration::from_secs(120), self.entered.recv()).await {
        | Ok(Some(_)) => {},
        | Ok(None) => panic!("{} 回目の組み立ての通知の送り手が閉じました", self.call),
        | Err(_) => panic!(
          "{} 回目の組み立てが 120 秒のうちに始まりません（呼ばれた回数は {}）",
          self.call,
          self.calls.load(Ordering::SeqCst)
        ),
      }
    }

    pub fn release(&self) {
      self.release.send(()).expect("止めた組み立てを再開できます");
    }
  }
}

use demand::*;
use takt_dash_backend::{
  refresh::{Attempt, RefreshDemand, ScreenId},
  takt_dash::v1::{takt_dash_service_server::TaktDashService, RefreshRate},
};

const ONE_SECOND: i32 = RefreshRate::OneSecond as i32;
const TWO_SECONDS: i32 = RefreshRate::TwoSeconds as i32;
const TEN_SECONDS: i32 = RefreshRate::TenSeconds as i32;

async fn open(service: &DemandService, request: WatchStateRequest) -> StateStream {
  service.service.watch_state(Request::new(request)).await.expect("購読を開始できます").into_inner()
}

fn rewrite_config_json(harness: &GrpcHarness, mutate: impl FnOnce(&mut serde_json::Value)) {
  let text = std::fs::read_to_string(harness.config_path()).expect("設定を読めます");
  let mut value: serde_json::Value = serde_json::from_str(&text).expect("設定を解析できます");
  mutate(&mut value);
  std::fs::write(harness.config_path(), value.to_string()).expect("設定ファイルを書けます");
}

#[tokio::test(start_paused = true)]
async fn a_one_second_demand_sends_every_second_without_changes_and_reports_applied_1000() {
  // E11：変化がなくても 1 秒ごとに送られ、applied = 1000。初期状態にも入る。
  let harness = seeded_harness();
  let service = demand::service(&harness, None);
  let start = tokio::time::Instant::now();
  let mut stream = open(&service, request(ONE_SECOND, SCREEN_A, 1)).await;

  let initial = next_state(&mut stream).await;
  assert_eq!(start.elapsed(), Duration::ZERO, "初期状態はすぐ送ります");
  assert_eq!(initial.applied_refresh_interval_ms, 1000, "初期状態にも applied が入ります");
  assert_eq!(initial.goals.len(), 1, "初期状態は現在の全件です");

  for n in 1..=5u64 {
    let state = next_state(&mut stream).await;
    assert_eq!(start.elapsed(), Duration::from_secs(n), "前の送信から applied（1 秒）ごとに送ります");
    assert_eq!(state.applied_refresh_interval_ms, 1000);
    assert_eq!(state.goals[0].goal_id, "g1", "変化がなくても現在の全件を送ります");
  }
  assert_eq!(service.demand.effective(CONFIG_30S, tokio::time::Instant::now()), Duration::from_secs(1));
  drop(stream);
}

#[tokio::test(start_paused = true)]
async fn changes_within_an_interval_are_merged_into_one_send_of_the_latest_state_at_the_deadline() {
  // 不変条件 4：要求のある接続は、その間隔に 1 回までしか送らない。
  // 変化は合流させ、最後の状態を送る。
  let harness = seeded_harness();
  let service = demand::service(&harness, None);
  let start = tokio::time::Instant::now();
  let mut stream = open(&service, request(TWO_SECONDS, SCREEN_A, 1)).await;
  let initial = next_state(&mut stream).await;
  assert_eq!(initial.applied_refresh_interval_ms, 2000);

  // 2 秒の間隔の中で、状態を 3 回変えて 3 回通知する。最後は g4。
  for (offset_ms, goal_id) in [(100u64, "g2"), (700, "g3"), (1500, "g4")] {
    tokio::time::sleep_until(start + Duration::from_millis(offset_ms)).await;
    let snapshot = ProjectSnapshot {
      goals: vec![goal(goal_id, GoalStatus::Created, ExecutionStatus::Active)],
      ..ProjectSnapshot::empty()
    };
    harness.store.record_success("takt-dash", snapshot, time("2026-11-13T12:00:00Z"));
    let _ = harness.changes.send(());
  }
  let early = tokio::time::timeout_at(start + Duration::from_millis(1990), stream.next()).await;
  assert!(early.is_err(), "変化を受けても、間隔の期限より前には送りません: {early:?}");

  let merged = next_state(&mut stream).await;
  assert_eq!(start.elapsed(), Duration::from_secs(2), "期限に 1 回だけ送ります");
  let goal_ids: Vec<&str> = merged.goals.iter().map(|goal| goal.goal_id.as_str()).collect();
  assert_eq!(goal_ids, vec!["g4"], "合流させた変化のうち最後の状態を送ります");

  let next = next_state(&mut stream).await;
  assert_eq!(start.elapsed(), Duration::from_secs(4), "合流した変化のために余分に送りません");
  assert_eq!(next.applied_refresh_interval_ms, 2000);
}

#[tokio::test(start_paused = true)]
async fn a_connection_without_demand_keeps_todays_behaviour_and_does_not_touch_the_registry() {
  // E12・不変条件 5：要求なし（WatchStateRequest::default()）は今のまま。変化ですぐ送り、変化が
  // なくても 15 秒で再送し、applied は 0。登録簿に触れない。
  let harness = seeded_harness();
  let service = demand::service(&harness, None);
  let start = tokio::time::Instant::now();
  let mut stream = open(&service, WatchStateRequest::default()).await;
  let initial = next_state(&mut stream).await;
  assert_eq!(initial.applied_refresh_interval_ms, 0);
  assert_eq!(service.demand.effective(CONFIG_30S, tokio::time::Instant::now()), CONFIG_30S, "登録簿に触れません");

  tokio::time::sleep_until(start + Duration::from_secs(3)).await;
  let _ = harness.changes.send(());
  let changed = next_state(&mut stream).await;
  assert_eq!(start.elapsed(), Duration::from_secs(3), "変化を受けたらすぐ送ります");
  assert_eq!(changed.applied_refresh_interval_ms, 0);

  let resent = next_state(&mut stream).await;
  assert_eq!(start.elapsed(), Duration::from_secs(15), "変化がなくても 15 秒で再送します");
  assert_eq!(resent.applied_refresh_interval_ms, 0, "15 秒の再送は applied に出しません");
  assert_eq!(service.demand.effective(CONFIG_30S, tokio::time::Instant::now()), CONFIG_30S);
}

#[tokio::test(start_paused = true)]
async fn a_demand_with_rate_zero_ignores_the_screen_and_attempt_fields() {
  // refresh_rate が 0 なら今の処理のまま（D4）。
  // screen・attempt は見ないので、形が違っても断らない。
  let harness = seeded_harness();
  let service = demand::service(&harness, None);
  let mut stream = open(&service, request(0, "not-a-screen", 0)).await;
  let initial = next_state(&mut stream).await;
  assert_eq!(initial.applied_refresh_interval_ms, 0);
  assert_eq!(service.demand.effective(CONFIG_30S, tokio::time::Instant::now()), CONFIG_30S);
}

#[tokio::test]
async fn invalid_demands_are_rejected_with_invalid_argument() {
  // 壊しうる入力：未知の refresh_rate、要求ありで不正な screen・0 の attempt は INVALID_ARGUMENT。
  let harness = seeded_harness();
  let service = demand::service(&harness, None);
  let cases = [
    request(1500, SCREEN_A, 1),
    request(-1, SCREEN_A, 1),
    request(15000, SCREEN_A, 1),
    request(i32::MAX, SCREEN_A, 1),
    request(ONE_SECOND, "", 1),
    request(ONE_SECOND, "0123456789abcdef0123456789abcde", 1),
    request(ONE_SECOND, "0123456789ABCDEF0123456789ABCDEF", 1),
    request(ONE_SECOND, "0123456789abcdef0123456789abcdeg", 1),
    request(ONE_SECOND, SCREEN_A, 0),
    request(TEN_SECONDS, SCREEN_B, 0),
  ];
  for case in cases {
    let result = timeout(Duration::from_secs(5), service.service.watch_state(Request::new(case.clone())))
      .await
      .expect("検証はすぐ返ります");
    let status = result.err().unwrap_or_else(|| panic!("{case:?} は断ります"));
    assert_eq!(status.code(), tonic::Code::InvalidArgument, "{case:?}: {status:?}");
  }
  assert_eq!(service.demand.effective(CONFIG_30S, tokio::time::Instant::now()), CONFIG_30S);
  assert_eq!(harness.change_receiver_count(), 0, "断った要求は購読を残しません");
}

#[tokio::test]
async fn unary_responses_report_applied_zero_even_while_a_demand_is_live() {
  // D4：assemble_state_for は applied に 0 を入れる。unary の応答は、要求があっても 0。
  use takt_dash_backend::takt_dash::v1::{GetOverviewRequest, GetPendingDecisionsRequest};
  let harness = seeded_harness();
  let service = demand::service(&harness, None);
  let mut stream = open(&service, request(ONE_SECOND, SCREEN_A, 1)).await;
  let _initial = next_state(&mut stream).await;
  let overview = service.service.get_overview(Request::new(GetOverviewRequest {})).await.expect("概要を読めます");
  assert_eq!(overview.into_inner().applied_refresh_interval_ms, 0);
  let pending = service
    .service
    .get_pending_decisions(Request::new(GetPendingDecisionsRequest {}))
    .await
    .expect("判断待ちを読めます")
    .into_inner();
  assert_eq!(pending.state.expect("状態があります").applied_refresh_interval_ms, 0);
}

#[tokio::test(start_paused = true)]
async fn applied_follows_min_read_interval_from_the_config_and_its_changes() {
  // E21：minReadIntervalMs = 3000 の設定で、1 秒を要求した接続の各状態の applied = 3000、
  // 連続する送信の間隔は 3 秒（止めた時計では組み立てが 0 秒なので 3 秒ちょうど）。設定を書き換えて
  // 次の周期の後、最初の送信から applied と間隔が新しい値に変わる（D6）。
  // 周期が子プロセスの読み（期限つき）を待たないよう、プロジェクトは空にする。
  let harness = seeded_harness();
  rewrite_config_json(&harness, |value| {
    value["projects"] = serde_json::json!([]);
    value["minReadIntervalMs"] = serde_json::json!(3000);
  });
  let demand = RefreshDemand::new();
  let mut poller = Poller::new(
    harness.config_path().to_path_buf(),
    harness.activity.clone(),
    harness.store.clone(),
    harness.changes.clone(),
    harness.registry.clone(),
  )
  .with_refresh_demand(demand.clone());
  poller.read_cycle_once().await.expect("下限を読む周期を実行できます");

  let service = demand::service_with(&harness, demand, None);
  let start = tokio::time::Instant::now();
  let mut stream = open(&service, request(ONE_SECOND, SCREEN_A, 1)).await;
  let initial = next_state(&mut stream).await;
  assert_eq!(initial.applied_refresh_interval_ms, 3000, "applied は max(要求, minReadIntervalMs)");
  for n in 1..=2u64 {
    let state = next_state(&mut stream).await;
    assert_eq!(start.elapsed(), Duration::from_secs(3 * n), "送信の間隔は下限の 3 秒");
    assert_eq!(state.applied_refresh_interval_ms, 3000);
  }
  assert_eq!(service.demand.effective(CONFIG_30S, tokio::time::Instant::now()), Duration::from_secs(3));

  // 6 秒の送信の直後に下限を 5 秒へ変え、周期を回す。次の送信（9 秒。期限は前の applied で
  // 決めたもの）から applied は 5000 になり、その次は 5 秒後（14 秒）。
  rewrite_config_json(&harness, |value| value["minReadIntervalMs"] = serde_json::json!(5000));
  poller.read_cycle_once().await.expect("下限を変える周期を実行できます");
  let changed = next_state(&mut stream).await;
  assert_eq!(start.elapsed(), Duration::from_secs(9));
  assert_eq!(changed.applied_refresh_interval_ms, 5000, "下限を変えたら、次の送信から新しい値です");
  let after = next_state(&mut stream).await;
  assert_eq!(start.elapsed(), Duration::from_secs(14), "間隔も新しい下限に変わります");
  assert_eq!(after.applied_refresh_interval_ms, 5000);
  assert_eq!(service.demand.effective(CONFIG_30S, tokio::time::Instant::now()), Duration::from_secs(5));
  poller.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn an_unread_stream_expires_after_fifteen_seconds_and_releases_the_demand() {
  // E22 (1)：要求ありの接続でストリームを読まずに持ち続けると、列 1 件が埋まって送信が待ちに入り、
  // 15 秒（1 秒の要求）の後にストリームが終わり、登録が外れる。列が深いと送信が完了して寿命が
  // 延び続けるので、外れない。
  let harness = seeded_harness();
  let service = demand::service(&harness, None);
  let start = tokio::time::Instant::now();
  let mut stream = open(&service, request(ONE_SECOND, SCREEN_A, 2)).await;

  tokio::time::sleep_until(start + Duration::from_millis(14_500)).await;
  assert!(has_attempt_above(&service.demand, SCREEN_A, 1), "寿命の中は登録が残ります");
  assert_eq!(service.demand.effective(CONFIG_30S, tokio::time::Instant::now()), Duration::from_secs(1));

  tokio::time::sleep_until(start + Duration::from_millis(15_500)).await;
  assert!(!has_attempt_above(&service.demand, SCREEN_A, 1), "寿命が切れたら登録が外れます");
  assert_eq!(service.demand.effective(CONFIG_30S, tokio::time::Instant::now()), CONFIG_30S);
  assert_eq!(harness.change_receiver_count(), 0, "送信タスクも閉じて購読を外します");

  let initial = next_state(&mut stream).await;
  assert_eq!(initial.applied_refresh_interval_ms, 1000, "列に入っていたのは初期状態だけです");
  assert_ends(&mut stream, "寿命切れでストリームは終わります").await;
}

#[tokio::test(start_paused = true)]
async fn a_periodic_assembly_longer_than_the_ttl_does_not_send_with_the_expired_demand() {
  // E22 (2)・Quint の noSendAfterExpiry：定期の組み立てを止めて寿命を越えるまで時刻を進めると、
  // 組み立ての後に送らずにストリームが終わり、登録が外れ、effective は intervalSeconds に戻る。
  //
  // 組み立ての後の確かめ（D7 の 1）を抜いても、送信の select! の寿命の分岐（D7 の 2）が乱数で先に
  // 選ばれれば送らずに済んでしまう。1 回では確かめを抜いた誤りを見逃しうるので、16 回繰り返す。
  let harness = seeded_harness();
  for round in 0..16u64 {
    let mut gate = AssemblyGate::holding(2);
    let service = demand::service(&harness, Some(gate.assembler.clone()));
    let start = tokio::time::Instant::now();
    let mut stream = open(&service, request(ONE_SECOND, SCREEN_A, 2)).await;
    let initial = next_state(&mut stream).await;
    assert_eq!(initial.applied_refresh_interval_ms, 1000);

    // 1 秒の期限で 2 回目の組み立てが始まり、止まる。その間に寿命（15 秒）を越える。
    gate.wait_entered().await;
    assert_eq!(start.elapsed(), Duration::from_secs(1));
    tokio::time::advance(Duration::from_secs(16)).await;
    assert_eq!(
      service.demand.effective(CONFIG_30S, tokio::time::Instant::now()),
      CONFIG_30S,
      "期限を過ぎた要求は poller が数えません"
    );
    gate.release();

    assert_ends(&mut stream, &format!("{round} 回目：期限を過ぎた要求で applied を付けて送らず、ストリームを閉じます"))
      .await;
    assert!(!has_attempt_above(&service.demand, SCREEN_A, 1), "登録が外れます");
    assert_eq!(service.demand.effective(CONFIG_30S, tokio::time::Instant::now()), CONFIG_30S);
    assert_eq!(gate.calls.load(std::sync::atomic::Ordering::SeqCst), 2, "閉じた後に組み立て直しません");
  }
}

#[tokio::test(start_paused = true)]
async fn a_newer_attempt_during_a_periodic_assembly_closes_the_old_stream_without_sending() {
  // D7 の 1：組み立ての後に、寿命だけでなく置き換えも確かめる。古い接続の定期の組み立てを止めて
  // いる間に同じ画面の新しい試行が登録されたら、古い接続は組み立ての後に送らずに終わる。
  // 送信の select! の置き換えの分岐（D7 の 2）が乱数で先に選ばれると確かめを抜いた誤りを
  // 見逃しうるので、16 回繰り返す。
  let harness = seeded_harness();
  for round in 0..16u64 {
    let mut gate = AssemblyGate::holding(2);
    let service = demand::service(&harness, Some(gate.assembler.clone()));
    let mut old = open(&service, request(ONE_SECOND, SCREEN_A, 1)).await;
    let _ = next_state(&mut old).await;
    gate.wait_entered().await;

    let mut new = open(&service, request(TWO_SECONDS, SCREEN_A, 2)).await;
    let first = next_state(&mut new).await;
    assert_eq!(first.applied_refresh_interval_ms, 2000);
    gate.release();

    assert_ends(&mut old, &format!("{round} 回目：置き換えられた古い接続は、組み立ての後に送らずに終わります")).await;
    assert!(has_attempt_above(&service.demand, SCREEN_A, 1), "新しい試行の登録は残ります");
    assert_eq!(service.demand.effective(CONFIG_30S, tokio::time::Instant::now()), Duration::from_secs(2));
  }
}

/// 時計だけを `by` 進め、ほかのタスクへまだ順番を回さない。`tokio::time::advance` の await は
/// 時計を進めた直後に譲るので、その前の 1 回だけ poll する。残りの譲りは呼び手が await する。
async fn advance_clock_only(by: Duration) -> impl std::future::Future<Output = ()> {
  use std::future::Future;
  let mut advance = Box::pin(tokio::time::advance(by));
  std::future::poll_fn(|cx| {
    let _ = advance.as_mut().poll(cx);
    std::task::Poll::Ready(())
  })
  .await;
  advance
}

/// 読まずに開いた要求ありの接続を、初期状態で列（容量 1）を埋めたまま、1 秒目の定期送信が
/// 空きを待つ所まで進める。
async fn open_and_block_the_first_periodic_send(
  service: &DemandService,
  calls: &AtomicUsize,
  attempt: u64,
) -> StateStream {
  let start = tokio::time::Instant::now();
  let stream = open(service, request(ONE_SECOND, SCREEN_A, attempt)).await;
  tokio::time::sleep_until(start + Duration::from_millis(1_500)).await;
  assert_eq!(calls.load(Ordering::SeqCst), 2, "1 秒目の組み立てが済み、送信が空きを待っています");
  stream
}

#[tokio::test(start_paused = true)]
async fn a_send_waiting_for_room_does_not_deliver_when_room_appears_only_after_the_demand_expired() {
  // D7 の 2（#465 のレビュー）：列が満杯で送信が空きを待つ間に寿命が切れ、そのあとで受け手が
  // 列を空けても、期限切れの接続へ新しい状態を送らない。空きを取った後に寿命を確かめ直す。
  //
  // 時計を寿命の後へ進め、送信タスクに順番を回す前に列を空ける。送信タスクの次の 1 回の
  // poll には、空きと期限切れが同時に見える。select! の選び方に結果を任せないよう 64 回繰り返す。
  let harness = seeded_harness();
  for round in 0..64u64 {
    let (assembler, calls) = counting_assembler();
    let service = demand::service(&harness, Some(assembler));
    let start = tokio::time::Instant::now();
    let mut stream = open_and_block_the_first_periodic_send(&service, &calls, 2).await;
    tokio::time::sleep_until(start + Duration::from_millis(14_500)).await;
    assert!(has_attempt_above(&service.demand, SCREEN_A, 1), "{round} 回目：寿命の中は登録が残ります");

    let rest = advance_clock_only(Duration::from_secs(1)).await;
    assert!(tokio::time::Instant::now() > start + Duration::from_secs(15), "時計は寿命（15 秒）の後です");
    let initial = stream.as_mut().try_recv().expect("列にあるのは初期状態です").expect("状態です");
    assert_eq!(initial.applied_refresh_interval_ms, 1000);
    rest.await;

    assert_ends(&mut stream, &format!("{round} 回目：寿命の後にできた空きへ、期限切れの接続の状態を送りません")).await;
    assert!(!has_attempt_above(&service.demand, SCREEN_A, 1), "登録が外れます");
    assert_eq!(service.demand.effective(CONFIG_30S, tokio::time::Instant::now()), CONFIG_30S);
  }
}

#[tokio::test(start_paused = true)]
async fn a_send_waiting_for_room_does_not_deliver_when_room_appears_only_after_a_newer_attempt() {
  // D7 の 2（#465 のレビュー）：列が満杯で送信が空きを待つ間に同じ画面の新しい試行が登録され、
  // そのあとで受け手が列を空けても、置き換えられた接続へ新しい状態を送らない。
  //
  // 新しい試行は登録簿へ直に登録し（`open` の await を挟まない）、送信タスクに順番を回す前に
  // 列を空ける。置き換えの分岐はすぐ選べる状態なので、select! の選び方に結果を任せないよう
  // 64 回繰り返す。
  let harness = seeded_harness();
  for round in 0..64u64 {
    let (assembler, calls) = counting_assembler();
    let service = demand::service(&harness, Some(assembler));
    let mut old = open_and_block_the_first_periodic_send(&service, &calls, 1).await;

    let newer = service
      .demand
      .acquire(
        ScreenId::try_from(SCREEN_A).expect("画面の識別子です"),
        Attempt::try_from(2).expect("試行番号です"),
        Duration::from_secs(2),
        tokio::time::Instant::now(),
      )
      .expect("新しい試行は登録できます");
    let initial = old.as_mut().try_recv().expect("列にあるのは初期状態です").expect("状態です");
    assert_eq!(initial.applied_refresh_interval_ms, 1000);

    assert_ends(&mut old, &format!("{round} 回目：置き換えの後にできた空きへ、古い接続の状態を送りません")).await;
    assert!(has_attempt_above(&service.demand, SCREEN_A, 1), "新しい試行の登録は残ります");
    assert_eq!(service.demand.effective(CONFIG_30S, tokio::time::Instant::now()), Duration::from_secs(2));
    drop(newer);
  }
}

#[tokio::test(start_paused = true)]
async fn a_send_waiting_for_room_reports_and_schedules_the_min_read_raised_while_it_waited() {
  // D6・決め 8（#465 のレビュー）：列が満杯で送信が空きを待つ間に poller が下限を上げたら、
  // 空きができて送る状態の applied は新しい下限で、次の送信もその間隔の後に来る。
  // applied は枠を取った後に計算する（送る値・次の間隔・寿命の延長が同じ下限から決まる）。
  //
  // 1 秒目の送信が空きを待つ間（1.5 秒）に、poller と同じ口（`set_min_read`）で下限を 3 秒へ上げ、
  // 列を空ける。送信タスクの select! で選べるのは空きの分岐だけなので、選び方の乱数に頼らない。
  let harness = seeded_harness();
  let (assembler, calls) = counting_assembler();
  let service = demand::service(&harness, Some(assembler));
  let start = tokio::time::Instant::now();
  let mut stream = open_and_block_the_first_periodic_send(&service, &calls, 1).await;

  service.demand.set_min_read(Duration::from_secs(3));
  let initial = stream.as_mut().try_recv().expect("列にあるのは初期状態です").expect("状態です");
  assert_eq!(initial.applied_refresh_interval_ms, 1000, "初期状態は下限を上げる前の値です");

  let waited = next_state(&mut stream).await;
  let sent_at = start.elapsed();
  assert_eq!(sent_at, Duration::from_millis(1_500), "空きを待っていた送信は、空いたときに届きます");
  assert_eq!(
    waited.applied_refresh_interval_ms, 3000,
    "空きを待つ間に上げた下限は、その後の最初の送信の applied に出ます（D6）"
  );
  let next = next_state(&mut stream).await;
  assert_eq!(
    start.elapsed() - sent_at,
    Duration::from_secs(3),
    "次の送信は新しい下限（3 秒）の後です。前の下限（1 秒）で予定しません"
  );
  assert_eq!(next.applied_refresh_interval_ms, 3000);
  assert_eq!(calls.load(Ordering::SeqCst), 3, "3 秒の間に組み立て直しません");
}

#[tokio::test(start_paused = true)]
async fn each_of_the_four_rates_is_accepted_and_reported_as_applied() {
  // 受ける値（D5）：RefreshRate の 4 つは要求になり、applied はその値（下限 1000 ms
  // の既定のとき）。 送信の間隔もその値。
  let harness = seeded_harness();
  let service = demand::service(&harness, None);
  let screens = [
    "00000000000000000000000000000001",
    "00000000000000000000000000000002",
    "00000000000000000000000000000003",
    "00000000000000000000000000000004",
  ];
  let rates = [RefreshRate::OneSecond, RefreshRate::TwoSeconds, RefreshRate::FiveSeconds, RefreshRate::TenSeconds];
  for (rate, screen) in rates.into_iter().zip(screens) {
    let millis = rate as i32;
    let start = tokio::time::Instant::now();
    let mut stream = open(&service, request(millis, screen, 1)).await;
    let initial = next_state(&mut stream).await;
    assert_eq!(initial.applied_refresh_interval_ms, millis as u32, "{rate:?}");
    let next = next_state(&mut stream).await;
    assert_eq!(start.elapsed(), Duration::from_millis(millis as u64), "{rate:?} の間隔で送ります");
    assert_eq!(next.applied_refresh_interval_ms, millis as u32);
    drop(stream);
  }
}

#[tokio::test(start_paused = true)]
async fn a_slow_initial_assembly_never_expires_the_demand_before_the_first_send() {
  // E26・Quint の noExpiryBeforeFirstSend：初期の組み立てが寿命より長くても、最初の送信の前に寿命は
  // 切れず、送った後に登録される（acquire は初期送信の後）。
  let harness = seeded_harness();
  let mut gate = AssemblyGate::holding(1);
  let service = demand::service(&harness, Some(gate.assembler.clone()));
  let handler = {
    let service = service.service.clone();
    tokio::spawn(async move { service.watch_state(Request::new(request(ONE_SECOND, SCREEN_A, 3))).await })
  };

  gate.wait_entered().await;
  assert_eq!(
    service.demand.effective(CONFIG_30S, tokio::time::Instant::now()),
    CONFIG_30S,
    "初期状態を送る前は登録しません"
  );
  tokio::time::advance(Duration::from_secs(20)).await;
  gate.release();

  let mut stream = timeout(Duration::from_secs(5), handler)
    .await
    .expect("組み立てが終われば handler は返ります")
    .expect("handler のタスクは終わります")
    .expect("購読を開始できます")
    .into_inner();
  let initial = next_state(&mut stream).await;
  assert_eq!(initial.applied_refresh_interval_ms, 1000, "初期状態を送ります");
  assert!(has_attempt_above(&service.demand, SCREEN_A, 2), "送った後に登録されます");
  assert_eq!(service.demand.effective(CONFIG_30S, tokio::time::Instant::now()), Duration::from_secs(1));
  let next = next_state(&mut stream).await;
  assert_eq!(next.applied_refresh_interval_ms, 1000, "寿命は切れておらず、ストリームは続きます");
}

#[tokio::test(start_paused = true)]
async fn a_newer_attempt_ends_the_old_stream_and_an_older_attempt_is_aborted_by_the_handler() {
  // E25：同じ画面の次の試行が登録されたら、古いストリームが終わる（guard.superseded()）。古い試行が
  // 後から来たら、watch_state の呼び出しそのものが Err(ABORTED) を返し（handler は止まらない）、
  // 登録は新しいまま（3 回目の読みの B）。
  let harness = seeded_harness();
  let service = demand::service(&harness, None);
  let mut old = open(&service, request(TEN_SECONDS, SCREEN_A, 1)).await;
  let _ = next_state(&mut old).await;
  assert_eq!(service.demand.effective(CONFIG_30S, tokio::time::Instant::now()), Duration::from_secs(10));

  let start = tokio::time::Instant::now();
  let mut new = open(&service, request(TWO_SECONDS, SCREEN_A, 2)).await;
  let first = next_state(&mut new).await;
  assert_eq!(first.applied_refresh_interval_ms, 2000);
  assert_ends(&mut old, "置き換えられた古いストリームは終わります").await;
  assert_eq!(
    service.demand.effective(CONFIG_30S, tokio::time::Instant::now()),
    Duration::from_secs(2),
    "古い guard の解放は新しい要求を消しません"
  );

  let stale =
    timeout(Duration::from_secs(5), service.service.watch_state(Request::new(request(ONE_SECOND, SCREEN_A, 1))))
      .await
      .expect("古い試行を断る handler は止まりません");
  let Err(status) = stale else { panic!("古い試行は断ります") };
  assert_eq!(status.code(), tonic::Code::Aborted, "{status:?}");
  assert_eq!(
    service.demand.effective(CONFIG_30S, tokio::time::Instant::now()),
    Duration::from_secs(2),
    "断った古い試行（1 秒）は数えず、登録は新しいままです"
  );
  assert_eq!(harness.change_receiver_count(), 1, "断った試行は購読を残しません（新しい接続の 1 つだけ）");

  let next = next_state(&mut new).await;
  assert_eq!(start.elapsed(), Duration::from_secs(2), "新しいストリームは自分の間隔で続きます");
  assert_eq!(next.applied_refresh_interval_ms, 2000);
}

#[tokio::test(start_paused = true)]
async fn a_slow_reader_within_the_ttl_keeps_the_demand_and_stopping_for_longer_expires_it() {
  // E29・Quint の delayedSendsKeepDemandTest：1 秒の要求のストリームを 4 秒ごとにしか読まない
  // （送信が毎回 4 秒待たされる）と、寿命（15 秒）は切れず、ストリームは続き、登録は残る。
  // 読むのを 16 秒止めると切れる。
  let harness = seeded_harness();
  let service = demand::service(&harness, None);
  let start = tokio::time::Instant::now();
  let mut stream = open(&service, request(ONE_SECOND, SCREEN_A, 4)).await;
  let _ = next_state(&mut stream).await;

  for n in 1..=15u64 {
    tokio::time::sleep_until(start + Duration::from_secs(4 * n)).await;
    let state = next_state(&mut stream).await;
    assert_eq!(state.applied_refresh_interval_ms, 1000);
    assert!(has_attempt_above(&service.demand, SCREEN_A, 3), "{} 秒：遅れても寿命の中なら登録は残ります", 4 * n);
  }
  assert_eq!(service.demand.effective(CONFIG_30S, tokio::time::Instant::now()), Duration::from_secs(1));

  tokio::time::sleep(Duration::from_secs(16)).await;
  assert!(!has_attempt_above(&service.demand, SCREEN_A, 3), "16 秒読まなければ寿命が切れて外れます");
  let _buffered = next_state(&mut stream).await;
  assert_ends(&mut stream, "寿命切れでストリームは終わります").await;
}

#[tokio::test(start_paused = true)]
async fn closing_the_stream_or_stopping_the_server_releases_the_demand() {
  // 不変条件 7：要求は接続の終わり（guard の Drop）で外れる。停止の合図でも外れる。
  let harness = seeded_harness();
  let service = demand::service(&harness, None);
  // 閉じる接続は試行 2 で開き、解除の確かめには 1 を渡す。登録が残っていれば 1 の probe は
  // 断られる（同じ番号だと probe が登録を置き換えてから落ちるので、解除が壊れていても通る）。
  let mut closed = open(&service, request(ONE_SECOND, SCREEN_A, 2)).await;
  let _ = next_state(&mut closed).await;
  let mut stopped = open(&service, request(TWO_SECONDS, SCREEN_B, 1)).await;
  let _ = next_state(&mut stopped).await;
  assert_eq!(service.demand.effective(CONFIG_30S, tokio::time::Instant::now()), Duration::from_secs(1));

  drop(closed);
  tokio::time::sleep(Duration::from_millis(10)).await;
  assert!(!has_attempt_above(&service.demand, SCREEN_A, 1), "閉じた接続の要求は外れます");
  assert_eq!(service.demand.effective(CONFIG_30S, tokio::time::Instant::now()), Duration::from_secs(2));

  let _ = service.stop.send(true);
  assert_ends(&mut stopped, "停止の合図でストリームは終わります").await;
  assert_eq!(service.demand.effective(CONFIG_30S, tokio::time::Instant::now()), CONFIG_30S);
  assert_eq!(harness.change_receiver_count(), 0);
}

// #472：定期の組み立て（spawn_blocking）を待つ間も、切断と停止を見る。組み立てを止めている間は
// 止めた時計が勝手に進まないので、`release` の前は `advance` と待たない観察（`effective`・
// `has_attempt_above`・`change_receiver_count`・一度だけの poll）だけを使う。`next_state` や
// `assert_ends` は 120 秒の timeout で待つので、組み立てを止めたまま呼ぶと詰まる。

/// ストリームがもう終わっているかを、待たずに一度だけ poll して見る。まだ続いていれば `false`。
async fn ended_without_waiting(stream: &mut StateStream) -> bool {
  match timeout(Duration::ZERO, stream.next()).await {
    | Ok(None) => true,
    | Ok(Some(item)) => panic!("組み立てを止めている間は送りません: {item:?}"),
    | Err(_) => false,
  }
}

/// 1 秒の要求（試行 2）で接続し、初期状態を受けて、1 秒目の定期の組み立て（2 回目）が止まるまで
/// 進める。止まった時点で、登録が残り、poller の間隔が 1 秒で、購読者が 1 人いることを確かめる。
async fn open_and_hold_the_first_periodic_assembly(
  harness: &GrpcHarness,
  service: &DemandService,
  gate: &mut AssemblyGate,
) -> StateStream {
  let start = tokio::time::Instant::now();
  let mut stream = open(service, request(ONE_SECOND, SCREEN_A, 2)).await;
  let initial = next_state(&mut stream).await;
  assert_eq!(initial.applied_refresh_interval_ms, 1000);
  gate.wait_entered().await;
  assert_eq!(start.elapsed(), Duration::from_secs(1), "1 秒の期限で 2 回目の組み立てが始まり、止まります");
  assert!(has_attempt_above(&service.demand, SCREEN_A, 1), "組み立ての間も、切断の前は登録が残ります");
  assert_eq!(service.demand.effective(CONFIG_30S, tokio::time::Instant::now()), Duration::from_secs(1));
  assert_eq!(harness.change_receiver_count(), 1, "送信タスクは組み立てを待っています");
  stream
}

#[tokio::test(start_paused = true)]
async fn disconnecting_during_a_periodic_assembly_releases_the_demand_without_waiting_for_the_assembly() {
  // #472：要求ありの接続が定期の組み立てを待つ間に切断されたら、組み立ての終わりを待たずに
  // 送信タスクが終わり、guard が外れ、poller の間隔は設定（30 秒）に戻る。組み立ての await の間
  // sender.closed() を見ない実装では、組み立てが終わる（または寿命の 15 秒が切れる）まで 1 秒の
  // 要求が残る。
  let harness = seeded_harness();
  let mut gate = AssemblyGate::holding(2);
  let service = demand::service(&harness, Some(gate.assembler.clone()));
  let stream = open_and_hold_the_first_periodic_assembly(&harness, &service, &mut gate).await;

  drop(stream);
  // 組み立ては止めたまま、時計を少しだけ進めて送信タスクに順番を回す（寿命の 15 秒より十分短い）。
  tokio::time::advance(Duration::from_millis(10)).await;
  assert!(!has_attempt_above(&service.demand, SCREEN_A, 1), "組み立てを待たずに、切断した接続の要求は外れます");
  assert_eq!(
    service.demand.effective(CONFIG_30S, tokio::time::Instant::now()),
    CONFIG_30S,
    "組み立てを待たずに、poller の間隔は設定の 30 秒に戻ります"
  );
  assert_eq!(harness.change_receiver_count(), 0, "組み立てを待たずに、送信タスクは終わって購読を外します");

  // 止めた組み立てを最後に流す（spawn_blocking は止めなくてよい）。流した後も組み立て直さない。
  gate.release();
  tokio::time::sleep(Duration::from_secs(5)).await;
  assert_eq!(gate.calls.load(std::sync::atomic::Ordering::SeqCst), 2, "終わった送信タスクは組み立て直しません");
  assert_eq!(service.demand.effective(CONFIG_30S, tokio::time::Instant::now()), CONFIG_30S);
}

#[tokio::test(start_paused = true)]
async fn stopping_the_server_during_a_periodic_assembly_ends_the_stream_without_waiting_for_the_assembly() {
  // #472：要求ありの接続が定期の組み立てを待つ間に停止の合図が来たら、組み立ての終わりを待たずに
  // 送信タスクが終わり、ストリームが閉じ、guard が外れる。組み立ての await の間 shutdown を見ない
  // 実装では、組み立てが終わるまで送信タスクも要求も残る。
  let harness = seeded_harness();
  let mut gate = AssemblyGate::holding(2);
  let service = demand::service(&harness, Some(gate.assembler.clone()));
  let mut stream = open_and_hold_the_first_periodic_assembly(&harness, &service, &mut gate).await;

  let _ = service.stop.send(true);
  tokio::time::advance(Duration::from_millis(10)).await;
  assert_eq!(harness.change_receiver_count(), 0, "組み立てを待たずに、停止の合図で送信タスクは終わります");
  assert!(ended_without_waiting(&mut stream).await, "組み立てを待たずに、停止の合図でストリームは終わります");
  assert!(!has_attempt_above(&service.demand, SCREEN_A, 1), "組み立てを待たずに、停止した接続の要求は外れます");
  assert_eq!(service.demand.effective(CONFIG_30S, tokio::time::Instant::now()), CONFIG_30S);

  gate.release();
  tokio::time::sleep(Duration::from_secs(5)).await;
  assert_eq!(gate.calls.load(std::sync::atomic::Ordering::SeqCst), 2, "終わった送信タスクは組み立て直しません");
}

#[tokio::test(start_paused = true)]
async fn a_periodic_assembly_held_within_the_ttl_still_sends_and_keeps_the_demand() {
  // #472 の回帰：切断も停止もなく、寿命の中で組み立てが長引いただけなら、組み立ての後に送り、
  // 登録も間隔も続く（組み立ての await を切断・停止と select しても、従来の送信は変わらない）。
  let harness = seeded_harness();
  let mut gate = AssemblyGate::holding(2);
  let service = demand::service(&harness, Some(gate.assembler.clone()));
  let start = tokio::time::Instant::now();
  let mut stream = open_and_hold_the_first_periodic_assembly(&harness, &service, &mut gate).await;

  tokio::time::advance(Duration::from_secs(3)).await;
  assert!(!ended_without_waiting(&mut stream).await, "組み立ての間もストリームは続きます");
  assert!(has_attempt_above(&service.demand, SCREEN_A, 1), "寿命の中なら組み立ての間も登録は残ります");
  gate.release();

  let state = next_state(&mut stream).await;
  assert_eq!(start.elapsed(), Duration::from_secs(4), "組み立てが終わったらすぐ送ります");
  assert_eq!(state.applied_refresh_interval_ms, 1000);
  let next = next_state(&mut stream).await;
  assert_eq!(start.elapsed(), Duration::from_secs(5), "送った後は 1 秒の間隔で続きます");
  assert_eq!(next.applied_refresh_interval_ms, 1000);
  assert_eq!(service.demand.effective(CONFIG_30S, tokio::time::Instant::now()), Duration::from_secs(1));
}
