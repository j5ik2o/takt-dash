//! issue #498：`pullRequest.state` の公開契約昇格・Remote/Unknown 一貫表示・
//! フェイルクローズ自動終了境界・PR 番号紐付け（#488 対策）の結合テスト。

mod common;

use std::{
  collections::BTreeMap,
  os::unix::fs::PermissionsExt,
  path::{Path, PathBuf},
  sync::{Arc, Mutex},
};

use chrono::Utc;
use common::*;
use serde_json::{json, Value};
use takt_dash_backend::{
  activity::ActivityStore,
  conversation::{ConversationPaths, ConversationReader},
  domain::{GoalId, PullRequestNumber, PullRequestState, RemoteHost, ServerHost},
  grpc::{ServiceDeps, TaktDashServiceImpl},
  mcp::McpClientRegistry,
  model::PendingDecisionFilter,
  poller::Poller,
  refresh::RefreshDemand,
  run_progress::ProjectRunLogs,
  store::{ConfirmedPullRequest, StateStore},
  takt_dash::v1::{
    takt_dash_service_server::TaktDashService, GetGoalsRequest, GetOverviewRequest,
    PullRequestState as ProtoPullRequestState,
  },
};

fn write_fake_gh(dir: &Path, state_file: &Path, log_file: &Path) -> PathBuf {
  let script = dir.join("fake-gh");
  let body = format!(
    "#!/bin/sh\n\
printf '%s %s\\n' \"$PWD\" \"$*\" >> \"{}\"\n\
spec=$(cat \"{}\")\n\
case \"$spec\" in\n\
  EXIT:*) exit \"${{spec#EXIT:}}\" ;;\n\
  *)\n\
    printf '{{\"state\":\"%s\"}}' \"$spec\"\n\
    exit 0\n\
    ;;\n\
esac\n",
    log_file.display(),
    state_file.display(),
  );
  std::fs::write(&script, body).expect("偽 gh を書けます");
  let mut perms = std::fs::metadata(&script).expect("偽 gh の権限を読めます").permissions();
  perms.set_mode(0o755);
  std::fs::set_permissions(&script, perms).expect("偽 gh に実行権限を付けられます");
  script
}

