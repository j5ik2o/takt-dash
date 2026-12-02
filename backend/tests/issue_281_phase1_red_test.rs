//! issue #281 フェーズ 1 の RED テスト（設計書 `docs/design/issue-281.md` §8 の項目 1〜4・6）。
//!
//! 現行 main（685b6d20）上で意図どおり表明失敗（RED）になり、フェーズ 1 の本番コード実装後に
//! テスト本体を書き換えずに GREEN となる公開境界・静的検査の契約を固定する。

mod common;
mod grpc_harness;

use std::{
  collections::BTreeSet,
  os::unix::fs::PermissionsExt,
  path::{Path, PathBuf},
  sync::Arc,
  time::{Duration, UNIX_EPOCH},
};

use common::*;
use grpc_harness::GrpcHarness;
use serde_json::{json, Value};
use takt_dash_backend::{
  activity::ActivityStore,
  domain::{RemoteHost, RunSlug, ServerHost},
  mcp::McpClientRegistry,
  poller::Poller,
  run_log::{InitialRead, RunLogReader},
  run_log_handles::RunLogHandles,
  run_progress::RunReadFailure,
  store::StateStore,
  takt_dash::v1::{
    get_run_content_request, GetOverviewRequest, GetRunContentRequest, GetRunDetailRequest, GetRunUpdatesRequest,
  },
};

const WORKFLOW_LOCAL: &str = "local-only-workflow";
const WORKFLOW_REMOTE: &str = "remote-mcp-workflow";
const SESSION_ID: &str = "20261201-101500-a1b2c3";
const BASE_MTIME: u64 = 1_700_000_000;

fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
  let Ok(entries) = std::fs::read_dir(dir) else {
    return;
  };
  for entry in entries.flatten() {
    let path = entry.path();
    if path.is_dir() {
      collect_rs_files(&path, out);
    } else if path.extension().and_then(|ext| ext.to_str()) == Some("rs") {
      out.push(path);
    }
  }
}

fn production_code_without_tests(source: &str) -> &str {
  source.split("\n#[cfg(test)]").next().unwrap_or(source)
}

fn contains_fs_operation(source: &str) -> bool {
  const PATTERNS: [&str; 8] = [
    "std::fs::",
    "fs::read_to_string",
    "fs::read_dir",
    "fs::metadata",
    "fs::symlink_metadata",
    "fs::canonicalize",
    "File::open",
    "tokio::fs::",
  ];
  PATTERNS.iter().any(|pattern| source.contains(pattern))
}

fn write_file_with_mtime(path: &Path, content: &str, epoch_secs: u64) {
  if let Some(parent) = path.parent() {
    std::fs::create_dir_all(parent).expect("親ディレクトリを作れます");
  }
  std::fs::write(path, content).expect("ファイルを書けます");
  let modified = UNIX_EPOCH + Duration::from_secs(epoch_secs);
  let file = std::fs::OpenOptions::new().write(true).open(path).expect("mtime 更新用に開けます");
  file.set_modified(modified).expect("mtime を設定できます");
}

fn write_local_run_fixture(project_dir: &Path, run_slug: &str, workflow: &str) {
  let fixture = RunFixture::new(project_dir);
  fixture.write_tasks(&[RunTaskLine { run_slug: Some(run_slug), source_run_slug: None }]);
  fixture.write_meta(run_slug, &running_meta("implement", 1, workflow, "2026-12-01T01:00:00Z"));
  fixture.append_records(run_slug, &[
    workflow_start_record(workflow),
    step_start_record("implement", "coder", 1, "2026-12-01T01:00:05Z", &["implement"]),
  ]);
}

fn write_fake_gh_closed(dir: &Path, log_path: &Path) -> PathBuf {
  let gh_path = dir.join("fake-gh.sh");
  let script =
    format!("#!/bin/sh\nprintf '%s\\n' \"$PWD\" >> \"{}\"\nprintf '{{\"state\":\"CLOSED\"}}\\n'\n", log_path.display());
  std::fs::write(&gh_path, script).expect("偽 gh スクリプトを書けます");
  let mut perms = std::fs::metadata(&gh_path).expect("メタデータを読めます").permissions();
  perms.set_mode(0o755);
  std::fs::set_permissions(&gh_path, perms).expect("実行権限を付けられます");
  gh_path
}

fn make_http_config(
  http_url: &str,
  http_token: &str,
  project_dir: &Path,
  file_host: Option<&str>,
  manager_server: Option<(&str, &Path)>,
) -> Value {
  let mut server_entry = json!({
    "type": "http",
    "url": http_url,
    "headers": { "Authorization": format!("Bearer {http_token}") },
  });
  if let Some(host) = file_host {
    server_entry["fileHost"] = json!(host);
  }
  let mut mcp_servers = serde_json::Map::new();
  mcp_servers.insert("mac-mini".to_owned(), server_entry);
  if let Some((manager_id, manager_calls)) = manager_server {
    let state_path = manager_calls.with_extension("state.json");
    std::fs::write(&state_path, "{}").expect("manager 用状態ファイルを書けます");
    mcp_servers.insert(
      manager_id.to_owned(),
      json!({
        "command": "node",
        "args": [
          mock_script().display().to_string(),
          "--state",
          state_path.display().to_string(),
          "--calls",
          manager_calls.display().to_string(),
        ],
      }),
    );
  }
  let mut config = json!({
    "mcpServers": mcp_servers,
    "servers": {
      "mac-mini": { "name": "Mac mini", "kind": "Mac mini" },
    },
    "projects": [
      {
        "name": "takt-dash",
        "server": "mac-mini",
        "about": "テスト用プロジェクト",
        "cwd": project_dir.display().to_string(),
      }
    ],
    "intervalSeconds": 30,
    "thresholds": {
      "pendingDecisionStaleMinutes": 240,
      "runLogSilentMinutes": 10,
      "connectionFailureCount": 3,
      "connectionDelaySeconds": 120,
    },
    "sqlite": { "path": "data/taktdash.sqlite" },
  });
  if let Some((manager_id, _)) = manager_server {
    config["autoTerminateClosedGoals"] = json!(true);
    config["managerServer"] = json!(manager_id);
  }
  config
}

