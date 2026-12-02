//! `specs/quint/activity-failure-events/activityFailureEvents.qnt`（`fixed`）の `--mbt` トレースを
//! 実コードの [`Poller`]・[`crate::events`]・[`ActivityStore`] へリプレイする Quint MBT テスト。

use std::{
  collections::BTreeMap,
  net::Ipv4Addr,
  path::{Path, PathBuf},
  sync::{Arc, Mutex},
};

use chrono::{DateTime, Utc};
use quint_connect::{quint_run, switch, Driver, Result, State, Step};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::{
  io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
  net::{TcpListener, TcpStream},
  runtime::Runtime,
  sync::broadcast,
  task::JoinHandle,
};

use super::super::Poller;
use crate::{
  activity::ActivityStore,
  config::{Project, ServerMeta, Thresholds},
  domain::{ServerHost, SilentMinutes, StaleMinutes},
  mcp::McpClientRegistry,
  model::{EventKind, TaskStatus},
  store::StateStore,
};

const SERVER_ID: &str = "mac-mini";
const PROJECT: &str = "takt-dash";
const TASK_NAME: &str = "task-1";
const HTTP_SESSION_ID: &str = "mbt-activity-failure-session";
const MCP_PROTOCOL_VERSION: &str = "2025-06-18";

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize)]
#[serde(tag = "tag")]
enum Task {
  NotFailed,
  Failed,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize)]
#[serde(tag = "tag")]
enum Baseline {
  NoBase,
  BaseNotFailed,
  BaseFailed,
}

#[derive(Debug, Eq, PartialEq, Deserialize)]
struct ActivityFailureState {
  #[serde(rename = "fixed::activityFailureEvents::task")]
  task:                Task,
  #[serde(rename = "fixed::activityFailureEvents::dbUp")]
  db_up:               bool,
  #[serde(rename = "fixed::activityFailureEvents::base")]
  base:                Baseline,
  #[serde(rename = "fixed::activityFailureEvents::startPending")]
  start_pending:       bool,
  #[serde(rename = "fixed::activityFailureEvents::startRecorded")]
  start_recorded:      bool,
  #[serde(rename = "fixed::activityFailureEvents::realFailures")]
  real_failures:       usize,
  #[serde(rename = "fixed::activityFailureEvents::recordedFailures")]
  recorded_failures:   usize,
  #[serde(rename = "fixed::activityFailureEvents::absorbedFailures")]
  absorbed_failures:   usize,
  #[serde(rename = "fixed::activityFailureEvents::heldBackFailures")]
  held_back_failures:  usize,
  #[serde(rename = "fixed::activityFailureEvents::detectedUnrecorded")]
  detected_unrecorded: bool,
  #[serde(rename = "fixed::activityFailureEvents::starts")]
  starts:              usize,
  #[serde(rename = "fixed::activityFailureEvents::recordedStarts")]
  recorded_starts:     usize,
}

struct FakeTaktState {
  task: Task,
}

struct ActivityFailureDriver {
  runtime:                 Runtime,
  _temp_dir:               tempfile::TempDir,
  config_path:             PathBuf,
  project_cwd:             PathBuf,
  db_path:                 PathBuf,
  activity:                Arc<ActivityStore>,
  poller:                  Poller,
  fake_takt:               Arc<Mutex<FakeTaktState>>,
  fixed_now:               DateTime<Utc>,
  db_up:                   bool,
  real_failures:           usize,
  absorbed_failures:       usize,
  held_back_failures:      usize,
  detected_unrecorded:     bool,
  starts:                  usize,
  recorded_starts_at_boot: usize,
  server_task:             JoinHandle<()>,
}

impl Drop for ActivityFailureDriver {
  fn drop(&mut self) {
    self.server_task.abort();
  }
}

