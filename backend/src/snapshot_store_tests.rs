use std::{collections::BTreeMap, path::PathBuf, sync::Arc};

use chrono::{DateTime, Utc};

use super::*;
use crate::{
  config::{Config, Project, ServerMeta, Thresholds},
  domain::{
    ConversationId, GoalId, InquiryId, MergeablePrStaleMinutes, PullRequestNumber, PullRequestState,
    RegistrationRevision, RunSlug, ScreenReadLanes, ServerHost, SilentMinutes, StaleMinutes, TaskName,
  },
  mcp::tools::read_keys::{FileKey, GoalsKeyRecord, TasksKeyRecord},
  model::{
    ExecutionStatus, GoalEntry, GoalStatus, InquiryEntry, InquiryKind, InquiryRecipient, NotificationEntry,
    PendingDecisionFilter, PreviewText, ProjectSnapshot, ProposalSource, RegistrationProposalEntry, ReportEntry,
    RunEntry, RunStatus, RunStepEntry, TaskEntry, TaskStatus, TerminalReads,
  },
  store::{ConfirmedPullRequest, FinishRequest, GoalTermination, StateStore},
};

fn file_key() -> FileKey {
  FileKey { dev: 1, ino: 2, size: 3, mtime_ns: 4, ctime_ns: 5 }
}

fn ts(text: &str) -> DateTime<Utc> {
  DateTime::parse_from_rfc3339(text).expect("時刻を解析できます").with_timezone(&Utc)
}

fn sample_config(sqlite_path: PathBuf, host: ServerHost) -> Config {
  let mut server_hosts = BTreeMap::new();
  server_hosts.insert("mac-mini".to_owned(), host.clone());
  let mut server_meta = BTreeMap::new();
  server_meta.insert("mac-mini".to_owned(), ServerMeta { name: "Mac mini".to_owned(), kind: "Mac mini".to_owned() });
  Config {
    servers: BTreeMap::new(),
    server_hosts,
    server_meta,
    projects: vec![Project {
      name: "takt-dash".to_owned(),
      about: "ダッシュボード".to_owned(),
      server: "mac-mini".to_owned(),
      write_server: "mac-mini".to_owned(),
      cwd: PathBuf::from("/secret/project/cwd"),
      concurrency: 2,
      host,
    }],
    interval_seconds: 30,
    idle_interval_seconds: 30,
    min_read_interval: std::time::Duration::from_secs(1),
    screen_read_lanes: ScreenReadLanes::try_from(1).unwrap(),
    thresholds: Thresholds {
      pending_decision_stale_minutes: StaleMinutes::try_from(240).unwrap(),
      run_log_silent_minutes:         SilentMinutes::try_from(10).unwrap(),
      mergeable_pr_stale_minutes:     MergeablePrStaleMinutes::try_from(120).unwrap(),
      connection_failure_count:       3,
      connection_delay_seconds:       120,
    },
    sqlite_path,
    listen: "127.0.0.1:50051".parse().unwrap(),
    auto_terminate_closed_goals: true,
    manager_server: None,
  }
}