// ============================================================================
// RED 項目 1：`backend/src/run_files/local.rs` 静的閉じ込め検査
// ============================================================================
#[test]
fn red_1_static_run_fs_confinement_in_run_files_local() {
  let src_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src");
  let local_rs = src_root.join("run_files").join("local.rs");
  assert!(local_rs.is_file(), "run 系の直接読みを閉じ込める backend/src/run_files/local.rs が存在する必要があります");

  // 恒久別用途（自前設定/SQLite・会話・#79 権限ファイル）およびフェーズ 1 暫定許可（Local
  // 比較鍵）のみを明示許可。 run_log/bundle.rs は run 配下を直接読むため許可せず、run_files::local
  // への閉じ込めを要求する。
  let allowed: BTreeSet<&str> = BTreeSet::from([
    "run_files/local.rs",
    "activity.rs",
    "config.rs",
    "main.rs",
    "conversation.rs",
    "authority.rs",
    "mcp/tools/read_keys.rs",
    "mcp/tools/scoped.rs",
  ]);

  let mut files = Vec::new();
  collect_rs_files(&src_root, &mut files);
  let mut violations = Vec::new();
  for file in files {
    let rel = file.strip_prefix(&src_root).expect("src 配下の相対パスです").to_string_lossy().replace('\\', "/");
    if rel.ends_with("_tests.rs") || rel.ends_with("_test.rs") || allowed.contains(rel.as_str()) {
      continue;
    }
    let source = std::fs::read_to_string(&file).expect("ソースファイルを読めます");
    if contains_fs_operation(production_code_without_tests(&source)) {
      violations.push(rel);
    }
  }
  assert!(
    violations.is_empty(),
    "backend/src/run_files/local.rs 以外のモジュールに run 置き場等の直接ファイル操作が残っています: {violations:?}"
  );
}

// ============================================================================
// RED 項目 2：8 種許可・prompts / usage-events.phase.jsonl / otel / 非 JSONL 遮断・phase1 秘密境界
// ============================================================================
#[test]
fn red_2_forbidden_sidecars_and_non_jsonl_excluded_from_session_records_and_freshness() {
  let base_dir = tempfile::tempdir().expect("ベース用の一時ディレクトリを作れます");
  let full_dir = tempfile::tempdir().expect("対照用の一時ディレクトリを作れます");

  for dir in [base_dir.path(), full_dir.path()] {
    let logs_dir = dir.join("logs");
    let phase1_dir = logs_dir.join("phase1-execution");
    write_file_with_mtime(
      &logs_dir.join(format!("{SESSION_ID}.jsonl")),
      &format!("{}\n", workflow_start_record(WORKFLOW_LOCAL)),
      BASE_MTIME,
    );
    write_file_with_mtime(
      &logs_dir.join(format!("{SESSION_ID}-provider-events.jsonl")),
      "{\"timestamp\":\"2026-12-01T01:00:10.000Z\",\"provider\":\"claude\",\"provider_model\":\"claude-sonnet-4-5\",\"event_type\":\"tool_use\",\"run_id\":\"r1\",\"step\":\"plan\",\"call_id\":\"toolu_01\",\"data\":{\"tool\":\"Read\",\"input\":{\"file_path\":\"src/main.rs\"},\"id\":\"toolu_01\"}}\n",
      BASE_MTIME + 10,
    );
    write_file_with_mtime(
      &logs_dir.join(format!("{SESSION_ID}-usage-events.jsonl")),
      "{\"run_id\":\"r1\",\"session_id\":\"20261201-101500-a1b2c3\",\"provider\":\"claude\",\"provider_model\":\"claude-sonnet-4-5\",\"step\":\"plan\",\"step_type\":\"normal\",\"timestamp\":\"2026-12-01T01:00:20.000Z\",\"success\":true,\"usage_missing\":false,\"usage\":{\"input_tokens\":100,\"output_tokens\":50,\"total_tokens\":150}}\n",
      BASE_MTIME + 20,
    );
    write_file_with_mtime(
      &phase1_dir.join("plan-1-550e8400-e29b-41d4-a716-446655440000.jsonl"),
      "{\"type\":\"assistant\",\"timestamp\":\"2026-12-01T01:00:30.000Z\",\"message\":{\"content\":[{\"type\":\"tool_use\",\"id\":\"tu_1\",\"name\":\"Read\",\"input\":{\"secret_token\":\"TOP_SECRET_PROMPT_VALUE\"}}]}}\n",
      BASE_MTIME + 30,
    );
  }

  // 対照側だけに 8 種外の付随ログ（prompts・usage-events.phase.jsonl・otel）と非 JSONL を追加する。
  let full_logs = full_dir.path().join("logs");
  write_file_with_mtime(
    &full_logs.join(format!("{SESSION_ID}-prompts.jsonl")),
    "{\"step\":\"plan\",\"phase\":1,\"iteration\":1,\"prompt\":\"SECRET_PROMPT_BODY\",\"systemPrompt\":\"SECRET_SYSTEM_PROMPT\",\"response\":\"SECRET_RESPONSE\",\"timestamp\":\"2026-12-01T01:01:00.000Z\"}\n",
    BASE_MTIME + 60,
  );
  write_file_with_mtime(
    &full_logs.join(format!("{SESSION_ID}-usage-events.phase.jsonl")),
    "{\"run_id\":\"r1\",\"session_id\":\"20261201-101500-a1b2c3\",\"provider\":\"claude\",\"provider_model\":\"claude-sonnet-4-5\",\"step\":\"plan\",\"step_type\":\"agent\",\"persona\":\"architect\",\"phase\":\"phase1_execute\",\"phase_name\":\"execute\",\"phase_execution_id\":\"plan:1:1:1\",\"timestamp\":\"2026-12-01T01:01:10.000Z\",\"success\":true,\"usage_missing\":false,\"usage\":{\"input_tokens\":9999,\"output_tokens\":8888,\"total_tokens\":18887}}\n",
    BASE_MTIME + 70,
  );
  write_file_with_mtime(
    &full_logs.join(format!("{SESSION_ID}-otel-session-shadow.jsonl")),
    "{\"type\":\"step_start\",\"step\":\"plan\",\"timestamp\":\"2026-12-01T01:01:20.000Z\"}\n",
    BASE_MTIME + 80,
  );
  // phase1-execution 配下の非 JSONL 通常ファイル（大幅に新しい mtime）
  write_file_with_mtime(
    &full_logs.join("phase1-execution").join("notes.txt"),
    "non-jsonl file must be ignored",
    BASE_MTIME + 3600,
  );

  let mut base_reader = RunLogReader::new(base_dir.path().to_path_buf(), base_dir.path().to_path_buf());
  let mut full_reader = RunLogReader::new(full_dir.path().to_path_buf(), full_dir.path().to_path_buf());

  let base_batch = base_reader.read_session_records(base_dir.path());
  let full_batch = full_reader.read_session_records(full_dir.path());

  assert_eq!(
    full_batch.records.len(),
    base_batch.records.len(),
    "8 種外の付随ログ（prompts / usage-events.phase.jsonl / otel）は v1 記録に一切寄与しないこと"
  );
  let debug_dump = format!("{:?}", full_batch.records);
  assert!(
    !debug_dump.contains("SECRET_PROMPT_BODY") && !debug_dump.contains("TOP_SECRET_PROMPT_VALUE"),
    "プロンプト本文や機密値が v1 記録へ露出しないこと"
  );

  let base_latest = base_reader.latest_log_update(base_dir.path());
  let full_latest = full_reader.latest_log_update(full_dir.path());
  assert_eq!(
    full_latest, base_latest,
    "phase1-execution 配下の非 JSONL 通常ファイルや 8 種外付随ログが latest_log_update を進めないこと"
  );
}