impl Default for ActivityFailureDriver {
  fn default() -> Self {
    let runtime = tokio::runtime::Builder::new_current_thread()
      .enable_all()
      .build()
      .expect("単一スレッド Tokio ランタイムを作成できます");

    let temp_dir = tempfile::tempdir().expect("一時ディレクトリを作成できます");
    let project_cwd = temp_dir.path().join("project");
    std::fs::create_dir_all(&project_cwd).expect("プロジェクト cwd を作成できます");
    let project_cwd = std::fs::canonicalize(&project_cwd).expect("プロジェクト cwd を解決できます");
    let db_path = temp_dir.path().join("activity.sqlite");
    let activity = Arc::new(ActivityStore::open(&db_path).expect("SQLite ActivityStore を開けます"));

    let fixed_now =
      DateTime::parse_from_rfc3339("2026-12-01T12:00:00Z").expect("固定時刻は有効です").with_timezone(&Utc);
    let fake_takt = Arc::new(Mutex::new(FakeTaktState { task: Task::NotFailed }));
    let (port, server_task) = start_fake_takt_http_server(&runtime, fake_takt.clone());

    let config_path = temp_dir.path().join("taktdash.config.json");
    let endpoint = format!("http://127.0.0.1:{port}/");
    let config_json = json!({
      "mcpServers": {
        SERVER_ID: {
          "type": "http",
          "url": endpoint,
          "headers": { "Authorization": "Bearer mbt-token" },
          "fileHost": "local"
        }
      },
      "servers": {
        SERVER_ID: { "name": "Mac Mini", "kind": "local" }
      },
      "projects": [{
        "name": PROJECT,
        "server": SERVER_ID,
        "writeServer": SERVER_ID,
        "about": "MBT test project",
        "cwd": project_cwd.display().to_string()
      }],
      "intervalSeconds": 30,
      "thresholds": {
        "pendingDecisionStaleMinutes": 240,
        "runLogSilentMinutes": 10,
        "connectionFailureCount": 3,
        "connectionDelaySeconds": 120
      }
    });
    std::fs::write(&config_path, config_json.to_string()).expect("設定ファイルを書けます");

    let poller = build_poller(&config_path, &project_cwd, activity.clone(), fixed_now);
    let mut driver = Self {
      runtime,
      _temp_dir: temp_dir,
      config_path,
      project_cwd,
      db_path,
      activity,
      poller,
      fake_takt,
      fixed_now,
      db_up: true,
      real_failures: 0,
      absorbed_failures: 0,
      held_back_failures: 0,
      detected_unrecorded: false,
      starts: 1,
      recorded_starts_at_boot: 0,
      server_task,
    };
    driver.reset();
    driver
  }
}

impl State<ActivityFailureDriver> for ActivityFailureState {
  fn from_driver(driver: &ActivityFailureDriver) -> Result<Self> {
    let task = driver.fake_takt.lock().expect("fake takt のロックが壊れています").task;
    let base = driver.observe_base();
    let start_pending = driver.poller.pending_start.is_some();
    let recorded_failures = driver.count_events(EventKind::TaskFailed);
    let recorded_starts = driver.count_events(EventKind::BackendStarted);
    let start_recorded = recorded_starts > driver.recorded_starts_at_boot;

    let state = Self {
      task,
      db_up: driver.db_up,
      base,
      start_pending,
      start_recorded,
      real_failures: driver.real_failures,
      recorded_failures,
      absorbed_failures: driver.absorbed_failures,
      held_back_failures: driver.held_back_failures,
      detected_unrecorded: driver.detected_unrecorded,
      starts: driver.starts,
      recorded_starts,
    };

    // 仕様の安全不変条件を実装の観測状態でも直接確認する。
    assert!(
      state.recorded_failures <= state.real_failures,
      "noOverRecord 違反: recorded={} > real={}",
      state.recorded_failures,
      state.real_failures
    );
    assert_eq!(
      state.absorbed_failures, state.recorded_failures,
      "baseAdvancesOnlyWhenRecorded 違反: absorbed={} != recorded={}",
      state.absorbed_failures, state.recorded_failures
    );
    assert!(
      (state.start_recorded || state.start_pending) && state.recorded_starts <= state.starts,
      "startAccounted 違反: start_recorded={}, start_pending={}, recorded_starts={}, starts={}",
      state.start_recorded,
      state.start_pending,
      state.recorded_starts,
      state.starts
    );

    Ok(state)
  }
}