fn sample_snapshot() -> ProjectSnapshot {
  let goal_open = GoalId::try_from("goal-open").unwrap();
  let goal_requested = GoalId::try_from("goal-requested").unwrap();
  let terminal_reads = TerminalReads {
    questions:           [goal_open.clone(), goal_requested.clone()].into_iter().collect(),
    notifications:       [goal_open.clone()].into_iter().collect(),
    notification_counts: [(goal_open.clone(), 1), (goal_requested.clone(), 0)].into_iter().collect(),
    tasks_key:           Some(TasksKeyRecord {
      key:     file_key(),
      settled: true,
      content: Arc::from(&b"tasks: []"[..]),
    }),
    goals_key:           Some(GoalsKeyRecord {
      keys:      [("goal-open".to_owned(), Some(file_key()))].into_iter().collect(),
      unsettled: BTreeMap::new(),
    }),
  };
  ProjectSnapshot {
    goals: vec![
      GoalEntry {
        goal_id:             goal_open.clone(),
        status:              GoalStatus::AwaitingMerge,
        execution_status:    ExecutionStatus::Active,
        objective:           PreviewText { text: "状態永続化".to_owned(), truncated: false },
        integration_branch:  "main".to_owned(),
        pull_request_number: Some(PullRequestNumber::try_from(181).unwrap()),
        pull_request_url:    Some("https://github.com/j5ik2o/takt-dash/pull/181".to_owned()),
        pull_request_state:  Some(PullRequestState::Open),
        awaiting_merge_at:   Some(ts("2026-12-01T10:00:00Z")),
        paused_reason:       None,
      },
      GoalEntry {
        goal_id:             goal_requested.clone(),
        status:              GoalStatus::AwaitingMerge,
        execution_status:    ExecutionStatus::Aborted,
        objective:           PreviewText { text: "終了依頼済みゴール".to_owned(), truncated: false },
        integration_branch:  "main".to_owned(),
        pull_request_number: Some(PullRequestNumber::try_from(182).unwrap()),
        pull_request_url:    Some("https://github.com/j5ik2o/takt-dash/pull/182".to_owned()),
        pull_request_state:  Some(PullRequestState::Open),
        awaiting_merge_at:   Some(ts("2026-12-01T09:00:00Z")),
        paused_reason:       None,
      },
    ],
    tasks: vec![TaskEntry {
      name:            TaskName::try_from("impl-snapshot").unwrap(),
      goal_id:         Some(goal_open.clone()),
      status:          TaskStatus::Running,
      started_at:      Some(ts("2026-12-01T10:05:00Z")),
      completed_at:    None,
      run_slug:        Some(RunSlug::try_from("run-181").unwrap()),
      source_run_slug: None,
      current_step:    Some("implement".to_owned()),
      merge_task:      false,
    }],
    inquiries: vec![
      InquiryEntry {
        inquiry_id: InquiryId::try_from("inq-1").unwrap(),
        goal_id:    Some(goal_open.clone()),
        kind:       InquiryKind::Question,
        recipient:  InquiryRecipient::Human,
        body:       PreviewText { text: "確認してください".to_owned(), truncated: true },
        options:    vec!["はい".to_owned(), "いいえ".to_owned()],
        answered:   false,
        created_at: ts("2026-12-01T10:10:00Z"),
      },
      InquiryEntry {
        inquiry_id: InquiryId::try_from("inq-2").unwrap(),
        goal_id:    Some(goal_requested.clone()),
        kind:       InquiryKind::Question,
        recipient:  InquiryRecipient::Human,
        body:       PreviewText { text: "回答済みの質問".to_owned(), truncated: false },
        options:    Vec::new(),
        answered:   true,
        created_at: ts("2026-12-01T09:10:00Z"),
      },
    ],
    runs: vec![RunEntry {
      run_slug:                "run-181".to_owned(),
      session_id:              "sess-1".to_owned(),
      task_name:               TaskName::try_from("impl-snapshot").unwrap(),
      goal_id:                 Some(goal_open.clone()),
      summary:                 "実装中".to_owned(),
      status:                  RunStatus::Running,
      current_step:            Some("implement".to_owned()),
      current_step_number:     Some(2),
      total_steps:             Some(4),
      current_iteration:       Some(1),
      started_at:              Some(ts("2026-12-01T10:05:00Z")),
      current_step_started_at: Some(ts("2026-12-01T10:06:00Z")),
      last_log_at:             Some(ts("2026-12-01T10:11:00Z")),
      steps:                   vec![RunStepEntry {
        step_name:  "plan".to_owned(),
        model:      "gpt".to_owned(),
        started_at: ts("2026-12-01T10:05:00Z"),
        ended_at:   Some(ts("2026-12-01T10:06:00Z")),
      }],
      reports:                 vec![ReportEntry { filename: "plan.md".to_owned(), size_bytes: 128 }],
    }],
    notifications: vec![NotificationEntry {
      notification_id: "notif-1".to_owned(),
      goal_id:         goal_open,
      kind:            "blocked".to_owned(),
      body:            "待ち".to_owned(),
      recorded_at:     ts("2026-12-01T10:08:00Z"),
    }],
    proposals: vec![RegistrationProposalEntry {
      revision:             RegistrationRevision::try_from(1).unwrap(),
      source:               ProposalSource {
        connection: "http://secret-token-holder@127.0.0.1:9999".to_owned(),
        cwd:        PathBuf::from("/secret/proposal/cwd"),
      },
      conversation_id:      ConversationId::try_from("conv-1").unwrap(),
      repository_directory: "/secret/repo/dir".to_owned(),
      summary:              "秘密パス付き提案".to_owned(),
    }],
    terminal_reads,
  }
}