// ============================================================================
// RED 項目 3：ServerHost 判定と Remote/Unknown 全段ローカル I/O 0 回
// ============================================================================
#[tokio::test]
async fn red_3_unknown_host_never_reads_local_config_or_run_files() {
  let state = json!({
    "goals": [],
    "tasks": [
      {
        "name": "task-1",
        "status": "running",
        "runSlug": "r1",
        "startedAt": "2026-12-01T01:00:00Z",
        "currentStep": "implement"
      }
    ],
    "runs": {
      "r1": {
        "runSlug": "r1",
        "workflow": WORKFLOW_REMOTE,
        "status": "running",
        "currentStep": "implement",
        "currentIteration": 1,
        "stepLogs": [],
        "reports": []
      }
    }
  });
  let harness = GrpcHarness::builder()
    .single_project(project("takt-dash", Path::new("/placeholder")), server_meta(), state)
    .http_read()
    .without_file_host()
    .build();

  // ローカルに .takt/config.yaml（concurrency: 7）と別 workflow の run を配置する。
  // fileHost を省略した Unknown 所属では、127.0.0.1 HTTP やローカル cwd
  // 一致があっても一切読まない。
  let project_dir = harness.project_dir();
  std::fs::create_dir_all(project_dir.join(".takt")).expect(".takt を作れます");
  std::fs::write(project_dir.join(".takt").join("config.yaml"), "concurrency: 7\n").expect("config.yaml を書けます");
  write_local_run_fixture(project_dir, "r1", WORKFLOW_LOCAL);

  let mut poller = Poller::new(
    harness.config_path().to_path_buf(),
    harness.activity.clone(),
    harness.store.clone(),
    harness.changes.clone(),
    harness.registry.clone(),
  );
  poller.read_cycle_once().await.expect("定期読み取りが完了します");

  let server = grpc_harness::start_server(&harness).await;
  let mut client = grpc_harness::client(server.address).await;

  let dash_state = client.get_overview(GetOverviewRequest {}).await.expect("GetOverview が成功します").into_inner();
  let proj = dash_state.projects.iter().find(|p| p.name == "takt-dash").expect("プロジェクトが返ります");
  assert_eq!(
    proj.concurrency, 0,
    "fileHost 未宣言（Unknown）ではローカル .takt/config.yaml を読まず concurrency は 0（不明）であること"
  );

  let detail = client
    .get_run_detail(GetRunDetailRequest { run_slug: "r1".to_owned() })
    .await
    .expect("Unknown 所属でも MCP 相当の GetRunDetail は成功します")
    .into_inner();
  assert_eq!(
    detail.workflow, WORKFLOW_REMOTE,
    "Unknown 所属ではローカルの meta.json ではなく MCP（takt_get_run）の応答を返すこと"
  );
  drop(client);
  server.stop().await;
}

