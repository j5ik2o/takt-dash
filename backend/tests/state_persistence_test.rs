mod common;

use std::{collections::BTreeMap, path::PathBuf, sync::Arc};

use chrono::{DateTime, Utc};
use common::HttpMockServer;
use takt_dash_backend::{
  activity::ActivityStore,
  authority::ActivityAuthority,
  config::{load_config, Config, Project, ServerMeta, Thresholds},
  conversation::{ConversationPaths, ConversationReader},
  domain::{
    GoalId, MergeablePrStaleMinutes, PullRequestNumber, PullRequestState, RunSlug, ScreenReadLanes, ServerHost,
    SilentMinutes, StaleMinutes, TaskName,
  },
  grpc::{ServiceDeps, TaktDashServiceImpl},
  mcp::McpClientRegistry,
  model::{
    ConnectionState, ExecutionStatus, GoalEntry, GoalStatus, PreviewText, ProjectSnapshot, RunEntry, RunStatus,
    TaskEntry, TaskStatus, TerminalReads,
  },
  poller::Poller,
  refresh::RefreshDemand,
  snapshot_store::{restore_into_state_store, save_project_snapshot, SnapshotMeta},
  store::{ConfirmedPullRequest, FinishRequest, GoalTermination, StateStore},
  takt_dash::v1::{takt_dash_service_server::TaktDashService, GetOverviewRequest, WatchStateRequest},
};
use tokio::sync::{broadcast, watch};
use tokio_stream::StreamExt;
use tonic::Request;

fn ts(text: &str) -> DateTime<Utc> {
  DateTime::parse_from_rfc3339(text).unwrap().with_timezone(&Utc)
}

fn test_config(sqlite_path: PathBuf, projects: Vec<Project>) -> Config {
  let mut server_hosts = BTreeMap::new();
  server_hosts.insert("mac-mini".to_owned(), ServerHost::Local);
  let mut server_meta = BTreeMap::new();
  server_meta.insert("mac-mini".to_owned(), ServerMeta { name: "Mac mini".to_owned(), kind: "Mac mini".to_owned() });
  Config {
    servers: BTreeMap::new(),
    server_hosts,
    server_meta,
    projects,
    interval_seconds: 30,
    idle_interval_seconds: 30,
    min_read_interval: std::time::Duration::from_secs(1),
    screen_read_lanes: ScreenReadLanes::try_from(1).unwrap(),
    thresholds: Thresholds {
      pending_decision_stale_minutes: StaleMinutes::try_from(240).unwrap(),
      run_log_silent_minutes:         SilentMinutes::try_from(10).unwrap(),
      mergeable_pr_stale_minutes:     MergeablePrStaleMinutes::try_from(120).unwrap(),
      connection_failure_count:       2,
      connection_delay_seconds:       60,
    },
    sqlite_path,
    listen: "127.0.0.1:50051".parse().unwrap(),
    auto_terminate_closed_goals: true,
    manager_server: None,
  }
}

fn project(name: &str) -> Project {
  Project {
    name:         name.to_owned(),
    about:        "テスト".to_owned(),
    server:       "mac-mini".to_owned(),
    write_server: "mac-mini".to_owned(),
    cwd:          PathBuf::from("/tmp/takt-test"),
    concurrency:  2,
    host:         ServerHost::Local,
  }
}