#[test]
fn round_trip_saves_and_restores_without_secrets_and_prevents_finish_request_ghost() {
  let dir = tempfile::tempdir().unwrap();
  let db_path = dir.path().join("taktdash.sqlite");
  let config = sample_config(db_path.clone(), ServerHost::Local);
  let activity = ActivityStore::open(&db_path).unwrap();
  let snapshot = sample_snapshot();
  let mut terminations = BTreeMap::new();
  terminations.insert(GoalId::try_from("goal-requested").unwrap(), GoalTermination {
    pull_request:   Some(ConfirmedPullRequest {
      number: PullRequestNumber::try_from(182).unwrap(),
      state:  PullRequestState::Open,
    }),
    finish_request: FinishRequest::Requested,
  });
  terminations.insert(GoalId::try_from("goal-open").unwrap(), GoalTermination {
    pull_request:   None,
    finish_request: FinishRequest::Failed("secret-stderr-should-not-persist".to_owned()),
  });

  let host_key = config.host_for_project(&config.projects[0]).generation_key();
  let meta = SnapshotMeta::for_project(&config.projects[0], &host_key, "scope-a");
  save_project_snapshot(
    &activity,
    &meta,
    &snapshot,
    Some(&terminations),
    ts("2026-12-01T10:12:00Z"),
    ts("2026-12-01T10:12:01Z"),
  )
  .unwrap();

  // 保存 JSON に秘密・cwd・proposals・Failed エラー文面が含まれないことを検証する。
  let raw_json: String = activity.with_reader_conn(|conn| {
    conn
      .query_row(
        "SELECT snapshot_json FROM project_snapshots WHERE server_id = 'mac-mini' AND project_name = 'takt-dash'",
        [],
        |row| row.get(0),
      )
      .unwrap()
  });
  assert!(!raw_json.contains("/secret/"));
  assert!(!raw_json.contains("secret-token-holder"));
  assert!(!raw_json.contains("secret-stderr-should-not-persist"));

  // 再起動模擬：新しい ActivityStore + StateStore へ復元する。
  drop(activity);
  let activity2 = ActivityStore::open(&db_path).unwrap();
  let store2 = StateStore::new(config.server_meta.clone(), config.projects.clone(), config.thresholds);
  let restored = restore_into_state_store(&activity2, &store2, &config, "scope-a");
  assert_eq!(restored, 1);

  let views = store2.project_views();
  assert_eq!(views.len(), 1);
  let view = &views[0];
  assert!(!view.connected, "復元直後は未接続のまま");
  assert_eq!(view.connection_state, None);
  assert_eq!(view.last_read_at, Some(ts("2026-12-01T10:12:00Z")));
  assert_eq!(view.restored_saved_at, Some(ts("2026-12-01T10:12:01Z")));
  let restored_snap = view.snapshot.as_ref().expect("スナップショットが復元されます");
  assert!(restored_snap.proposals.is_empty(), "proposals は永続化しない");
  assert_eq!(
    restored_snap.terminal_reads,
    TerminalReads {
      questions: [GoalId::try_from("goal-requested").unwrap()].into_iter().collect(),
      notification_counts: [
        (GoalId::try_from("goal-open").unwrap(), 1),
        (GoalId::try_from("goal-requested").unwrap(), 0)
      ]
      .into_iter()
      .collect(),
      ..TerminalReads::default()
    },
    "質問と件数の記録は戻り、通知の記録と鍵は空で戻る。未回答の質問を持つ goal-open は質問の記録から外れる"
  );
  assert_eq!(restored_snap.goals.len(), 2);
  assert_eq!(restored_snap.runs.len(), 1);

  // 終了依頼済みゴール（goal-requested）がマージ待ちへゴースト復活していないことを検証。
  let decisions = store2.pending_decisions(ts("2026-12-01T10:15:00Z"), PendingDecisionFilter::AwaitingMerge);
  assert_eq!(decisions.len(), 1);
  assert_eq!(decisions[0].goal_id.as_ref().map(|id| id.as_str()), Some("goal-open"));
  assert_eq!(
    store2.termination("takt-dash", &GoalId::try_from("goal-requested").unwrap()).unwrap().finish_request,
    FinishRequest::Requested
  );
  assert!(store2.termination("takt-dash", &GoalId::try_from("goal-open").unwrap()).is_none());
}