// ============================================================================
// RED 項目 4：所属世代切替時の遅着応答・旧キャッシュ破棄
// ============================================================================
#[tokio::test]
async fn red_4_host_change_clears_cached_snapshot_and_concurrency() {
  let dir = tempfile::tempdir().expect("一時ディレクトリを作れます");
  let project_dir = dir.path().join("project");
  std::fs::create_dir_all(project_dir.join(".takt")).expect(".takt を作れます");
  std::fs::write(project_dir.join(".takt").join("config.yaml"), "concurrency: 7\n").expect("config.yaml を書けます");
  write_local_run_fixture(&project_dir, "r1", WORKFLOW_LOCAL);

  let state_path = dir.path().join("state.json");
  std::fs::write(
    &state_path,
    json!({
      "goals": [
        {
          "id": "goal-local-1",
          "status": "created",
          "executionStatus": "active",
          "objective": "Local 世代のゴール"
        }
      ],
      "tasks": []
    })
    .to_string(),
  )
  .expect("状態ファイルを書けます");
  let http = HttpMockServer::start(&state_path, None);

  let config_path = dir.path().join("taktdash.config.json");
  std::fs::write(
    &config_path,
    make_http_config(http.url(), http.token(), &project_dir, Some("local"), None).to_string(),
  )
  .expect("Local 設定を書けます");

  let store = Arc::new(StateStore::new(
    std::collections::BTreeMap::from([("mac-mini".to_owned(), server_meta())]),
    vec![project("takt-dash", &project_dir)],
    thresholds(),
  ));
  let activity = Arc::new(ActivityStore::open_in_memory().expect("SQLite を開けます"));
  let (changes, _) = tokio::sync::broadcast::channel(16);
  let mut poller = Poller::new(config_path.clone(), activity, store.clone(), changes, McpClientRegistry::new());

  // 1 周期目：Local として読み取り、ゴールと concurrency=7 がストアに載る。
  poller.read_cycle_once().await.expect("1 周期目が完了します");
  assert_eq!(store.project_views()[0].goals.len(), 1, "Local 世代のゴールが読み込まれます");

  // 同じ server ID・project・cwd・URL のまま所属を Local → Unknown へ切り替え、MCP
  // を一時失敗させる。
  let http_url = http.url().to_owned();
  let http_token = http.token().to_owned();
  drop(http);
  std::fs::write(&config_path, make_http_config(&http_url, &http_token, &project_dir, None, None).to_string())
    .expect("Unknown 設定へ書き換えます");

  poller.read_cycle_once().await.expect("2 周期目が完了します");
  let after = &store.project_views()[0];
  assert!(
    after.goals.is_empty(),
    "所属が Local から Unknown へ切り替わった後の一時失敗で、旧世代（Local）の snapshot を引き継がないこと"
  );
}

// ============================================================================
// RED 項目 6a：Remote / Unknown の gh 確認不能フェイルクローズ（自動終了依頼 0 件）
// ============================================================================
#[tokio::test]
async fn red_6a_unknown_host_gh_fail_closed_does_not_auto_terminate() {
  let dir = tempfile::tempdir().expect("一時ディレクトリを作れます");
  let project_dir = dir.path().join("project");
  std::fs::create_dir_all(&project_dir).expect("project_dir を作れます");

  let state_path = dir.path().join("state.json");
  std::fs::write(
    &state_path,
    json!({
      "goals": [
        {
          "id": "goal-merge-42",
          "status": "awaiting_merge",
          "executionStatus": "aborted",
          "objective": "マージ待ち中止ゴール",
          "pullRequest": { "number": 42, "url": "https://github.com/j5ik2o/takt-dash/pull/42" }
        }
      ],
      "tasks": []
    })
    .to_string(),
  )
  .expect("状態ファイルを書けます");
  let http = HttpMockServer::start(&state_path, None);

  let gh_log = dir.path().join("gh-cwd.log");
  let fake_gh = write_fake_gh_closed(dir.path(), &gh_log);
  let manager_calls = dir.path().join("manager-calls.jsonl");
  let config_path = dir.path().join("taktdash.config.json");
  std::fs::write(
    &config_path,
    make_http_config(http.url(), http.token(), &project_dir, None, Some(("manager", &manager_calls))).to_string(),
  )
  .expect("Unknown 設定を書けます");

  let store = Arc::new(StateStore::new(
    std::collections::BTreeMap::from([("mac-mini".to_owned(), server_meta())]),
    vec![project("takt-dash", &project_dir)],
    thresholds(),
  ));
  let activity = Arc::new(ActivityStore::open_in_memory().expect("SQLite を開けます"));
  let (changes, _) = tokio::sync::broadcast::channel(16);
  let mut poller =
    Poller::new(config_path, activity, store, changes, McpClientRegistry::new()).with_gh_program(fake_gh);

  poller.read_cycle_once().await.expect("定期読み取りが完了します");

  let calls = recorded_calls(&manager_calls);
  assert!(
    !calls.iter().any(|call| call == "takt_finish_goal"),
    "Unknown 所属ではローカル cwd で gh を起動して自動終了依頼（takt_finish_goal）を出さないこと: calls={calls:?}"
  );
  assert!(!gh_log.exists(), "Unknown 所属ではローカル project_dir を作業ディレクトリにして gh を起動しないこと");
}