impl Driver for ActivityFailureDriver {
  type State = ActivityFailureState;

  fn step(&mut self, step: &Step) -> Result {
    switch!(step {
      init => self.reset(),
      // Quint 0.32.0 Rust evaluator がトレース先頭に "step" を残す場合に備えて初期化と同等に扱う。
      step => self.reset(),
      failTask => self.fail_task(),
      retryTask => self.retry_task(),
      setDb(up) => self.set_db(up),
      restart => self.restart(),
      cycle => self.cycle(),
    })
  }
}

impl ActivityFailureDriver {
  fn reset(&mut self) {
    set_db_writable(&self.db_path, true);
    clear_events_table(&self.db_path);
    self.fake_takt.lock().expect("fake takt のロックが壊れています").task = Task::NotFailed;
    self.poller = build_poller(&self.config_path, &self.project_cwd, self.activity.clone(), self.fixed_now);
    self.db_up = true;
    self.real_failures = 0;
    self.absorbed_failures = 0;
    self.held_back_failures = 0;
    self.detected_unrecorded = false;
    self.starts = 1;
    self.recorded_starts_at_boot = 0;
  }

  fn fail_task(&mut self) {
    let mut fake = self.fake_takt.lock().expect("fake takt のロックが壊れています");
    assert_eq!(fake.task, Task::NotFailed, "failTask は NotFailed のときだけ呼ばれます");
    fake.task = Task::Failed;
    self.real_failures += 1;
  }

  fn retry_task(&mut self) {
    let mut fake = self.fake_takt.lock().expect("fake takt のロックが壊れています");
    assert_eq!(fake.task, Task::Failed, "retryTask は Failed のときだけ呼ばれます");
    fake.task = Task::NotFailed;
  }

  fn set_db(&mut self, up: bool) {
    set_db_writable(&self.db_path, up);
    self.db_up = up;
  }

  fn restart(&mut self) {
    self.poller = build_poller(&self.config_path, &self.project_cwd, self.activity.clone(), self.fixed_now);
    self.detected_unrecorded = false;
    self.starts += 1;
    self.recorded_starts_at_boot = self.count_events(EventKind::BackendStarted);
  }

  fn cycle(&mut self) {
    let task = self.fake_takt.lock().expect("fake takt のロックが壊れています").task;
    let base_before = self.observe_base();
    let start_pending_before = self.poller.pending_start.is_some();
    let failures_before = self.count_events(EventKind::TaskFailed);

    let result = self.runtime.block_on(self.poller.read_cycle_once_at(self.fixed_now));

    let base_after = self.observe_base();
    let failures_after = self.count_events(EventKind::TaskFailed);

    let detected = base_before == Baseline::BaseNotFailed && task == Task::Failed;
    let expect_error = !self.db_up && (start_pending_before || detected);
    assert_eq!(
      result.is_err(),
      expect_error,
      "read_cycle_once_at の成否が期待と一致しません: result={result:?}, db_up={}, start_pending_before={start_pending_before}, detected={detected}",
      self.db_up
    );

    if base_before == Baseline::BaseNotFailed && base_after == Baseline::BaseFailed {
      self.absorbed_failures += 1;
    }
    if detected && failures_after == failures_before {
      assert_eq!(base_after, Baseline::BaseNotFailed, "記録に失敗した周期では基準を進めません");
      self.held_back_failures += 1;
      self.detected_unrecorded = true;
    } else if detected {
      assert_eq!(failures_after, failures_before + 1, "検出した失敗は 1 件だけ記録されます");
      self.detected_unrecorded = false;
    } else if base_before == Baseline::BaseNotFailed {
      self.detected_unrecorded = false;
    }
  }