fn sample_snapshot() -> ProjectSnapshot {
  let goal_open = GoalId::try_from("goal-1").unwrap();
  let goal_done_req = GoalId::try_from("goal-2").unwrap();
  ProjectSnapshot {
    goals:          vec![
      GoalEntry {
        goal_id:             goal_open.clone(),
        status:              GoalStatus::AwaitingMerge,
        execution_status:    ExecutionStatus::Active,
        objective:           PreviewText::complete("永続化テスト"),
        integration_branch:  "main".to_owned(),
        pull_request_number: Some(PullRequestNumber::try_from(181).unwrap()),
        pull_request_url:    Some("https://github.com/j5ik2o/takt-dash/pull/181".to_owned()),
        pull_request_state:  Some(PullRequestState::Open),
        awaiting_merge_at:   Some(ts("2026-12-01T10:00:00Z")),
        paused_reason:       None,
      },
      GoalEntry {
        goal_id:             goal_done_req,
        status:              GoalStatus::AwaitingMerge,
        execution_status:    ExecutionStatus::Aborted,
        objective:           PreviewText::complete("終了依頼済み"),
        integration_branch:  "main".to_owned(),
        pull_request_number: Some(PullRequestNumber::try_from(182).unwrap()),
        pull_request_url:    Some("https://github.com/j5ik2o/takt-dash/pull/182".to_owned()),
        pull_request_state:  Some(PullRequestState::Open),
        awaiting_merge_at:   Some(ts("2026-12-01T09:00:00Z")),
        paused_reason:       None,
      },
    ],
    tasks:          vec![TaskEntry {
      name:            TaskName::try_from("task-1").unwrap(),
      goal_id:         Some(goal_open.clone()),
      status:          TaskStatus::Running,
      started_at:      Some(ts("2026-12-01T10:01:00Z")),
      completed_at:    None,
      run_slug:        Some(RunSlug::try_from("run-1").unwrap()),
      source_run_slug: None,
      current_step:    Some("implement".to_owned()),
      merge_task:      false,
    }],
    inquiries:      Vec::new(),
    runs:           vec![RunEntry {
      run_slug:                "run-1".to_owned(),
      session_id:              "sess-1".to_owned(),
      task_name:               TaskName::try_from("task-1").unwrap(),
      goal_id:                 Some(goal_open),
      summary:                 "実行中".to_owned(),
      status:                  RunStatus::Running,
      current_step:            Some("implement".to_owned()),
      current_step_number:     Some(1),
      total_steps:             Some(3),
      current_iteration:       Some(1),
      started_at:              Some(ts("2026-12-01T10:01:00Z")),
      current_step_started_at: Some(ts("2026-12-01T10:02:00Z")),
      last_log_at:             Some(ts("2026-12-01T10:05:00Z")),
      steps:                   Vec::new(),
      reports:                 Vec::new(),
    }],
    notifications:  Vec::new(),
    proposals:      Vec::new(),
    terminal_reads: TerminalReads::default(),
  }
}

#[tokio::test]
async fn restart_restores_previous_state_before_first_read_and_clears_on_success() {
  let dir = tempfile::tempdir().unwrap();
  let db_path = dir.path().join("taktdash.sqlite");
  let config_path = dir.path().join("taktdash.config.json");
  let config = test_config(db_path.clone(), vec![project("takt-dash")]);
  let scope = ActivityAuthority::scope_for(&config);

  // 1) プロセス 1：正常読み取り後に永続化
  {
    let activity = ActivityStore::open(&db_path).unwrap();
    let mut terminations = BTreeMap::new();
    terminations.insert(GoalId::try_from("goal-2").unwrap(), GoalTermination {
      pull_request:   Some(ConfirmedPullRequest {
        number: PullRequestNumber::try_from(182).unwrap(),
        state:  PullRequestState::Open,
      }),
      finish_request: FinishRequest::Requested,
    });
    let meta = SnapshotMeta::for_project(&config.projects[0], "local", &scope);
    save_project_snapshot(
      &activity,
      &meta,
      &sample_snapshot(),
      Some(&terminations),
      ts("2026-12-01T10:06:00Z"),
      ts("2026-12-01T10:06:01Z"),
    )
    .unwrap();
  }

  // 2) プロセス 2：再起動し、初回読み取り前に GetOverview / WatchState で前回状態を確認
  let activity = Arc::new(ActivityStore::open(&db_path).unwrap());
  let store = Arc::new(StateStore::new(config.server_meta.clone(), config.projects.clone(), config.thresholds));
  assert_eq!(restore_into_state_store(&activity, &store, &config, &scope), 1);

  let (changes, _) = broadcast::channel(16);
  let (_stop_tx, stop_rx) = watch::channel(false);
  let service = TaktDashServiceImpl::new(ServiceDeps {
    store:          store.clone(),
    activity:       activity.clone(),
    config_path:    config_path.clone(),
    conversation:   Arc::new(ConversationReader::new(ConversationPaths::from_home(dir.path()))),
    changes:        changes.clone(),
    shutdown:       stop_rx.clone(),
    registry:       McpClientRegistry::new(),
    refresh_demand: RefreshDemand::new(),
  });

  let overview = service.get_overview(Request::new(GetOverviewRequest {})).await.unwrap().into_inner();
  assert_eq!(overview.projects.len(), 1);
  assert_eq!(overview.projects[0].restored_from_cache, Some(true));
  assert!(overview.projects[0].persisted_at.is_some());
  assert!(!overview.projects[0].connected, "復元直後は未接続");
  assert_eq!(overview.goals.len(), 2);
  assert_eq!(overview.runs.len(), 1);
  assert_eq!(overview.pending_decisions.len(), 1, "終了依頼済みの goal-2 はマージ待ちに復活しない");
  assert_eq!(overview.pending_decisions[0].goal_id.as_deref(), Some("goal-1"));

  // WatchState 初回フレームも復元表示中を返す
  let mut stream = service
    .watch_state(Request::new(WatchStateRequest {
      refresh_rate: 0,
      screen:       "overview".to_owned(),
      attempt:      1,
    }))
    .await
    .unwrap()
    .into_inner();
  let first = stream.next().await.unwrap().unwrap();
  assert_eq!(first.projects[0].restored_from_cache, Some(true));

  // 3) 読み取り失敗が継続しても前回スナップショットと restored_from_cache は保持される
  store.record_failure("takt-dash", ts("2026-12-01T10:07:00Z"));
  store.record_failure("takt-dash", ts("2026-12-01T10:09:00Z"));
  let after_fail = service.get_overview(Request::new(GetOverviewRequest {})).await.unwrap().into_inner();
  assert_eq!(after_fail.projects[0].restored_from_cache, Some(true));
  assert_eq!(after_fail.runs.len(), 1);

  // 4) 初回の読み取り成功で最新状態へ切り替わり、古い状態表示が解除される
  store.record_success("takt-dash", sample_snapshot(), ts("2026-12-01T10:10:00Z"));
  let _ = changes.send(());
  let updated = stream.next().await.unwrap().unwrap();
  assert_eq!(updated.projects[0].restored_from_cache, Some(false));
  assert!(updated.projects[0].persisted_at.is_none());
  assert!(updated.projects[0].connected);
}