#[test]
fn corrupt_json_and_unknown_schema_version_fail_open_to_unread() {
  let dir = tempfile::tempdir().unwrap();
  let db_path = dir.path().join("taktdash.sqlite");
  let config = sample_config(db_path.clone(), ServerHost::Local);
  let activity = ActivityStore::open(&db_path).unwrap();

  // 1) 破損 JSON を直接注入
  activity.with_writer(|conn| {
    conn
      .execute(
        "INSERT INTO project_snapshots (
           server_id, project_name, schema_version, write_server_id, file_host,
           authority_scope, saved_at, last_read_at, snapshot_json
         ) VALUES ('mac-mini', 'takt-dash', 1, 'mac-mini', 'local', 'scope-a',
                   '2026-12-01T10:00:00.000Z', '2026-12-01T10:00:00.000Z', '{corrupt json')",
        [],
      )
      .unwrap();
  });
  let store = StateStore::new(config.server_meta.clone(), config.projects.clone(), config.thresholds);
  assert_eq!(restore_into_state_store(&activity, &store, &config, "scope-a"), 0);
  assert!(store.project_views()[0].snapshot.is_none());
  assert!(store.project_views()[0].restored_saved_at.is_none());

  // 2) 未知スキーマ版（99）へ更新しても落ちずに空状態になる
  activity.with_writer(|conn| {
    conn.execute("UPDATE project_snapshots SET schema_version = 99, snapshot_json = '{}'", []).unwrap();
  });
  assert_eq!(restore_into_state_store(&activity, &store, &config, "scope-a"), 0);
  assert!(store.project_views()[0].snapshot.is_none());
}

#[test]
fn host_mismatch_discards_and_deletes_stale_row() {
  let dir = tempfile::tempdir().unwrap();
  let db_path = dir.path().join("taktdash.sqlite");
  let local_config = sample_config(db_path.clone(), ServerHost::Local);
  let activity = ActivityStore::open(&db_path).unwrap();
  let meta = SnapshotMeta::for_project(&local_config.projects[0], "local", "scope-a");
  save_project_snapshot(
    &activity,
    &meta,
    &sample_snapshot(),
    None,
    ts("2026-12-01T10:12:00Z"),
    ts("2026-12-01T10:12:01Z"),
  )
  .unwrap();

  // 所属を Unknown へ変えて起動すると復元せず行を削除する
  let unknown_config = sample_config(db_path, ServerHost::Unknown);
  let store =
    StateStore::new(unknown_config.server_meta.clone(), unknown_config.projects.clone(), unknown_config.thresholds);
  assert_eq!(restore_into_state_store(&activity, &store, &unknown_config, "scope-b"), 0);
  assert!(store.project_views()[0].snapshot.is_none());

  let count: i64 = activity
    .with_reader_conn(|conn| conn.query_row("SELECT COUNT(*) FROM project_snapshots", [], |row| row.get(0)).unwrap());
  assert_eq!(count, 0, "所属不一致の残留行は削除されます");
}