  fn observe_base(&self) -> Baseline {
    let Some(snapshot) = self.poller.previous.get(PROJECT) else {
      return Baseline::NoBase;
    };
    let task = snapshot
      .tasks
      .iter()
      .find(|entry| entry.name.as_str() == TASK_NAME)
      .expect("基準スナップショットに対象タスクが含まれます");
    match task.status {
      | TaskStatus::Failed => Baseline::BaseFailed,
      | TaskStatus::Pending => Baseline::BaseNotFailed,
      | other => panic!("想定外のタスク状態です: {other:?}"),
    }
  }

  fn count_events(&self, kind: EventKind) -> usize {
    self
      .activity
      .recent_events(1_000)
      .expect("SQLite の出来事一覧を取得できます")
      .into_iter()
      .filter(|event| event.kind == kind)
      .count()
  }
}

fn build_poller(
  config_path: &Path,
  project_cwd: &Path,
  activity: Arc<ActivityStore>,
  started_at: DateTime<Utc>,
) -> Poller {
  let mut servers = BTreeMap::new();
  servers.insert(SERVER_ID.to_owned(), ServerMeta { name: "Mac Mini".to_owned(), kind: "local".to_owned() });
  let projects = vec![Project {
    name:         PROJECT.to_owned(),
    server:       SERVER_ID.to_owned(),
    write_server: SERVER_ID.to_owned(),
    about:        "MBT test project".to_owned(),
    cwd:          project_cwd.to_path_buf(),
    concurrency:  1,
    host:         ServerHost::Local,
  }];
  let thresholds = Thresholds {
    pending_decision_stale_minutes: StaleMinutes::try_from(240).expect("テストの閾値は有効です"),
    run_log_silent_minutes:         SilentMinutes::try_from(10).expect("テストの閾値は有効です"),
    mergeable_pr_stale_minutes:     crate::domain::MergeablePrStaleMinutes::try_from(30)
      .expect("テストの閾値は有効です"),
    connection_failure_count:       3,
    connection_delay_seconds:       120,
  };
  let store = Arc::new(StateStore::new(servers, projects, thresholds));
  let (changes, _) = broadcast::channel(16);
  Poller::new(config_path.to_path_buf(), activity, store, changes, McpClientRegistry::new())
    .with_start_recorded(started_at)
    .with_tasks_skip(false)
}

fn set_db_writable(db_path: &Path, up: bool) {
  let connection = rusqlite::Connection::open(db_path).expect("記録先の SQLite へ接続できます");
  if up {
    connection.execute_batch("DROP TRIGGER IF EXISTS reject_all_events;").expect("記録中断トリガーを解除できます");
  } else {
    connection
      .execute_batch(
        "CREATE TRIGGER IF NOT EXISTS reject_all_events
         BEFORE INSERT ON events
         BEGIN
           SELECT RAISE(ABORT, '出来事の記録に失敗しました');
         END;",
      )
      .expect("記録中断トリガーを作成できます");
  }
}

fn clear_events_table(db_path: &Path) {
  let connection = rusqlite::Connection::open(db_path).expect("記録先の SQLite へ接続できます");
  connection.execute_batch("DELETE FROM events;").expect("events テーブルを初期化できます");
}

fn start_fake_takt_http_server(runtime: &Runtime, fake_takt: Arc<Mutex<FakeTaktState>>) -> (u16, JoinHandle<()>) {
  let listener =
    runtime.block_on(TcpListener::bind((Ipv4Addr::LOCALHOST, 0))).expect("fake takt HTTP サーバーを bind できます");
  let port = listener.local_addr().expect("local_addr を取得できます").port();
  let task = runtime.spawn(async move {
    while let Ok((stream, _)) = listener.accept().await {
      let fake_takt = fake_takt.clone();
      tokio::spawn(async move {
        let _ = handle_http_connection(stream, fake_takt).await;
      });
    }
  });
  (port, task)
}

