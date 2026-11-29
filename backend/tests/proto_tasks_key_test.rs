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
async fn tasks_key_skips_only_while_the_file_is_unchanged_and_settled() {
  let directory = tempfile::tempdir().expect("一時ディレクトリを作れます");
  let state_path = directory.path().join("state.json");
  write_json(&state_path, &state(json!([{ "name": "t1", "status": "pending" }])));
  let server = HttpMockServer::start(&state_path, None);
  let project_dir = directory.path().join("takt-dash");
  std::fs::create_dir_all(project_dir.join(".takt")).unwrap();
  let cwd = std::fs::canonicalize(&project_dir).unwrap();
  let tasks_yaml = cwd.join(".takt").join("tasks.yaml");
  write_atomic(&tasks_yaml, "tasks:\n  - name: t1\n");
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

  // 3. rename で書く（同じ大きさ）→ 読む。落ち着く前の鍵は次の周期で使わない。
  write_json(&state_path, &state(json!([{ "name": "t2", "status": "pending" }])));
  write_atomic(&tasks_yaml, "tasks:\n  - name: t2\n");
  cycle!("rename の後");
  assert_eq!(list_tasks_calls(&server), 2, "rename で inode が変わったので読む");
  assert_eq!(task_names(&store), vec!["t2"]);
  cycle!("落ち着く前");
  assert_eq!(list_tasks_calls(&server), 3, "記録した鍵が落ち着く前に取ったものなので読む");
  tokio::time::sleep(Duration::from_millis(2100)).await;
  cycle!("落ち着いた後の 1 回目");
  assert_eq!(list_tasks_calls(&server), 4, "記録した鍵がまだ落ち着く前のもの");
  cycle!("落ち着いた後の 2 回目");
  assert_eq!(list_tasks_calls(&server), 4, "落ち着いた鍵が同じなので省く");

  // 4. 同じ inode に同じ大きさで上書き → 読む。
  write_json(&state_path, &state(json!([{ "name": "t3", "status": "pending" }])));
  write_in_place(&tasks_yaml, "tasks:\n  - name: t3\n");
  cycle!("上書きの後");
  assert_eq!(list_tasks_calls(&server), 5, "mtime・ctime が変わったので読む");
  assert_eq!(task_names(&store), vec!["t3"]);

  // 5. 逃げ道：鍵が同じでも、前の全部読みから intervalSeconds（8 秒）たてば全部読む。 mock
  //    の状態だけを変え（tasks.yaml は変えない）、intervalSeconds の後に現れることを見る。
  tokio::time::sleep(Duration::from_millis(2100)).await;
  cycle!("落ち着かせる");
  cycle!("省く");
  let before = list_tasks_calls(&server);
  write_json(&state_path, &state(json!([{ "name": "t4", "status": "pending" }])));
  cycle!("鍵は同じ");
  assert_eq!(list_tasks_calls(&server), before, "鍵が同じなので省く（tasks.yaml の外の変化はまだ見えない）");
  assert_eq!(task_names(&store), vec!["t3"]);
  tokio::time::sleep(Duration::from_secs(8)).await;
  cycle!("逃げ道");
  assert_eq!(list_tasks_calls(&server), before + 1, "intervalSeconds ごとに必ず読む");
  assert_eq!(task_names(&store), vec!["t4"]);

  // 6. 試作を切ると毎周期読む。
  std::fs::write(&mode_file, "off").unwrap();
  let before = list_tasks_calls(&server);
  cycle!("切った後");
  cycle!("切った後 2");
  assert_eq!(list_tasks_calls(&server), before + 2);
  poller.shutdown().await;
}
