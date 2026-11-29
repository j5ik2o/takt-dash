//! 試作（#40。マージしない）：tasks.yaml の鍵で takt_list_tasks を省く読みの確かめ。
//!
//! 鍵が同じで落ち着いていれば省く、rename の書き込み・同じ大きさの上書き・落ち着く前・
//! `intervalSeconds` ごとの全部読みでは読む、を mock の HTTP の takt-mcp で見る。

mod common;

use std::{
  collections::BTreeMap,
  io::Write,
  path::{Path, PathBuf},
  sync::Arc,
  time::Duration,
};

use common::*;
use serde_json::{json, Value};
use takt_dash_backend::{
  activity::ActivityStore,
  config::Thresholds,
  domain::{SilentMinutes, StaleMinutes},
  mcp::McpClientRegistry,
  poller::Poller,
  refresh::{Attempt, RefreshDemand, ScreenId},
  store::StateStore,
};

fn write_json(path: &Path, value: &Value) {
  std::fs::write(path, value.to_string()).expect("JSON ファイルを書けます");
}

fn state(tasks: Value) -> Value {
  json!({ "goals": [], "tasks": tasks })
}

/// ゴール g1 を持つ状態（ローカルに .takt/goals/g1 を置いた後。写しの確かめはゴールの ID
/// も比べる）。
fn state_with_g1(tasks: Value) -> Value {
  json!({ "goals": [ { "id": "g1", "status": "created", "executionStatus": "active", "objective": "g1", "integrationBranch": "takt/g1" } ], "tasks": tasks })
}

/// takt と同じく、一時ファイルへ書いて rename で置き換える。
fn write_atomic(path: &Path, content: &str) {
  let temporary = path.with_file_name(format!(".tasks.yaml.{}.tmp", std::process::id()));
  let mut file = std::fs::File::create(&temporary).expect("一時ファイルを作れます");
  file.write_all(content.as_bytes()).expect("書けます");
  file.sync_all().expect("fsync できます");
  std::fs::rename(&temporary, path).expect("rename できます");
}

/// 同じ inode へ上書きする（エディタの書き方の一つ）。
fn write_in_place(path: &Path, content: &str) {
  let mut file = std::fs::OpenOptions::new().write(true).truncate(true).open(path).expect("開けます");
  file.write_all(content.as_bytes()).expect("書けます");
}

fn list_tasks_calls(server: &HttpMockServer) -> usize {
  server.recorded_calls().iter().filter(|call| call["name"] == "takt_list_tasks").count()
}

fn list_goals_calls(server: &HttpMockServer) -> usize {
  server.recorded_calls().iter().filter(|call| call["name"] == "takt_list_goals").count()
}

fn task_names(store: &StateStore) -> Vec<String> {
  store
    .slot("takt-dash")
    .and_then(|slot| slot.snapshot)
    .map(|snapshot| snapshot.tasks.iter().map(|task| task.name.as_str().to_owned()).collect())
    .unwrap_or_default()
}