#[tokio::test]
async fn removing_project_from_config_deletes_persisted_snapshot_row() {
  let dir = tempfile::tempdir().unwrap();
  let db_path = dir.path().join("taktdash.sqlite");
  let config_path = dir.path().join("taktdash.config.json");
  let initial_config = test_config(db_path.clone(), vec![project("takt-dash")]);
  let scope = ActivityAuthority::scope_for(&initial_config);

  let activity = Arc::new(ActivityStore::open(&db_path).unwrap());
  let meta = SnapshotMeta::for_project(&initial_config.projects[0], "local", &scope);
  save_project_snapshot(
    &activity,
    &meta,
    &sample_snapshot(),
    None,
    ts("2026-12-01T10:06:00Z"),
    ts("2026-12-01T10:06:01Z"),
  )
  .unwrap();

  // 設定ファイルからプロジェクトを削除した状態で Poller を 1 サイクル実行する
  let empty_config_json = serde_json::json!({
    "mcpServers": {
      "mac-mini": { "command": "true", "args": [] }
    },
    "servers": { "mac-mini": { "name": "Mac mini", "kind": "Mac mini" } },
    "projects": [],
    "sqlite": { "path": db_path.to_string_lossy() }
  });
  std::fs::write(&config_path, serde_json::to_string_pretty(&empty_config_json).unwrap()).unwrap();

  let store = Arc::new(StateStore::new(
    initial_config.server_meta.clone(),
    initial_config.projects.clone(),
    initial_config.thresholds,
  ));
  assert_eq!(restore_into_state_store(&activity, &store, &initial_config, &scope), 1);

  let (changes, _) = broadcast::channel(16);
  let mut poller = Poller::new(config_path, activity.clone(), store, changes, McpClientRegistry::new());
  poller.read_cycle_once().await.unwrap();

  // 設定を元に戻して再起動しても削除済み行は復元されない
  let store_after = Arc::new(StateStore::new(
    initial_config.server_meta.clone(),
    initial_config.projects.clone(),
    initial_config.thresholds,
  ));
  assert_eq!(restore_into_state_store(&activity, &store_after, &initial_config, &scope), 0);
}