// ============================================================================
// RED 項目 6b：Unknown 所属で MCP が失敗したときにローカルへ戻さず上流失敗分類を保つ
// ============================================================================
#[tokio::test]
async fn red_6b_unknown_host_mcp_failure_does_not_fallback_to_local_or_unsupported() {
  let state = json!({
    "goals": [],
    "tasks": [
      {
        "name": "task-1",
        "status": "running",
        "runSlug": "r1",
        "startedAt": "2026-12-01T01:00:00Z"
      }
    ]
  });
  let harness = GrpcHarness::builder()
    .single_project(project("takt-dash", Path::new("/placeholder")), server_meta(), state)
    .http_read()
    .http_behavior("error-get-run")
    .without_file_host()
    .build();

  // ローカルには読める run r1 が存在するが、fileHost 未宣言（Unknown）のため使ってはならない。
  write_local_run_fixture(harness.project_dir(), "r1", WORKFLOW_LOCAL);
  let mut poller = Poller::new(
    harness.config_path().to_path_buf(),
    harness.activity.clone(),
    harness.store.clone(),
    harness.changes.clone(),
    harness.registry.clone(),
  );
  poller.read_cycle_once().await.expect("定期読み取りが完了します");

  let server = grpc_harness::start_server(&harness).await;
  let mut client = grpc_harness::client(server.address).await;
  let result = client.get_run_detail(GetRunDetailRequest { run_slug: "r1".to_owned() }).await;
  let status = result.expect_err("Unknown 所属で takt_get_run が失敗したらローカルを読まずエラーを返すこと");
  assert_eq!(
    status.code(),
    tonic::Code::Unavailable,
    "MCP 相当操作の失敗は Unimplemented（Unsupported）に置換せず Unavailable を保つこと"
  );
  assert_eq!(
    status.metadata().get("x-takt-dash-failure").and_then(|v| v.to_str().ok()),
    Some("upstream-failed"),
    "上流失敗の固定分類（upstream-failed）を保つこと"
  );
  let _ = RunSlug::try_from("r1").expect("run slug は有効です");
  drop(client);
  server.stop().await;
}

// ============================================================================
// RED 項目 7（重1）：runSlug が欠落した takt_get_run 応答は補完せず拒否する
// ============================================================================
#[tokio::test]
async fn red_7_takt_get_run_without_run_slug_is_rejected() {
  let state = json!({
    "goals": [],
    "tasks": [
      {
        "name": "task-1",
        "status": "running",
        "runSlug": "r1",
        "startedAt": "2026-12-01T01:00:00Z",
        "currentStep": "implement"
      }
    ],
    "runs": {
      "r1": {
        "workflow": WORKFLOW_REMOTE,
        "status": "running",
        "currentStep": "implement",
        "currentIteration": 1,
        "stepLogs": [],
        "reports": []
      }
    }
  });
  let harness = GrpcHarness::builder()
    .single_project(project("takt-dash", Path::new("/placeholder")), server_meta(), state)
    .http_read()
    .without_file_host()
    .build();

  let mut poller = Poller::new(
    harness.config_path().to_path_buf(),
    harness.activity.clone(),
    harness.store.clone(),
    harness.changes.clone(),
    harness.registry.clone(),
  );
  poller.read_cycle_once().await.expect("定期読み取りが完了します");

  let server = grpc_harness::start_server(&harness).await;
  let mut client = grpc_harness::client(server.address).await;
  let result = client.get_run_detail(GetRunDetailRequest { run_slug: "r1".to_owned() }).await;
  let status = result.expect_err("runSlug が欠落した takt_get_run 応答は issue #80 A1 に従い拒否すること");
  assert_eq!(status.code(), tonic::Code::Unavailable, "解析エラーは Unavailable（upstream-failed）として返すこと");
  assert_eq!(
    status.metadata().get("x-takt-dash-failure").and_then(|v| v.to_str().ok()),
    Some("upstream-failed"),
    "対象不明の応答は upstream-failed 分類にすること"
  );
  drop(client);
  server.stop().await;
}

// ============================================================================
// RED 項目 8（重4a）：非 Local の未対応ローカル操作は NotListed と区別し UNIMPLEMENTED 契約を持つ
// ============================================================================
#[test]
fn red_8_non_local_run_files_unsupported_contract() {
  let dir = tempfile::tempdir().expect("一時ディレクトリを作れます");
  let slug = RunSlug::try_from("r1").expect("run slug は有効です");
  let remote = ServerHost::Remote(RemoteHost::try_from("mac-studio").expect("接続先識別子は有効です"));
  let mut handles = RunLogHandles::with_initial_read(InitialRead::Start);

  for host in [ServerHost::Unknown, remote] {
    let handle = handles.handle_for_host(&"takt-dash".to_owned(), dir.path(), &host);
    let err = handle.lock().expect("ロックできます").read(&slug).expect_err("非 Local ではローカル読みが失敗します");
    assert!(
      !matches!(err, RunReadFailure::NotListed),
      "非 Local 所属（{host:?}）の直接読み拒否を NotListed に潰さず、Unsupported として区別すること: got {err:?}"
    );
  }

  let src_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src");
  let unsupported_rs = src_root.join("run_files").join("unsupported.rs");
  assert!(unsupported_rs.is_file(), "設計書 §4.2 のとおり backend/src/run_files/unsupported.rs を配置すること");

  let mut grpc_files = Vec::new();
  collect_rs_files(&src_root.join("grpc"), &mut grpc_files);
  let grpc_sources: String = grpc_files
    .iter()
    .map(|path| std::fs::read_to_string(path).expect("gRPC ソースを読めます"))
    .collect::<Vec<_>>()
    .join("\n");
  assert!(
    grpc_sources.contains("unsupported_reason") && grpc_sources.contains("Unimplemented"),
    "設計書 §5.1 のとおり gRPC 層が ServerHost::unsupported_reason() を UNIMPLEMENTED + x-takt-dash-failure で返送すること"
  );
}