#[tokio::test]
async fn tasks_and_goals_keys_skip_and_upgrade_as_designed() {
  let directory = tempfile::tempdir().expect("一時ディレクトリを作れます");
  let state_path = directory.path().join("state.json");
  write_json(&state_path, &state(json!([{ "name": "t1", "status": "pending" }])));
  let server = HttpMockServer::start(&state_path, None);
  let project_dir = directory.path().join("takt-dash");
  std::fs::create_dir_all(project_dir.join(".takt")).unwrap();
  let cwd = std::fs::canonicalize(&project_dir).unwrap();
  let tasks_yaml = cwd.join(".takt").join("tasks.yaml");
  write_atomic(&tasks_yaml, "tasks:\n  - name: t1\n    status: pending\n");
  let config_path = directory.path().join("taktdash.config.json");
  write_json(
    &config_path,
    &json!({
      "mcpServers": { "mac-mini-read": { "type": "http", "url": server.url(), "headers": { "Authorization": format!("Bearer {}", server.token()) } } },
      "servers": { "mac-mini-read": { "name": "j5ik2o-mac-mini", "kind": "Mac mini", "concurrency": 4 } },
      "projects": [ { "name": "takt-dash", "server": "mac-mini-read", "writeServer": "mac-mini-read", "about": "", "cwd": cwd.display().to_string() } ],
      "intervalSeconds": 8,
      "thresholds": { "pendingDecisionStaleMinutes": 240, "runLogSilentMinutes": 10 },
      "sqlite": { "path": "data/taktdash.sqlite" },
      "autoTerminateClosedGoals": false,
    }),
  );
  let mode_file: PathBuf = directory.path().join("proto-mode");
  std::fs::write(&mode_file, "fastskip").unwrap();
  std::env::set_var("TAKTDASH_PROTO_MODE_FILE", &mode_file);
  let mut servers = BTreeMap::new();
  servers.insert("mac-mini-read".to_owned(), server_meta());
  let store = Arc::new(StateStore::new(servers, vec![common::project("takt-dash", &cwd)], Thresholds {
    pending_decision_stale_minutes: StaleMinutes::try_from(240).unwrap(),
    run_log_silent_minutes:         SilentMinutes::try_from(10).unwrap(),
    connection_failure_count:       3,
    connection_delay_seconds:       120,
  }));
  let activity = Arc::new(ActivityStore::open(&directory.path().join("events.sqlite")).unwrap());
  let (changes, _) = tokio::sync::broadcast::channel(16);
  let demand = RefreshDemand::new();
  let guard = demand
    .acquire(
      ScreenId::try_from("0123456789abcdef0123456789abcdef").unwrap(),
      Attempt::try_from(1).unwrap(),
      Duration::from_secs(1),
      tokio::time::Instant::now(),
    )
    .unwrap();
  let mut poller = Poller::new(config_path, activity, store.clone(), changes, McpClientRegistry::new())
    .with_refresh_demand(demand.clone());
  macro_rules! cycle {
    ($label:expr) => {{
      demand.touch(&guard, Duration::from_secs(1), tokio::time::Instant::now()).unwrap();
      let report = poller.read_cycle_once().await.expect($label);
      assert_eq!(report.projects_failed, 0, "{}", $label);
    }};
  }
  tokio::time::sleep(Duration::from_millis(2100)).await;

  // 1. 初回は全部読み（takt_list_tasks を呼ぶ）。鍵は落ち着いている。
  cycle!("初回");
  assert_eq!((list_tasks_calls(&server), list_goals_calls(&server)), (1, 1), "初回は全部読み");
  // 2. 速い段で鍵が同じ → 省く。ゴールの一覧も読まない。
  cycle!("2 回目");
  assert_eq!((list_tasks_calls(&server), list_goals_calls(&server)), (1, 1), "鍵が同じなら takt_list_tasks を省く");

  // 3. 同じ中身を rename で書き直す（takt の空の claim）→ stat は変わるが中身が同じなので省く。
  write_atomic(&tasks_yaml, "tasks:\n  - name: t1\n    status: pending\n");
  cycle!("同じ中身の書き直し");
  assert_eq!(list_tasks_calls(&server), 1, "中身が同じなら省く");

  // 4. rename で違う中身を書く（同じ大きさ）→ 読む。次の周期は落ち着く前でも中身が同じなので省く。
  write_json(&state_path, &state(json!([{ "name": "t2", "status": "pending" }])));
  write_atomic(&tasks_yaml, "tasks:\n  - name: t2\n    status: pending\n");
  cycle!("rename の後");
  assert_eq!(list_tasks_calls(&server), 2, "中身が変わったので読む");
  assert_eq!(task_names(&store), vec!["t2"]);
  cycle!("落ち着く前");
  assert_eq!(list_tasks_calls(&server), 2, "stat は落ち着いていないが中身が同じなので省く");

  // 5. 同じ inode に同じ大きさで上書き → 読む。
  write_json(&state_path, &state(json!([{ "name": "t3", "status": "pending" }])));
  write_in_place(&tasks_yaml, "tasks:\n  - name: t3\n    status: pending\n");
  cycle!("上書きの後");
  assert_eq!(list_tasks_calls(&server), 3, "中身が変わったので読む");
  assert_eq!(task_names(&store), vec!["t3"]);

  // 6. goal.json ができる → 速い段を全部読みに上げる（takt_list_goals を呼ぶ）。tasks
  //    は省いたまま。
  write_json(&state_path, &state_with_g1(json!([{ "name": "t3", "status": "pending" }])));
  std::fs::create_dir_all(cwd.join(".takt").join("goals").join("g1")).unwrap();
  std::fs::write(cwd.join(".takt").join("goals").join("g1").join("goal.json"), "{}").unwrap();
  let goals_before = list_goals_calls(&server);
  cycle!("goal.json の後");
  assert_eq!(list_goals_calls(&server), goals_before + 1, "goal.json の鍵が変わったので上げる");
  assert_eq!(list_tasks_calls(&server), 3, "tasks.yaml は変わらないので省く");
  tokio::time::sleep(Duration::from_millis(2100)).await;
  cycle!("goal.json の鍵が落ち着く");
  cycle!("goal.json が変わらない");
  assert_eq!(list_goals_calls(&server), goals_before + 1, "落ち着く前の記録は中身を比べ、同じなら上げ直さない（軽3）");

  // 7. 逃げ道：tasks.yaml を変えずに mock の状態だけを変えると、takt_list_tasks を読んだ全部読みの
  //    開始から intervalSeconds（8
  //    秒）以上たって始まる全部読みで現れる。上げた周期は起点を進めない。
  let before = list_tasks_calls(&server);
  write_json(&state_path, &state_with_g1(json!([{ "name": "t4", "status": "pending" }])));
  cycle!("鍵は同じ");
  assert_eq!(list_tasks_calls(&server), before, "鍵が同じなので省く（tasks.yaml の外の変化はまだ見えない）");
  assert_eq!(task_names(&store), vec!["t3"]);
  tokio::time::sleep(Duration::from_secs(8)).await;
  cycle!("逃げ道");
  assert_eq!(list_tasks_calls(&server), before + 1, "intervalSeconds ごとに必ず読む");
  assert_eq!(task_names(&store), vec!["t4"]);
  // ローカルの tasks.yaml（t3）と takt の答え（t4）が合わないので鍵を記録せず、次も読む。
  cycle!("合わない");
  assert_eq!(list_tasks_calls(&server), before + 2, "ローカルと合わなければ省かない");

  // 6. 試作を切ると毎周期読む。
  std::fs::write(&mode_file, "off").unwrap();
  let before = list_tasks_calls(&server);
  cycle!("切った後");
  cycle!("切った後 2");
  assert_eq!(list_tasks_calls(&server), before + 2);
  poller.shutdown().await;
}