#[tokio::test]
async fn http_project_preserves_restored_cache_on_initial_failed_read_and_updates_on_success() {
  let dir = tempfile::tempdir().unwrap();
  let db_path = dir.path().join("taktdash.sqlite");
  let config_path = dir.path().join("taktdash.config.json");
  let project_dir = dir.path().join("takt-dash");
  std::fs::create_dir_all(&project_dir).unwrap();
  let canonical_cwd = std::fs::canonicalize(&project_dir).unwrap();

  // 空きポートを確保して一旦閉じ、初回ポーリングで HTTP 接続失敗を起こす。
  let port = {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
  };
  let url = format!("http://127.0.0.1:{port}/");
  let config_json = serde_json::json!({
    "mcpServers": {
      "mac-mini": {
        "type": "http",
        "url": url,
        "headers": { "Authorization": "Bearer test-token" },
        "fileHost": "local"
      }
    },
    "servers": { "mac-mini": { "name": "Mac mini", "kind": "Mac mini" } },
    "projects": [{
      "name": "takt-dash",
      "server": "mac-mini",
      "about": "HTTP プロジェクト",
      "cwd": canonical_cwd.display().to_string()
    }],
    "sqlite": { "path": db_path.display().to_string() }
  });
  std::fs::write(&config_path, serde_json::to_string_pretty(&config_json).unwrap()).unwrap();
  let config = load_config(&config_path).unwrap();
  let scope = ActivityAuthority::scope_for(&config);

  // 再起動前：前回の正常スナップショットを SQLite へ保存済みとする。
  let activity = Arc::new(ActivityStore::open(&db_path).unwrap());
  let meta = SnapshotMeta::for_project(&config.projects[0], "local", &scope);
  save_project_snapshot(
    &activity,
    &meta,
    &sample_snapshot(),
    None,
    ts("2026-12-01T10:06:00Z"),
    ts("2026-12-01T10:06:01Z"),
  )
  .unwrap();

  // 再起動模擬：復元後に新しい Poller で初回ポーリング（HTTP サーバー未起動で失敗）を実行。
  let store = Arc::new(StateStore::new(config.server_meta.clone(), config.projects.clone(), config.thresholds));
  assert_eq!(restore_into_state_store(&activity, &store, &config, &scope), 1);

  let (changes, _) = broadcast::channel(16);
  let mut poller = Poller::new(config_path.clone(), activity.clone(), store.clone(), changes, McpClientRegistry::new());
  let report1 = poller.read_cycle_once().await.unwrap();
  assert_eq!(report1.projects_failed, 1);
  assert_eq!(report1.projects_read, 0);

  // 初回 HTTP ハンドル生成で復元キャッシュが消去されず保持されていること。
  let view1 = &store.project_views()[0];
  assert!(view1.restored_saved_at.is_some(), "初回 HTTP 失敗後も復元キャッシュは消えない");
  assert_eq!(view1.connection_state, Some(ConnectionState::Delayed));
  assert_eq!(view1.goals.len(), 2);
  assert_eq!(view1.runs.len(), 1);

  // SQLite 側の永続化行も消えていないこと。
  let check_store = StateStore::new(config.server_meta.clone(), config.projects.clone(), config.thresholds);
  assert_eq!(restore_into_state_store(&activity, &check_store, &config, &scope), 1);

  // 同じポートで HTTP MCP サーバーを起動し、次の読み取り成功で最新値へ更新されることを検証。
  let state_path = dir.path().join("state.json");
  let live_state = serde_json::json!({
    "goals": [{
      "id": "goal-live",
      "status": "created",
      "executionStatus": "active",
      "objective": "復旧後の最新ゴール",
      "integrationBranch": "takt/goal-live"
    }]
  });
  std::fs::write(&state_path, live_state.to_string()).unwrap();
  let _server = HttpMockServer::start_on_port(&state_path, None, port);

  let report2 = poller.read_cycle_once().await.unwrap();
  poller.shutdown().await;
  assert_eq!(report2.projects_read, 1);
  assert_eq!(report2.projects_failed, 0);

  let view2 = &store.project_views()[0];
  assert!(view2.restored_saved_at.is_none(), "読み取り成功で古い状態表示が解除される");
  assert!(view2.connected);
  assert_eq!(view2.goals.len(), 1);
  assert_eq!(view2.goals[0].goal_id.as_str(), "goal-live");

  // SQLite にも最新値が上書き保存されていること。
  let reloaded_store = StateStore::new(config.server_meta.clone(), config.projects.clone(), config.thresholds);
  assert_eq!(restore_into_state_store(&activity, &reloaded_store, &config, &scope), 1);
  assert_eq!(reloaded_store.project_views()[0].goals[0].goal_id.as_str(), "goal-live");
}