fn make_config(
  http_url: &str,
  http_token: &str,
  project_dir: &Path,
  file_host: Option<Value>,
  manager_calls: Option<&Path>,
) -> Value {
  let mut http_entry = json!({
    "type": "http",
    "url": http_url,
    "headers": { "Authorization": format!("Bearer {http_token}") },
  });
  if let Some(host) = file_host {
    http_entry["fileHost"] = host;
  }
  let mut mcp_servers = serde_json::Map::new();
  mcp_servers.insert("mac-mini".to_owned(), http_entry);
  let mut servers = serde_json::Map::new();
  servers.insert("mac-mini".to_owned(), json!({ "name": "Mac mini", "kind": "remote" }));
  let mut root = json!({
    "mcpServers": Value::Object(mcp_servers),
    "servers": Value::Object(servers),
    "projects": [
      {
        "name": "takt-dash",
        "about": "テスト用プロジェクト",
        "server": "mac-mini",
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
    "autoTerminateClosedGoals": true,
  });
  if let Some(calls) = manager_calls {
    root["mcpServers"]["manager"] = json!({
      "command": "node",
      "args": [
        mock_script().display().to_string(),
        "--state",
        project_dir.join("manager-state.json").display().to_string(),
        "--calls",
        calls.display().to_string(),
      ],
    });
    root["servers"]["manager"] = json!({ "name": "manager", "kind": "local" });
    root["managerServer"] = json!("manager");
  }
  root
}

fn recorded_manager_tools(path: &Path) -> Vec<String> {
  let Ok(text) = std::fs::read_to_string(path) else {
    return Vec::new();
  };
  text
    .lines()
    .filter_map(|line| serde_json::from_str::<Value>(line).ok())
    .filter_map(|v| v.get("name").and_then(Value::as_str).map(str::to_owned))
    .collect()
}

#[tokio::test]
async fn mcp_parse_goal_reads_pull_request_state_and_fails_closed_on_missing_or_unknown() {
  let dir = tempfile::tempdir().expect("一時ディレクトリを作れます");
  let state_path = dir.path().join("state.json");
  std::fs::write(
    &state_path,
    json!({
      "goals": [
        { "id": "g-open", "status": "awaiting_merge", "executionStatus": "active", "objective": "open", "pullRequest": { "number": 1, "url": "https://example.test/pr/1", "state": "open" } },
        { "id": "g-closed", "status": "awaiting_merge", "executionStatus": "active", "objective": "closed", "pullRequest": { "number": 2, "url": "https://example.test/pr/2", "state": "closed" } },
        { "id": "g-merged", "status": "awaiting_merge", "executionStatus": "active", "objective": "merged", "pullRequest": { "number": 3, "url": "https://example.test/pr/3", "state": "merged" } },
        { "id": "g-upper", "status": "awaiting_merge", "executionStatus": "active", "objective": "upper", "pullRequest": { "number": 4, "url": "https://example.test/pr/4", "state": "OPEN" } },
        { "id": "g-missing", "status": "awaiting_merge", "executionStatus": "active", "objective": "missing", "pullRequest": { "number": 5, "url": "https://example.test/pr/5" } },
        { "id": "g-null", "status": "awaiting_merge", "executionStatus": "active", "objective": "null", "pullRequest": { "number": 6, "url": "https://example.test/pr/6", "state": null } },
        { "id": "g-unknown", "status": "awaiting_merge", "executionStatus": "active", "objective": "unknown", "pullRequest": { "number": 7, "url": "https://example.test/pr/7", "state": "draft" } },
        { "id": "g-nonstring", "status": "awaiting_merge", "executionStatus": "active", "objective": "nonstring", "pullRequest": { "number": 8, "url": "https://example.test/pr/8", "state": 42 } },
        { "id": "g-nonumber", "status": "awaiting_merge", "executionStatus": "active", "objective": "nonumber", "pullRequest": { "url": "https://example.test/pr/9", "state": "closed" } }
      ],
      "tasks": []
    })
    .to_string(),
  )
  .expect("状態ファイルを書けます");

  let mut client = mock_client(mock_config(dir.path(), &state_path, None));
  let run_logs = Arc::new(Mutex::new(ProjectRunLogs::new(dir.path().to_path_buf())));
  let snapshot =
    tool_set(&mut client, dir.path()).read_snapshot(None, &run_logs).await.expect("全ゴールを解析できます");
  let by_id: BTreeMap<&str, Option<PullRequestState>> =
    snapshot.goals.iter().map(|g| (g.goal_id.as_str(), g.pull_request_state)).collect();

  assert_eq!(by_id.get("g-open"), Some(&Some(PullRequestState::Open)));
  assert_eq!(by_id.get("g-closed"), Some(&Some(PullRequestState::Closed)));
  assert_eq!(by_id.get("g-merged"), Some(&Some(PullRequestState::Merged)));
  assert_eq!(by_id.get("g-upper"), Some(&Some(PullRequestState::Open)));
  assert_eq!(by_id.get("g-missing"), Some(&None));
  assert_eq!(by_id.get("g-null"), Some(&None));
  assert_eq!(by_id.get("g-unknown"), Some(&None));
  assert_eq!(by_id.get("g-nonstring"), Some(&None));
  assert_eq!(by_id.get("g-nonumber"), Some(&None));
  client.shutdown().await;
}

#[tokio::test]
async fn remote_host_corrects_display_and_exposes_proto_state_without_gh_or_auto_termination() {
  let dir = tempfile::tempdir().expect("一時ディレクトリを作れます");
  let project_dir = dir.path().join("project");
  std::fs::create_dir_all(&project_dir).expect("project_dir を作れます");
  std::fs::write(project_dir.join("manager-state.json"), json!({ "goals": [], "tasks": [] }).to_string())
    .expect("manager state を書けます");

  let state_path = dir.path().join("state.json");
  std::fs::write(
    &state_path,
    json!({
      "goals": [
        {
          "id": "g-closed",
          "status": "awaiting_merge",
          "executionStatus": "aborted",
          "objective": "Remote で閉じた PR",
          "pullRequest": { "number": 42, "url": "https://example.test/pr/42", "state": "closed" }
        },
        {
          "id": "g-open",
          "status": "awaiting_merge",
          "executionStatus": "active",
          "objective": "Remote で開いている PR",
          "pullRequest": { "number": 43, "url": "https://example.test/pr/43", "state": "open" }
        },
        {
          "id": "g-unknown",
          "status": "awaiting_merge",
          "executionStatus": "aborted",
          "objective": "Remote で状態欠損の PR",
          "pullRequest": { "number": 44, "url": "https://example.test/pr/44", "state": "draft" }
        }
      ],
      "tasks": []
    })
    .to_string(),
  )
  .expect("状態ファイルを書けます");

  let http = HttpMockServer::start(&state_path, None);
  let gh_state = dir.path().join("gh-state");
  std::fs::write(&gh_state, "CLOSED").expect("gh state を書けます");
  let gh_log = dir.path().join("gh.log");
  let fake_gh = write_fake_gh(dir.path(), &gh_state, &gh_log);
  let manager_calls = dir.path().join("manager-calls.jsonl");

  let config_path = dir.path().join("taktdash.config.json");
  std::fs::write(
    &config_path,
    make_config(
      http.url(),
      http.token(),
      &project_dir,
      Some(json!({ "remote": "mac-mini-remote" })),
      Some(&manager_calls),
    )
    .to_string(),
  )
  .expect("設定ファイルを書けます");

  let mut proj = project("takt-dash", &project_dir);
  proj.host = ServerHost::Remote(RemoteHost::try_from("mac-mini-remote").expect("有効な RemoteHost"));
  let store =
    Arc::new(StateStore::new(BTreeMap::from([("mac-mini".to_owned(), server_meta())]), vec![proj], thresholds()));
  let activity = Arc::new(ActivityStore::open_in_memory().expect("SQLite を開けます"));
  let (changes, _) = tokio::sync::broadcast::channel(16);
  let mut poller =
    Poller::new(config_path.clone(), activity.clone(), store.clone(), changes.clone(), McpClientRegistry::new())
      .with_gh_program(fake_gh);

  poller.read_cycle_once().await.expect("定期読み取りが完了します");

  // 1. Remote ではローカル gh を 0 回、自動終了書き込みもフェイルクローズで 0 回（H1）
  assert!(!gh_log.exists(), "Remote 接続先ではローカル gh を起動しません");
  assert!(
    recorded_manager_tools(&manager_calls).is_empty(),
    "上流鮮度契約の固定前は Remote で takt_finish_goal を発火しません"
  );

  // 2. 表示補正：CLOSED は判断待ちから除外され、OPEN と未知値（draft → None）は残る
  let decisions = store.pending_decisions(Utc::now(), PendingDecisionFilter::AwaitingMerge);
  let decision_ids: Vec<&str> = decisions.iter().filter_map(|d| d.goal_id.as_ref().map(GoalId::as_str)).collect();
  assert_eq!(decision_ids, vec!["g-open", "g-unknown"]);

  // 3. gRPC（GetOverview / GetGoals）に PullRequest.state が一貫して載る
  let (_shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
  let service = TaktDashServiceImpl::new(ServiceDeps {
    store:          store.clone(),
    activity:       activity.clone(),
    config_path:    config_path.clone(),
    conversation:   Arc::new(ConversationReader::new(ConversationPaths::new(
      dir.path().to_path_buf(),
      dir.path().join("opencode.db"),
    ))),
    changes:        changes.clone(),
    shutdown:       shutdown_rx,
    registry:       McpClientRegistry::new(),
    refresh_demand: RefreshDemand::new(),
  });
  let goals_resp =
    service.get_goals(tonic::Request::new(GetGoalsRequest {})).await.expect("GetGoals が成功します").into_inner();
  let pr_states: BTreeMap<String, i32> =
    goals_resp.goals.into_iter().filter_map(|g| g.pull_request.map(|pr| (g.goal_id, pr.state))).collect();
  assert_eq!(pr_states.get("g-closed"), Some(&(ProtoPullRequestState::Closed as i32)));
  assert_eq!(pr_states.get("g-open"), Some(&(ProtoPullRequestState::Open as i32)));
  assert_eq!(pr_states.get("g-unknown"), Some(&(ProtoPullRequestState::Unspecified as i32)));

  let overview = service
    .get_overview(tonic::Request::new(GetOverviewRequest {}))
    .await
    .expect("GetOverview が成功します")
    .into_inner();
  let decision_states: BTreeMap<String, i32> =
    overview.pending_decisions.into_iter().filter_map(|d| Some((d.goal_id?, d.pull_request?.state))).collect();
  assert_eq!(decision_states.get("g-open"), Some(&(ProtoPullRequestState::Open as i32)));
  assert_eq!(decision_states.get("g-unknown"), Some(&(ProtoPullRequestState::Unspecified as i32)));

  poller.shutdown().await;
}

#[tokio::test]
async fn local_host_mcp_fallback_corrects_display_without_firing_auto_termination_when_gh_fails() {
  let dir = tempfile::tempdir().expect("一時ディレクトリを作れます");
  let project_dir = dir.path().join("project");
  std::fs::create_dir_all(&project_dir).expect("project_dir を作れます");
  std::fs::write(project_dir.join("manager-state.json"), json!({ "goals": [], "tasks": [] }).to_string())
    .expect("manager state を書けます");

  let state_path = dir.path().join("state.json");
  std::fs::write(
    &state_path,
    json!({
      "goals": [
        {
          "id": "g-local-fallback",
          "status": "awaiting_merge",
          "executionStatus": "aborted",
          "objective": "gh 失敗だが MCP は closed",
          "pullRequest": { "number": 55, "url": "https://example.test/pr/55", "state": "closed" }
        }
      ],
      "tasks": []
    })
    .to_string(),
  )
  .expect("状態ファイルを書けます");

  let http = HttpMockServer::start(&state_path, None);
  let gh_state = dir.path().join("gh-state");
  std::fs::write(&gh_state, "EXIT:1").expect("gh 失敗を書けます");
  let gh_log = dir.path().join("gh.log");
  let fake_gh = write_fake_gh(dir.path(), &gh_state, &gh_log);
  let manager_calls = dir.path().join("manager-calls.jsonl");

  let config_path = dir.path().join("taktdash.config.json");
  std::fs::write(
    &config_path,
    make_config(http.url(), http.token(), &project_dir, Some(json!("local")), Some(&manager_calls)).to_string(),
  )
  .expect("設定ファイルを書けます");

  let mut proj = project("takt-dash", &project_dir);
  proj.host = ServerHost::Local;
  let store =
    Arc::new(StateStore::new(BTreeMap::from([("mac-mini".to_owned(), server_meta())]), vec![proj], thresholds()));
  let activity = Arc::new(ActivityStore::open_in_memory().expect("SQLite を開けます"));
  let (changes, _) = tokio::sync::broadcast::channel(16);
  let mut poller =
    Poller::new(config_path, activity, store.clone(), changes, McpClientRegistry::new()).with_gh_program(fake_gh);

  poller.read_cycle_once().await.expect("定期読み取りが完了します");

  // gh 失敗でも MCP 補完で表示補正は効くが、gh 直接確認が取れないため自動終了は発火しない（H1）
  let decisions = store.pending_decisions(Utc::now(), PendingDecisionFilter::AwaitingMerge);
  assert!(decisions.is_empty(), "MCP 補完の CLOSED で判断待ち表示補正は効きます");
  assert!(
    recorded_manager_tools(&manager_calls).is_empty(),
    "gh が確認できない間は MCP 由来のみで takt_finish_goal を発火しません"
  );
  poller.shutdown().await;
}

#[test]
fn closed_record_for_old_pr_number_does_not_suppress_new_pr_on_same_goal() {
  // #488 / #498 M2：同一ゴールで PR #12 の CLOSED が記録された後、PR #13 へ切り替わったときに
  // 旧 PR #12 の CLOSED が PR #13 を隠したり状態を漏洩したりしないこと。
  let store = StateStore::new(
    BTreeMap::from([("mac-mini".to_owned(), server_meta())]),
    vec![project("takt-dash", Path::new("/abs/takt-dash"))],
    thresholds(),
  );
  let goal_id = GoalId::try_from("g1").expect("有効なゴール ID");
  let pr12 = PullRequestNumber::try_from(12).expect("有効な PR 番号");

  store.record_pull_request(
    "takt-dash",
    goal_id.clone(),
    Some(ConfirmedPullRequest { number: pr12, state: PullRequestState::Closed }),
  );
  let mut new_pr_goal = merge_goal("g1", 13);
  new_pr_goal.pull_request_state = Some(PullRequestState::Open);
  store.record_success("takt-dash", snapshot(vec![new_pr_goal], vec![], vec![], vec![], vec![]), Utc::now());

  let decisions = store.pending_decisions(Utc::now(), PendingDecisionFilter::AwaitingMerge);
  assert_eq!(decisions.len(), 1, "PR #12 の CLOSED で新 PR #13 が判断待ちから消えません");
  assert_eq!(decisions[0].pull_request_number, Some(PullRequestNumber::try_from(13).expect("有効")));
  assert_eq!(
    decisions[0].pull_request_state,
    Some(PullRequestState::Open),
    "新 PR #13 の状態は旧 PR #12 の CLOSED に上書きされず OPEN になります"
  );
}