// ============================================================================
// RED 項目 9（重4b）：非 Local の stdio 子プロセスはプロジェクトのローカル cwd に依存せず起動する
// ============================================================================
#[tokio::test]
async fn red_9_non_local_stdio_spawns_without_local_project_cwd() {
  let dir = tempfile::tempdir().expect("一時ディレクトリを作れます");
  let nonexistent_cwd = dir.path().join("remote-only-cwd-does-not-exist");
  assert!(!nonexistent_cwd.exists(), "対象プロジェクト cwd はローカルに存在しないこと");

  let state_path = dir.path().join("state.json");
  std::fs::write(
    &state_path,
    json!({
      "goals": [
        {
          "id": "goal-remote-stdio-1",
          "status": "created",
          "executionStatus": "active",
          "objective": "Remote stdio ゴール"
        }
      ],
      "tasks": []
    })
    .to_string(),
  )
  .expect("状態ファイルを書けます");

  let config_path = dir.path().join("taktdash.config.json");
  let config = json!({
    "mcpServers": {
      "mac-studio": {
        "command": "node",
        "args": [
          mock_script().display().to_string(),
          "--state",
          state_path.display().to_string(),
        ],
        "fileHost": "mac-studio",
      }
    },
    "servers": {
      "mac-studio": { "name": "Mac Studio", "kind": "Mac Studio" }
    },
    "projects": [
      {
        "name": "takt-dash",
        "server": "mac-studio",
        "about": "リモート stdio テスト用",
        "cwd": nonexistent_cwd.display().to_string(),
      }
    ],
    "intervalSeconds": 30,
    "thresholds": {
      "pendingDecisionStaleMinutes": 240,
      "runLogSilentMinutes": 10,
      "connectionFailureCount": 3,
      "connectionDelaySeconds": 120,
    },
    "sqlite": { "path": "data/taktdash.sqlite" },
  });
  std::fs::write(&config_path, config.to_string()).expect("設定を書けます");

  let store = Arc::new(StateStore::new(
    std::collections::BTreeMap::from([("mac-studio".to_owned(), server_meta())]),
    vec![project("takt-dash", &nonexistent_cwd)],
    thresholds(),
  ));
  let activity = Arc::new(ActivityStore::open_in_memory().expect("SQLite を開けます"));
  let (changes, _) = tokio::sync::broadcast::channel(16);
  let mut poller = Poller::new(config_path, activity, store.clone(), changes, McpClientRegistry::new());

  poller.read_cycle_once().await.expect("定期読み取りが完了します");
  let view = &store.project_views()[0];
  assert!(
    view.connected && view.goals.len() == 1,
    "Remote の stdio 子プロセスは存在しないローカル project.cwd を current_dir にせず起動・取得できること: connected={}, goals={}",
    view.connected,
    view.goals.len()
  );
}

// ============================================================================
// RED 項目 10（重4c）：所属世代切替時に ReportRegistry の旧世代別名を破棄する
// ============================================================================
#[tokio::test]
async fn red_10_host_change_invalidates_report_registry_aliases() {
  let state = json!({
    "goals": [],
    "tasks": [
      {
        "name": "task-1",
        "status": "running",
        "runSlug": "r1",
        "startedAt": "2026-12-01T01:00:00Z",
        "currentStep": "implement"
      }
    ],
    "runs": {
      "r1": {
        "runSlug": "r1",
        "workflow": WORKFLOW_REMOTE,
        "status": "running",
        "currentStep": "implement",
        "currentIteration": 1,
        "stepLogs": [],
        "reports": []
      }
    }
  });
  let harness = GrpcHarness::builder()
    .single_project(project("takt-dash", Path::new("/placeholder")), server_meta(), state)
    .http_read()
    .build();

  let project_dir = harness.project_dir();
  write_local_run_fixture(project_dir, "r1", WORKFLOW_LOCAL);
  let report_path = project_dir.join(".takt").join("runs").join("r1").join("reports").join("00-plan.md");
  std::fs::create_dir_all(report_path.parent().expect("reports 親ディレクトリ")).expect("reports を作れます");
  std::fs::write(&report_path, "# local plan\n").expect("ローカルレポートを書けます");

  let mut poller = Poller::new(
    harness.config_path().to_path_buf(),
    harness.activity.clone(),
    harness.store.clone(),
    harness.changes.clone(),
    harness.registry.clone(),
  );
  poller.read_cycle_once().await.expect("Local 周期が完了します");

  let server = grpc_harness::start_server(&harness).await;
  let mut client = grpc_harness::client(server.address).await;
  let detail = client
    .get_run_detail(GetRunDetailRequest { run_slug: "r1".to_owned() })
    .await
    .expect("Local の GetRunDetail が成功します")
    .into_inner();
  let published_name =
    detail.reports.first().expect("Local 世代で 00-plan.md が ReportRegistry に公開登録されます").filename.clone();

  // 同じ server ID・project・cwd のまま fileHost を削除（Local → Unknown）して再読み取りする。
  let mut config: Value =
    serde_json::from_str(&std::fs::read_to_string(harness.config_path()).expect("設定を読めます"))
      .expect("設定 JSON を解析できます");
  for entry in config["mcpServers"].as_object_mut().expect("mcpServers マップ").values_mut() {
    if let Some(obj) = entry.as_object_mut() {
      obj.remove("fileHost");
    }
  }
  std::fs::write(harness.config_path(), config.to_string()).expect("Unknown 設定を書けます");
  poller.read_cycle_once().await.expect("Unknown 周期が完了します");

  let result = client
    .get_run_content(GetRunContentRequest {
      run_slug: "r1".to_owned(),
      target:   Some(get_run_content_request::Target::ReportFilename(published_name)),
    })
    .await;
  let status = result.expect_err("所属切替後は旧 Local 世代の ReportRegistry 登録を破棄し 404 を返すこと");
  assert_eq!(
    status.code(),
    tonic::Code::NotFound,
    "旧世代の公開レポート名は MCP へ通さず固定 NOT_FOUND で拒否すること: got {:?} ({})",
    status.code(),
    status.message()
  );
  drop(client);
  server.stop().await;
}