#[tokio::test]
async fn reset_project_baseline_preserves_same_name_snapshot_on_other_server_and_scope() {
  let dir = tempfile::tempdir().unwrap();
  let db_path = dir.path().join("taktdash.sqlite");
  let config_path = dir.path().join("taktdash.config.json");
  let initial_config = test_config(db_path.clone(), vec![project("shared-app")]);
  let scope_a = ActivityAuthority::scope_for(&initial_config);

  let activity = Arc::new(ActivityStore::open(&db_path).unwrap());
  let meta_a = SnapshotMeta::for_project(&initial_config.projects[0], "local", &scope_a);
  save_project_snapshot(
    &activity,
    &meta_a,
    &sample_snapshot(),
    None,
    ts("2026-12-01T10:06:00Z"),
    ts("2026-12-01T10:06:01Z"),
  )
  .unwrap();

  // 別サーバー・別 authority_scope に同名プロジェクトのスナップショットを保存する。
  let meta_other = SnapshotMeta {
    server_id:       "other-server",
    project_name:    "shared-app",
    write_server_id: "other-server",
    file_host:       "local",
    authority_scope: "other-scope-hash",
  };
  save_project_snapshot(
    &activity,
    &meta_other,
    &sample_snapshot(),
    None,
    ts("2026-12-01T10:06:00Z"),
    ts("2026-12-01T10:06:01Z"),
  )
  .unwrap();

  // mac-mini の shared-app を設定から外して reset_project_baseline を発火させる。
  let empty_config_json = serde_json::json!({
    "mcpServers": {
      "mac-mini": { "command": "true", "args": [] }
    },
    "servers": { "mac-mini": { "name": "Mac mini", "kind": "Mac mini" } },
    "projects": [],
    "sqlite": { "path": db_path.to_string_lossy() }
  });
  std::fs::write(&config_path, serde_json::to_string_pretty(&empty_config_json).unwrap()).unwrap();

  let store = Arc::new(StateStore::new(
    initial_config.server_meta.clone(),
    initial_config.projects.clone(),
    initial_config.thresholds,
  ));
  assert_eq!(restore_into_state_store(&activity, &store, &initial_config, &scope_a), 1);

  let (changes, _) = broadcast::channel(16);
  let mut poller = Poller::new(config_path, activity.clone(), store, changes, McpClientRegistry::new());
  poller.read_cycle_once().await.unwrap();

  // mac-mini の行だけが消え、other-server / other-scope-hash の同名プロジェクト行は残っていること。
  let mut other_config = test_config(db_path, vec![Project {
    name:         "shared-app".to_owned(),
    about:        "別サーバー".to_owned(),
    server:       "other-server".to_owned(),
    write_server: "other-server".to_owned(),
    cwd:          PathBuf::from("/tmp/other"),
    concurrency:  1,
    host:         ServerHost::Local,
  }]);
  other_config.server_hosts.insert("other-server".to_owned(), ServerHost::Local);
  other_config
    .server_meta
    .insert("other-server".to_owned(), ServerMeta { name: "Other".to_owned(), kind: "Linux".to_owned() });

  let store_other =
    StateStore::new(other_config.server_meta.clone(), other_config.projects.clone(), other_config.thresholds);
  assert_eq!(
    restore_into_state_store(&activity, &store_other, &other_config, "other-scope-hash"),
    1,
    "別サーバー・別 scope の同名プロジェクト行は保持されます"
  );
  let store_mac =
    StateStore::new(initial_config.server_meta.clone(), initial_config.projects.clone(), initial_config.thresholds);
  assert_eq!(
    restore_into_state_store(&activity, &store_mac, &initial_config, &scope_a),
    0,
    "リセットした mac-mini の行は削除されています"
  );
}