async fn handle_http_connection(stream: TcpStream, fake_takt: Arc<Mutex<FakeTaktState>>) -> std::io::Result<()> {
  let mut reader = BufReader::new(stream);
  let mut request_line = String::new();
  if reader.read_line(&mut request_line).await? == 0 {
    return Ok(());
  }
  let method = request_line.split_whitespace().next().unwrap_or("");
  let mut content_length: usize = 0;
  loop {
    let mut header = String::new();
    let n = reader.read_line(&mut header).await?;
    if n == 0 || header == "\r\n" || header == "\n" {
      break;
    }
    if let Some((name, value)) = header.split_once(':') {
      if name.eq_ignore_ascii_case("content-length") {
        content_length = value.trim().parse().unwrap_or(0);
      }
    }
  }
  let mut body = vec![0u8; content_length];
  if content_length > 0 {
    reader.read_exact(&mut body).await?;
  }

  let mut stream = reader.into_inner();
  if method == "DELETE" {
    stream.write_all(b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await?;
    stream.shutdown().await?;
    return Ok(());
  }

  let request: Value = serde_json::from_slice(&body).expect("JSON-RPC 要求を解釈できます");
  let rpc_method = request.get("method").and_then(Value::as_str).unwrap_or("");
  let id = request.get("id").cloned().unwrap_or(Value::Null);

  if rpc_method == "notifications/initialized" {
    stream.write_all(b"HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await?;
    stream.shutdown().await?;
    return Ok(());
  }

  let (extra_headers, response_json) = match rpc_method {
    | "initialize" => (
      format!("Mcp-Session-Id: {HTTP_SESSION_ID}\r\n"),
      json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": {
          "protocolVersion": MCP_PROTOCOL_VERSION,
          "capabilities": {},
          "serverInfo": { "name": "fake-takt-activity-failure-mbt", "version": "0.0.0" }
        }
      }),
    ),
    | "tools/call" => {
      let params = request.get("params").expect("tools/call に params があります");
      let tool_name = params.get("name").and_then(Value::as_str).expect("道具名があります");
      let result = handle_tool_call(tool_name, &fake_takt);
      (String::new(), json!({ "jsonrpc": "2.0", "id": id, "result": result }))
    },
    | other => panic!("想定外の JSON-RPC method です: {other}"),
  };

  let payload = serde_json::to_vec(&response_json).expect("応答 JSON を直列化できます");
  let header = format!(
    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n{extra_headers}Content-Length: {}\r\nConnection: close\r\n\r\n",
    payload.len()
  );
  stream.write_all(header.as_bytes()).await?;
  stream.write_all(&payload).await?;
  stream.shutdown().await?;
  Ok(())
}

fn handle_tool_call(tool_name: &str, fake_takt: &Arc<Mutex<FakeTaktState>>) -> Value {
  let payload = match tool_name {
    | "takt_list_goals" => json!({ "goals": [], "total": 0 }),
    | "takt_list_tasks" => {
      let status = match fake_takt.lock().expect("fake takt のロックが壊れています").task {
        | Task::NotFailed => "pending",
        | Task::Failed => "failed",
      };
      json!({ "tasks": [{ "name": TASK_NAME, "status": status }], "total": 1 })
    },
    | "takt_list_standalone_inquiries" => json!({ "inquiries": [], "total": 0 }),
    | "takt_list_goal_registration_proposals" => json!({ "proposals": [] }),
    | other => panic!("想定外の道具呼び出しです: {other}"),
  };
  json!({ "content": [{ "type": "text", "text": payload.to_string() }] })
}

#[quint_run(
  spec = "../specs/quint/activity-failure-events/activityFailureEvents.qnt",
  main = "fixed",
  max_samples = 100,
  max_steps = 20,
  seed = "0x151"
)]
fn mbt_poller_matches_activity_failure_events_spec() -> impl Driver {
  ActivityFailureDriver::default()
}