// ============================================================================
// RED 項目 11（中1）：非 Local 経路でも GetRunDetail の期限超過を入口で拒否する
// ============================================================================
#[tokio::test]
async fn red_11_non_local_get_run_detail_rejects_expired_deadline() {
  let state = json!({
    "goals": [],
    "tasks": [
      {
        "name": "task-1",
        "status": "running",
        "runSlug": "r1",
        "startedAt": "2026-12-01T01:00:00Z"
      }
    ],
    "runs": {
      "r1": {
        "runSlug": "r1",
        "workflow": WORKFLOW_REMOTE,
        "status": "running",
        "currentStep": "implement",
        "currentIteration": 1,
        "stepLogs": [],
        "reports": []
      }
    }
  });
  let harness = GrpcHarness::builder()
    .single_project(project("takt-dash", Path::new("/placeholder")), server_meta(), state)
    .http_read()
    .without_file_host()
    .build();

  let mut poller = Poller::new(
    harness.config_path().to_path_buf(),
    harness.activity.clone(),
    harness.store.clone(),
    harness.changes.clone(),
    harness.registry.clone(),
  );
  poller.read_cycle_once().await.expect("定期読み取りが完了します");

  let server = grpc_harness::start_server_with_run_detail_budget(&harness, Duration::ZERO).await;
  let mut client = grpc_harness::client(server.address).await;
  let result = client.get_run_detail(GetRunDetailRequest { run_slug: "r1".to_owned() }).await;
  let status = result.expect_err("非 Local 経路でも期限超過の GetRunDetail は拒否すること");
  assert_eq!(status.code(), tonic::Code::DeadlineExceeded, "期限超過は DEADLINE_EXCEEDED を返すこと");
  assert!(
    status.metadata().get("x-takt-dash-failure").is_none(),
    "上流呼出前のローカル期限超過には upstream-slow を付けないこと"
  );
  drop(client);
  server.stop().await;
}

// ============================================================================
// 回帰テスト 12（Bugbot #1）：所属切替後に publish / publish_merging が走っても旧別名が復活しない
// ============================================================================
#[tokio::test]
async fn red_12_host_change_rotates_report_aliases_on_publish_and_publish_merging() {
  let state = json!({
    "goals": [],
    "tasks": [
      {
        "name": "task-1",
        "status": "running",
        "runSlug": "r1",
        "startedAt": "2026-12-01T01:00:00Z",
        "currentStep": "implement"
      }
    ],
    "runs": {
      "r1": {
        "runSlug": "r1",
        "workflow": WORKFLOW_REMOTE,
        "status": "running",
        "currentStep": "implement",
        "currentIteration": 1,
        "stepLogs": [],
        "reports": [
          { "filename": "00-plan.md", "sizeBytes": 16 }
        ]
      }
    }
  });
  let harness = GrpcHarness::builder()
    .single_project(project("takt-dash", Path::new("/placeholder")), server_meta(), state)
    .http_read()
    .build();

  let project_dir = harness.project_dir();
  write_local_run_fixture(project_dir, "r1", WORKFLOW_LOCAL);
  let report_path = project_dir.join(".takt").join("runs").join("r1").join("reports").join("00-plan.md");
  std::fs::create_dir_all(report_path.parent().expect("reports 親ディレクトリ")).expect("reports を作れます");
  std::fs::write(&report_path, "# local plan\n").expect("ローカルレポートを書けます");

  let mut poller = Poller::new(
    harness.config_path().to_path_buf(),
    harness.activity.clone(),
    harness.store.clone(),
    harness.changes.clone(),
    harness.registry.clone(),
  );
  poller.read_cycle_once().await.expect("Local 周期が完了します");

  let server = grpc_harness::start_server(&harness).await;
  let mut client = grpc_harness::client(server.address).await;
  let local_detail = client
    .get_run_detail(GetRunDetailRequest { run_slug: "r1".to_owned() })
    .await
    .expect("Local の GetRunDetail が成功します")
    .into_inner();
  assert_eq!(local_detail.file_host.as_deref(), Some("local"));
  let local_alias =
    local_detail.reports.first().expect("Local 世代で 00-plan.md の別名が発行されます").filename.clone();

  // 同じ server ID・project・cwd のまま fileHost を削除（Local → Unknown）して再読み取りする。
  let mut config: Value =
    serde_json::from_str(&std::fs::read_to_string(harness.config_path()).expect("設定を読めます"))
      .expect("設定 JSON を解析できます");
  for entry in config["mcpServers"].as_object_mut().expect("mcpServers マップ").values_mut() {
    if let Some(obj) = entry.as_object_mut() {
      obj.remove("fileHost");
    }
  }
  std::fs::write(harness.config_path(), config.to_string()).expect("Unknown 設定を書けます");
  poller.read_cycle_once().await.expect("Unknown 周期が完了します");

  // publish_merging（GetOverview）で旧 Local 世代の別名が復活しないこと。
  let overview = client.get_overview(GetOverviewRequest {}).await.expect("GetOverview が成功します").into_inner();
  let overview_proj = overview.projects.iter().find(|p| p.name == "takt-dash").expect("プロジェクトが返ります");
  assert_eq!(overview_proj.file_host.as_deref(), Some("unknown"));
  if let Some(run) = overview.runs.iter().find(|r| r.run_slug == "r1") {
    assert!(
      !run.reports.iter().any(|r| r.filename == local_alias),
      "publish_merging が旧 Local 世代の別名 {local_alias} を新世代へ復活させないこと: {:?}",
      run.reports
    );
  }

  // publish（GetRunDetail）でも旧 Local 世代の別名を再利用せず新規別名を発行すること。
  let unknown_detail = client
    .get_run_detail(GetRunDetailRequest { run_slug: "r1".to_owned() })
    .await
    .expect("Unknown の GetRunDetail が成功します")
    .into_inner();
  assert_eq!(unknown_detail.file_host.as_deref(), Some("unknown"));
  let unknown_alias =
    unknown_detail.reports.first().expect("Unknown 世代でも 00-plan.md の別名が発行されます").filename.clone();
  assert_ne!(unknown_alias, local_alias, "所属切替後の publish で旧 Local 世代の別名 {local_alias} を再利用しないこと");

  // 旧 Local 世代の別名による取得は引き続き 404 で拒否されること。
  let old_content = client
    .get_run_content(GetRunContentRequest {
      run_slug: "r1".to_owned(),
      target:   Some(get_run_content_request::Target::ReportFilename(local_alias)),
    })
    .await
    .expect_err("退役した旧 Local 世代の別名は取得できないこと");
  assert_eq!(old_content.code(), tonic::Code::NotFound);

  drop(client);
  server.stop().await;
}