#[cfg(unix)]
#[test]
fn sqlite_and_wal_sidecars_have_0600_permissions() {
  use std::os::unix::fs::PermissionsExt;

  let dir = tempfile::tempdir().unwrap();
  let db_path = dir.path().join("taktdash.sqlite");
  // 既存 0644 DB からの移行ケースを模擬する。
  std::fs::write(&db_path, b"").unwrap();
  std::fs::set_permissions(&db_path, std::fs::Permissions::from_mode(0o644)).unwrap();

  let activity = ActivityStore::open(&db_path).unwrap();
  let config = sample_config(db_path.clone(), ServerHost::Local);
  let meta = SnapshotMeta::for_project(&config.projects[0], "local", "scope-a");
  save_project_snapshot(
    &activity,
    &meta,
    &sample_snapshot(),
    None,
    ts("2026-12-01T10:12:00Z"),
    ts("2026-12-01T10:12:01Z"),
  )
  .unwrap();

  let mode = std::fs::metadata(&db_path).unwrap().permissions().mode() & 0o777;
  assert_eq!(mode, 0o600, "SQLite 本体ファイルは 0600");
  for suffix in ["-wal", "-shm"] {
    let mut p = db_path.as_os_str().to_os_string();
    p.push(suffix);
    let sidecar = PathBuf::from(p);
    if sidecar.exists() {
      let sidecar_mode = std::fs::metadata(&sidecar).unwrap().permissions().mode() & 0o777;
      assert_eq!(sidecar_mode, 0o600, "WAL 補助ファイル {suffix} も 0600");
    }
  }
}

#[test]
fn delete_project_snapshot_scoped_preserves_other_server_and_scope() {
  let dir = tempfile::tempdir().unwrap();
  let db_path = dir.path().join("taktdash.sqlite");
  let activity = ActivityStore::open(&db_path).unwrap();
  let snap = sample_snapshot();

  let meta_a = SnapshotMeta {
    server_id:       "server-a",
    project_name:    "shared-app",
    write_server_id: "server-a",
    file_host:       "local",
    authority_scope: "scope-1",
  };
  let meta_b = SnapshotMeta {
    server_id:       "server-b",
    project_name:    "shared-app",
    write_server_id: "server-b",
    file_host:       "local",
    authority_scope: "scope-1",
  };
  save_project_snapshot(&activity, &meta_a, &snap, None, ts("2026-12-01T10:00:00Z"), ts("2026-12-01T10:00:01Z"))
    .unwrap();
  save_project_snapshot(&activity, &meta_b, &snap, None, ts("2026-12-01T10:00:00Z"), ts("2026-12-01T10:00:01Z"))
    .unwrap();

  // 1) 異なる authority_scope での削除は server-a の行を消さない
  delete_project_snapshot_scoped(&activity, "server-a", "scope-other", "shared-app").unwrap();
  let count_after_wrong_scope: i64 = activity
    .with_reader_conn(|conn| conn.query_row("SELECT COUNT(*) FROM project_snapshots", [], |row| row.get(0)).unwrap());
  assert_eq!(count_after_wrong_scope, 2, "別 authority_scope の削除指定では既存行を消しません");

  // 2) server-a / scope-1 を削除しても server-b の同名プロジェクト行は残る
  delete_project_snapshot_scoped(&activity, "server-a", "scope-1", "shared-app").unwrap();
  let remaining: Vec<String> = activity.with_reader_conn(|conn| {
    let mut stmt = conn.prepare("SELECT server_id FROM project_snapshots ORDER BY server_id").unwrap();
    stmt.query_map([], |row| row.get(0)).unwrap().map(|r| r.unwrap()).collect()
  });
  assert_eq!(remaining, vec!["server-b".to_owned()], "他サーバーの同名プロジェクト行は保持されます");
}

