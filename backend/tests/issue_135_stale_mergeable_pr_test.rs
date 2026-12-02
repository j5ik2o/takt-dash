//! issue #135：マージ可能なプルリクエストの滞留検知・Local 限定 gh api graphql・
//! Remote/Unknown フェイルクローズ・閾値設定・ホスト切替破棄の結合テスト。

mod common;

use std::{
  collections::BTreeMap,
  os::unix::fs::PermissionsExt,
  path::{Path, PathBuf},
  sync::Arc,
  time::Duration,
};

use chrono::{TimeZone, Utc};
use common::*;
use serde_json::{json, Value};
use takt_dash_backend::{
  activity::ActivityStore, config::load_config, mcp::McpClientRegistry, poller::Poller, store::StateStore,
};

fn write_fake_graphql_gh(dir: &Path, response_file: &Path, log_file: &Path) -> PathBuf {
  let script = dir.join("fake-gh");
  let body = format!(
    "#!/bin/sh\n\
printf '%s|%s|%s\\n' \"$PWD\" \"${{GH_REPO:-UNSET}}\" \"$1\" >> \"{}\"\n\
if [ \"$1\" = \"api\" ]; then\n\
  cat \"{}\"\n\
  exit 0\n\
fi\n\
printf '{{\"state\":\"OPEN\"}}'\n",
    log_file.display(),
    response_file.display(),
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
  stale_min: Option<u32>,
) -> Value {
  let mut http_entry = json!({
    "type": "http",
    "url": http_url,
    "headers": { "Authorization": format!("Bearer {http_token}") },
  });
  if let Some(host) = file_host {
    http_entry["fileHost"] = host;
  }
  let mut thresholds = json!({
    "pendingDecisionStaleMinutes": 240,
    "runLogSilentMinutes": 10,
    "connectionFailureCount": 3,
    "connectionDelaySeconds": 120,
  });
  if let Some(min) = stale_min {
    thresholds["mergeablePrStaleMinutes"] = json!(min);
  }
  json!({
    "mcpServers": { "mac-mini": http_entry },
    "servers": { "mac-mini": { "name": "Mac mini", "kind": "local" } },
    "projects": [
      {
        "name": "takt-dash",
        "about": "テスト用プロジェクト",
        "server": "mac-mini",
        "cwd": project_dir.display().to_string(),
      }
    ],
    "intervalSeconds": 30,
    "thresholds": thresholds,
    "sqlite": { "path": "taktdash.sqlite" },
  })
}

fn clean_graphql_response(number: i64, oid: &str) -> String {
  json!({
    "data": {
      "rateLimit": { "cost": 15, "remaining": 4900, "resetAt": "2026-12-02T14:00:00Z" },
      "repository": {
        "pullRequests": {
          "pageInfo": { "hasNextPage": false, "endCursor": null },
          "nodes": [{
            "number": number,
            "url": format!("https://github.com/j5ik2o/takt-dash/pull/{number}"),
            "title": "fix: mergeable PR",
            "state": "OPEN",
            "isDraft": false,
            "mergeable": "MERGEABLE",
            "mergeStateStatus": "CLEAN",
            "headRefOid": oid,
            "reviewThreads": {
              "pageInfo": { "hasNextPage": false },
              "nodes": []
            },
            "commits": {
              "nodes": [{
                "commit": {
                  "oid": oid,
                  "statusCheckRollup": { "state": "SUCCESS" }
                }
              }]
            }
          }]
        }
      }
    }
  })
  .to_string()
}

#[tokio::test]
async fn local_project_detects_stale_mergeable_pr_after_threshold_and_clears_on_remote_switch() {
  let dir = tempfile::tempdir().expect("一時ディレクトリを作れます");
  let project_dir = dir.path().join("project");
  std::fs::create_dir_all(&project_dir).unwrap();
  let response_file = dir.path().join("graphql.json");
  let log_file = dir.path().join("gh.log");
  std::fs::write(&response_file, clean_graphql_response(131, "05b8306")).unwrap();
  let fake_gh = write_fake_graphql_gh(dir.path(), &response_file, &log_file);

  let state_path = dir.path().join("state.json");
  std::fs::write(&state_path, json!({ "goals": [], "tasks": [], "runs": [] }).to_string()).unwrap();
  let http = HttpMockServer::start(&state_path, None);
  let config_path = dir.path().join("config.json");
  std::fs::write(
    &config_path,
    make_config(http.url(), http.token(), &project_dir, Some(json!("local")), None).to_string(),
  )
  .unwrap();

  let loaded = load_config(&config_path).expect("設定を読み込めます");
  assert_eq!(loaded.thresholds.mergeable_pr_stale_minutes.get(), 30);

  let activity = Arc::new(ActivityStore::open(&loaded.sqlite_path).unwrap());
  let store = Arc::new(StateStore::new(BTreeMap::new(), Vec::new(), loaded.thresholds));
  let (tx, mut rx) = tokio::sync::broadcast::channel(16);
  let mut poller = Poller::new(config_path.clone(), activity, store.clone(), tx, McpClientRegistry::new())
    .with_gh_program(fake_gh)
    .with_pr_readiness_interval(Duration::ZERO);

  let t0 = Utc.with_ymd_and_hms(2026, 12, 2, 10, 0, 0).unwrap();
  poller.read_cycle_once_at(t0).await.expect("1 回目の周期に成功します");
  assert!(store.stale_mergeable_prs(t0).is_empty(), "初回直後は 30 分未満のため滞留になりません");
  let _ = rx.try_recv();

  // 30 分後に閾値を跨ぎ、StoreSignature 変化で通知が飛ぶ
  let t1 = t0 + chrono::Duration::minutes(30);
  poller.read_cycle_once_at(t1).await.expect("2 回目の周期に成功します");
  let stale = store.stale_mergeable_prs(t1);
  assert_eq!(stale.len(), 1);
  assert_eq!(stale[0].number.get(), 131);
  assert_eq!(stale[0].mergeable_since, t0);
  assert!(rx.try_recv().is_ok(), "滞留化サイクルで WatchState 変化通知が出ます");

  // Local → Remote へ切り替えると即座に追跡が破棄され、ローカル gh は呼ばれない
  std::fs::write(
    &config_path,
    make_config(http.url(), http.token(), &project_dir, Some(json!("remote-host")), Some(15)).to_string(),
  )
  .unwrap();
  let calls_before = std::fs::read_to_string(&log_file).unwrap_or_default().lines().count();
  let t2 = t1 + chrono::Duration::minutes(5);
  poller.read_cycle_once_at(t2).await.expect("Remote 切替周期に成功します");
  assert!(store.stale_mergeable_prs(t2).is_empty());
  let calls_after = std::fs::read_to_string(&log_file).unwrap_or_default().lines().count();
  assert_eq!(calls_before, calls_after, "Remote 切替後はローカル gh を一切起動しません");
}

#[tokio::test]
async fn remote_and_unknown_projects_never_invoke_local_gh() {
  for file_host in [Some(json!("remote-mac")), None] {
    let dir = tempfile::tempdir().expect("一時ディレクトリを作れます");
    let project_dir = dir.path().join("project");
    std::fs::create_dir_all(&project_dir).unwrap();
    let response_file = dir.path().join("graphql.json");
    let log_file = dir.path().join("gh.log");
    std::fs::write(&response_file, clean_graphql_response(200, "abc123")).unwrap();
    let fake_gh = write_fake_graphql_gh(dir.path(), &response_file, &log_file);

    let state_path = dir.path().join("state.json");
    std::fs::write(&state_path, json!({ "goals": [], "tasks": [], "runs": [] }).to_string()).unwrap();
    let http = HttpMockServer::start(&state_path, None);
    let config_path = dir.path().join("config.json");
    std::fs::write(&config_path, make_config(http.url(), http.token(), &project_dir, file_host, Some(0)).to_string())
      .unwrap();

    let loaded = load_config(&config_path).unwrap();
    let activity = Arc::new(ActivityStore::open(&loaded.sqlite_path).unwrap());
    let store = Arc::new(StateStore::new(BTreeMap::new(), Vec::new(), loaded.thresholds));
    let (tx, _rx) = tokio::sync::broadcast::channel(16);
    let mut poller = Poller::new(config_path, activity, store.clone(), tx, McpClientRegistry::new())
      .with_gh_program(fake_gh)
      .with_pr_readiness_interval(Duration::ZERO);

    let t0 = Utc.with_ymd_and_hms(2026, 12, 2, 10, 0, 0).unwrap();
    poller.read_cycle_once_at(t0).await.unwrap();
    assert!(store.stale_mergeable_prs(t0).is_empty());
    assert!(!log_file.exists(), "Remote / Unknown ではローカル gh を 0 回に保つ必要があります");
  }
}