// ============================================================================
// 回帰テスト 13（CodeRabbit #1）：Remote A → Remote B 切替時に v1 10秒キャッシュが混線しない
// ============================================================================
#[tokio::test]
async fn red_13_remote_v1_cache_isolated_across_host_change() {
  let state_a = json!({
    "goals": [],
    "tasks": [
      {
        "name": "task-1",
        "status": "running",
        "runSlug": "r1",
        "startedAt": "2026-12-01T01:00:00Z",
        "currentStep": "plan-remote-a"
      }
    ],
    "boundedStepLogs": {},
    "runs": {
      "r1": {
        "runSlug": "r1",
        "workflow": WORKFLOW_REMOTE,
        "status": "running",
        "currentStep": "plan-remote-a",
        "currentIteration": 1,
        "stepLogs": [
          {
            "index": 0,
            "step": "plan-remote-a",
            "persona": "architect",
            "iteration": 1,
            "status": "done",
            "timestamp": "2026-12-01T01:00:05Z"
          }
        ],
        "reports": []
      }
    }
  });
  let harness = GrpcHarness::builder()
    .single_project(project("takt-dash", Path::new("/placeholder")), server_meta(), state_a)
    .http_read()
    .build();

  // fileHost を "remote-a" へ設定する。
  let set_file_host = |host: &str| {
    let mut config: Value =
      serde_json::from_str(&std::fs::read_to_string(harness.config_path()).expect("設定を読めます"))
        .expect("設定 JSON を解析できます");
    for entry in config["mcpServers"].as_object_mut().expect("mcpServers マップ").values_mut() {
      if let Some(obj) = entry.as_object_mut() {
        obj.insert("fileHost".to_owned(), json!(host));
      }
    }
    std::fs::write(harness.config_path(), config.to_string()).expect("設定を書けます");
  };
  set_file_host("remote-a");

  let mut poller = Poller::new(
    harness.config_path().to_path_buf(),
    harness.activity.clone(),
    harness.store.clone(),
    harness.changes.clone(),
    harness.registry.clone(),
  );
  poller.read_cycle_once().await.expect("remote-a 周期が完了します");

  let server = grpc_harness::start_server(&harness).await;
  let mut client = grpc_harness::client(server.address).await;

  let res_a = client
    .get_run_updates(GetRunUpdatesRequest {
      run_slug:       "r1".to_owned(),
      epoch:          None,
      after_sequence: None,
      record_version: 1,
    })
    .await
    .expect("remote-a の v1 取得が成功します")
    .into_inner();
  assert!(
    res_a.records.iter().any(|r| r.iteration == Some(1)),
    "remote-a の iteration=1 が取得できます: {:?}",
    res_a.records
  );

  // 10 秒キャッシュ期間内に fileHost を remote-a → remote-b へ切り替え、モック応答も更新する。
  let state_b = json!({
    "goals": [],
    "tasks": [
      {
        "name": "task-1",
        "status": "running",
        "runSlug": "r1",
        "startedAt": "2026-12-01T01:00:00Z",
        "currentStep": "plan-remote-b"
      }
    ],
    "boundedStepLogs": {},
    "runs": {
      "r1": {
        "runSlug": "r1",
        "workflow": WORKFLOW_REMOTE,
        "status": "running",
        "currentStep": "plan-remote-b",
        "currentIteration": 2,
        "stepLogs": [
          {
            "index": 0,
            "step": "plan-remote-b",
            "persona": "architect",
            "iteration": 2,
            "status": "done",
            "timestamp": "2026-12-01T01:00:06Z"
          }
        ],
        "reports": []
      }
    }
  });
  let state_path = harness.config_path().parent().expect("親ディレクトリ").join("state.json");
  std::fs::write(&state_path, state_b.to_string()).expect("remote-b の状態を書けます");
  set_file_host("remote-b");
  poller.read_cycle_once().await.expect("remote-b 周期が完了します");

  let res_b = client
    .get_run_updates(GetRunUpdatesRequest {
      run_slug:       "r1".to_owned(),
      epoch:          None,
      after_sequence: None,
      record_version: 1,
    })
    .await
    .expect("remote-b の v1 取得が成功します")
    .into_inner();
  assert!(
    res_b.records.iter().any(|r| r.iteration == Some(2)),
    "remote-b の v1 取得が remote-a の 10 秒キャッシュを返さず remote-b の記録を返すこと: {:?}",
    res_b.records
  );
  assert!(
    !res_b.records.iter().any(|r| r.iteration == Some(1)),
    "remote-a の記録が remote-b へ混入しないこと: {:?}",
    res_b.records
  );

  drop(client);
  server.stop().await;
}