/// sample_snapshot を保存し、行の terminal_reads だけを `terminal_reads` に差し替えてから復元する。
/// `None` は欄そのものを消す（#576 より前の版が書いた行）。行が捨てられたら（`Unread`）落とす。
fn restore_with_terminal_reads(terminal_reads: Option<serde_json::Value>) -> ProjectSnapshot {
  let dir = tempfile::tempdir().unwrap();
  let db_path = dir.path().join("taktdash.sqlite");
  let config = sample_config(db_path.clone(), ServerHost::Local);
  let activity = ActivityStore::open(&db_path).unwrap();
  let host_key = config.host_for_project(&config.projects[0]).generation_key();
  let meta = SnapshotMeta::for_project(&config.projects[0], &host_key, "scope-a");
  save_project_snapshot(
    &activity,
    &meta,
    &sample_snapshot(),
    None,
    ts("2026-12-01T10:12:00Z"),
    ts("2026-12-01T10:12:01Z"),
  )
  .unwrap();
  let raw: String = activity.with_reader_conn(|conn| {
    conn.query_row("SELECT snapshot_json FROM project_snapshots", [], |row| row.get(0)).unwrap()
  });
  let mut row: serde_json::Value = serde_json::from_str(&raw).unwrap();
  let object = row.as_object_mut().unwrap();
  match terminal_reads {
    | Some(value) => object.insert("terminal_reads".to_owned(), value),
    | None => object.remove("terminal_reads"),
  };
  activity.with_writer(|conn| {
    conn.execute("UPDATE project_snapshots SET snapshot_json = ?1", [row.to_string()]).unwrap();
  });
  let store = StateStore::new(config.server_meta.clone(), config.projects.clone(), config.thresholds);
  assert_eq!(restore_into_state_store(&activity, &store, &config, "scope-a"), 1, "行は捨てられず復元される");
  store.project_views()[0].snapshot.clone().unwrap()
}

fn assert_other_fields_restored(snapshot: &ProjectSnapshot) {
  assert_eq!(snapshot.goals.len(), 2);
  assert_eq!(snapshot.tasks.len(), 1);
  assert_eq!(snapshot.inquiries.len(), 2);
  assert_eq!(snapshot.runs.len(), 1);
  assert_eq!(snapshot.notifications.len(), 1);
}

#[test]
fn row_without_terminal_reads_restores_default_record() {
  let snapshot = restore_with_terminal_reads(None);
  assert_eq!(snapshot.terminal_reads, TerminalReads::default());
  assert_other_fields_restored(&snapshot);
}

#[test]
fn unusable_terminal_reads_empty_only_the_record() {
  let cases = [
    ("版が違う", serde_json::json!({"reads_version": 2, "questions": ["goal-requested"], "notification_counts": {}})),
    ("版が無い", serde_json::json!({"questions": ["goal-requested"], "notification_counts": {}})),
    (
      "版が数でない",
      serde_json::json!({"reads_version": "1", "questions": ["goal-requested"], "notification_counts": {}}),
    ),
    ("版が違い形も違う", serde_json::json!({"reads_version": 2, "questions": {"x": 1}})),
    ("質問が数", serde_json::json!({"reads_version": 1, "questions": 1, "notification_counts": {}})),
    ("件数が負数", serde_json::json!({"reads_version": 1, "questions": [], "notification_counts": {"goal-open": -1}})),
    (
      "件数が文字列",
      serde_json::json!({"reads_version": 1, "questions": [], "notification_counts": {"goal-open": "1"}}),
    ),
    (
      "質問の ID が読めない",
      serde_json::json!({"reads_version": 1, "questions": ["goal-requested", ""], "notification_counts": {}}),
    ),
    (
      "件数の ID が読めない",
      serde_json::json!({"reads_version": 1, "questions": ["goal-requested"], "notification_counts": {"": 1}}),
    ),
    ("記録が配列", serde_json::json!([1, 2])),
    ("記録が null", serde_json::Value::Null),
  ];
  for (label, value) in cases {
    let snapshot = restore_with_terminal_reads(Some(value));
    assert_eq!(snapshot.terminal_reads, TerminalReads::default(), "{label}: 記録だけ空で戻る");
    assert_other_fields_restored(&snapshot);
  }
}

#[test]
fn current_version_record_restores_except_goals_with_unanswered_questions() {
  let snapshot = restore_with_terminal_reads(Some(serde_json::json!({
    "reads_version": 1,
    "questions": ["goal-open", "goal-requested", "goal-without-questions"],
    "notification_counts": {"goal-open": 3},
  })));
  let questions: Vec<&str> = snapshot.terminal_reads.questions.iter().map(GoalId::as_str).collect();
  assert_eq!(questions, ["goal-requested", "goal-without-questions"], "未回答の質問を持つ goal-open だけ外れる");
  assert_eq!(snapshot.terminal_reads.notification_counts.get(&GoalId::try_from("goal-open").unwrap()), Some(&3));
  assert!(snapshot.terminal_reads.notifications.is_empty());
  assert_other_fields_restored(&snapshot);
}
