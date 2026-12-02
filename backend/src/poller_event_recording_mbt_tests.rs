//! `specs/quint/poller-event-recording/pollerEventRecording.qnt`（`fixed`）の `--mbt` トレースを
//! 実コードの [`Poller`]・[`StateStore`]・[`ActivityStore`]・[`events::detect`] へリプレイする
//! Quint MBT テスト。

use std::{
  collections::BTreeMap,
  net::Ipv4Addr,
  path::{Path, PathBuf},
  sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
  },
};

use chrono::{DateTime, Duration, Utc};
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

use super::Poller;
use crate::{
  activity::ActivityStore,
  config::{Project, ServerMeta, Thresholds},
  domain::{ServerHost, SilentMinutes, StaleMinutes},
  mcp::McpClientRegistry,
  model::{ConnectionState, EventKind, ProjectSnapshot},
  store::StateStore,
};

const PROJECT: &str = "takt-dash";
const HTTP_SESSION_ID: &str = "mbt-poller-event-recording-session";
const MCP_PROTOCOL_VERSION: &str = "2025-06-18";

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize)]
#[serde(tag = "tag")]
enum Conn {
  Connected,
  Unresponsive,
}

#[derive(Debug, Eq, PartialEq, Deserialize)]
struct PollerEventRecordingState {
  #[serde(rename = "fixed::pollerEventRecording::mcpUp")]
  mcp_up:            bool,
  #[serde(rename = "fixed::pollerEventRecording::dbUp")]
  db_up:             bool,
  #[serde(rename = "fixed::pollerEventRecording::store")]
  store:             Conn,
  #[serde(rename = "fixed::pollerEventRecording::notified")]
  notified:          Conn,
  #[serde(rename = "fixed::pollerEventRecording::held")]
  held:              bool,
  #[serde(rename = "fixed::pollerEventRecording::detected")]
  detected:          usize,
  #[serde(rename = "fixed::pollerEventRecording::recordedLost")]
  recorded_lost:     usize,
  #[serde(rename = "fixed::pollerEventRecording::recordedRestored")]
  recorded_restored: usize,
}

struct PollerEventRecordingDriver {
  runtime:     Runtime,
  _temp_dir:   tempfile::TempDir,
  config_path: PathBuf,
  project_cwd: PathBuf,
  db_path:     PathBuf,
  endpoint:    String,
  activity:    Arc<ActivityStore>,
  store:       Arc<StateStore>,
  poller:      Poller,
  mcp_up_flag: Arc<AtomicBool>,
  mcp_up:      bool,
  db_up:       bool,
  generation:  u64,
  detected:    usize,
  fixed_now:   DateTime<Utc>,
  server_task: JoinHandle<()>,
}

impl Drop for PollerEventRecordingDriver {
  fn drop(&mut self) {
    self.server_task.abort();
  }
}

impl Default for PollerEventRecordingDriver {
  fn default() -> Self {
    let runtime = tokio::runtime::Builder::new_current_thread()
      .enable_all()
      .build()
      .expect("単一スレッド Tokio ランタイムを作成できます");

    let temp_dir = tempfile::tempdir().expect("一時ディレクトリを作成できます");
    let project_cwd = temp_dir.path().join("project");
    std::fs::create_dir_all(&project_cwd).expect("プロジェクト cwd を作成できます");
    let project_cwd = std::fs::canonicalize(&project_cwd).expect("プロジェクト cwd を解決できます");

    let db_path = temp_dir.path().join("activity.db");
    let activity = Arc::new(ActivityStore::open(&db_path).expect("SQLite ActivityStore を開けます"));

    let mcp_up_flag = Arc::new(AtomicBool::new(true));
    let (port, server_task) = start_fake_takt_http_server(&runtime, mcp_up_flag.clone());
    let endpoint = format!("http://127.0.0.1:{port}/");

    let config_path = temp_dir.path().join("taktdash.config.json");
    let initial_server_id = "mac-mini-g0";
    write_config(&config_path, initial_server_id, &endpoint, &project_cwd);

    let mut servers = BTreeMap::new();
    servers.insert(initial_server_id.to_owned(), ServerMeta { name: "Mac Mini".to_owned(), kind: "local".to_owned() });
    let projects = vec![Project {
      name:         PROJECT.to_owned(),
      server:       initial_server_id.to_owned(),
      write_server: initial_server_id.to_owned(),
      about:        "MBT poller event recording project".to_owned(),
      cwd:          project_cwd.clone(),
      concurrency:  1,
      host:         ServerHost::Local,
    }];
    let thresholds = Thresholds {
      pending_decision_stale_minutes: StaleMinutes::try_from(240).expect("テストの閾値は有効です"),
      run_log_silent_minutes:         SilentMinutes::try_from(10).expect("テストの閾値は有効です"),
      mergeable_pr_stale_minutes:     crate::domain::MergeablePrStaleMinutes::try_from(30)
        .expect("テストの閾値は有効です"),
      connection_failure_count:       1,
      connection_delay_seconds:       1,
    };
    let store = Arc::new(StateStore::new(servers, projects, thresholds));
    let (changes, _) = broadcast::channel(16);
    let poller = Poller::new(config_path.clone(), activity.clone(), store.clone(), changes, McpClientRegistry::new());
    let fixed_now =
      DateTime::parse_from_rfc3339("2026-12-01T12:00:00Z").expect("固定時刻は有効です").with_timezone(&Utc);

    let mut driver = Self {
      runtime,
      _temp_dir: temp_dir,
      config_path,
      project_cwd,
      db_path,
      endpoint,
      activity,
      store,
      poller,
      mcp_up_flag,
      mcp_up: true,
      db_up: true,
      generation: 0,
      detected: 0,
      fixed_now,
      server_task,
    };
    driver.reset();
    driver
  }
}

impl State<PollerEventRecordingDriver> for PollerEventRecordingState {
  fn from_driver(driver: &PollerEventRecordingDriver) -> Result<Self> {
    let store_conn = match driver.store.slot(PROJECT).and_then(|slot| slot.connection_state) {
      | Some(ConnectionState::Connected) => Conn::Connected,
      | Some(ConnectionState::Unresponsive) => Conn::Unresponsive,
      | other => panic!("想定外の StateStore 接続状態です: {other:?}"),
    };
    let notified = match driver.poller.notified.get(PROJECT).copied() {
      | Some(ConnectionState::Connected) => Conn::Connected,
      | Some(ConnectionState::Unresponsive) => Conn::Unresponsive,
      | other => panic!("想定外の Poller::notified 状態です: {other:?}"),
    };
    let held = driver.poller.unrecorded_lost.contains_key(PROJECT);

    let server_id = driver.current_server_id();
    let events = driver.activity.recent_events(1000).expect("ActivityStore から出来事一覧を取得できます");
    let mut recorded_lost = 0;
    let mut recorded_restored = 0;
    for event in events.iter().filter(|event| event.server_id == server_id && event.project.as_deref() == Some(PROJECT))
    {
      match event.kind {
        | EventKind::ConnectionLost => recorded_lost += 1,
        | EventKind::ConnectionRestored => recorded_restored += 1,
        | _ => {},
      }
    }

    let state = Self {
      mcp_up: driver.mcp_up,
      db_up: driver.db_up,
      store: store_conn,
      notified,
      held,
      detected: driver.detected,
      recorded_lost,
      recorded_restored,
    };

    // 仕様の安全不変条件（atMostOnce / restoredIsPaired / noLoss）を実装状態でも直接確認する。
    assert!(
      state.recorded_lost <= state.detected,
      "atMostOnce 違反: recorded_lost={} > detected={}",
      state.recorded_lost,
      state.detected
    );
    assert!(
      state.recorded_restored <= state.recorded_lost,
      "restoredIsPaired 違反: recorded_restored={} > recorded_lost={}",
      state.recorded_restored,
      state.recorded_lost
    );
    assert!(
      !(state.detected > state.recorded_lost)
        || (state.held || (state.store == Conn::Unresponsive && state.notified == Conn::Connected)),
      "noLoss 違反: state={state:?}"
    );

    Ok(state)
  }
}

impl Driver for PollerEventRecordingDriver {
  type State = PollerEventRecordingState;

  fn step(&mut self, step: &Step) -> Result {
    switch!(step {
      init => self.reset(),
      // Quint 0.32.0 Rust evaluator がトレース先頭に "step" を残す場合に備えて初期化と同等に扱う。
      step => self.reset(),
      setMcp(up) => self.set_mcp(up),
      setDb(up) => self.set_db(up),
      failedCycle => self.failed_cycle(),
      succeededCycle => self.succeeded_cycle(),
      rebuild => self.rebuild(),
    })
  }
}

impl PollerEventRecordingDriver {
  fn current_server_id(&self) -> String {
    format!("mac-mini-g{}", self.generation)
  }

  fn reset(&mut self) {
    self.mcp_up = true;
    self.mcp_up_flag.store(true, Ordering::SeqCst);
    self.set_db(true);
    self.rebuild();
  }

  fn set_mcp(&mut self, up: bool) {
    self.mcp_up = up;
    self.mcp_up_flag.store(up, Ordering::SeqCst);
  }

  fn set_db(&mut self, up: bool) {
    self.db_up = up;
    let connection = rusqlite::Connection::open(&self.db_path).expect("記録先 SQLite へ接続できます");
    if up {
      connection.execute_batch("DROP TRIGGER IF EXISTS reject_events").expect("記録失敗トリガーを解除できます");
    } else {
      connection
        .execute_batch(
          "CREATE TRIGGER IF NOT EXISTS reject_events BEFORE INSERT ON events
           BEGIN SELECT RAISE(ABORT, 'mbt db down'); END;",
        )
        .expect("記録失敗トリガーを作成できます");
    }
  }

  fn failed_cycle(&mut self) {
    assert!(!self.mcp_up, "failedCycle は mcpUp == false で呼ばれます");
    // 仕様は遅延（Delayed）としきい値を省き、失敗で即座に応答なしへ跨ぐ前提のため、
    // 接続中スロットの last_read_at だけを connectionDelaySeconds（1秒）以上前へ戻す。
    if let Some(slot) = self.store.slot(PROJECT) {
      if slot.connection_state == Some(ConnectionState::Connected) {
        let snapshot = slot.snapshot.unwrap_or_else(ProjectSnapshot::empty);
        self.store.record_success(PROJECT, snapshot, Utc::now() - Duration::seconds(10));
      }
    }

    let was_connected =
      self.store.slot(PROJECT).and_then(|slot| slot.connection_state) == Some(ConnectionState::Connected);
    let was_not_unresponsive = self.poller.notified.get(PROJECT) != Some(&ConnectionState::Unresponsive);

    let outcome = self.runtime.block_on(self.poller.read_cycle_once_at(self.fixed_now));
    if self.db_up {
      outcome.expect("dbUp == true の failedCycle で出来事記録は成功します");
    }

    let now_unresponsive =
      self.store.slot(PROJECT).and_then(|slot| slot.connection_state) == Some(ConnectionState::Unresponsive);
    assert!(now_unresponsive, "failedCycle 後は store が Unresponsive です");
    if was_connected && was_not_unresponsive {
      self.detected += 1;
    }
  }

  fn succeeded_cycle(&mut self) {
    assert!(self.mcp_up, "succeededCycle は mcpUp == true で呼ばれます");
    let outcome = self.runtime.block_on(self.poller.read_cycle_once_at(self.fixed_now));
    if self.db_up {
      outcome.expect("dbUp == true の succeededCycle は成功します");
    }
  }

  fn rebuild(&mut self) {
    self.generation += 1;
    let server_id = self.current_server_id();
    write_config(&self.config_path, &server_id, &self.endpoint, &self.project_cwd);

    // 読取先を作り直した後、新世代の初回基準化（store=Connected, notified=Connected）を
    // 完了させてから、元の mcpUp を復元する（dbUp は変更しない）。
    self.mcp_up_flag.store(true, Ordering::SeqCst);
    let report = self
      .runtime
      .block_on(self.poller.read_cycle_once_at(self.fixed_now))
      .expect("rebuild 後の初回基準化サイクルは成功します");
    assert_eq!(report.events_recorded, 0, "rebuild 後の初回基準化サイクルでは前世代の出来事を記録しません");
    self.mcp_up_flag.store(self.mcp_up, Ordering::SeqCst);
    self.detected = 0;
  }
}

fn write_config(config_path: &Path, server_id: &str, endpoint: &str, project_cwd: &Path) {
  let config_json = json!({
    "mcpServers": {
      server_id: {
        "type": "http",
        "url": endpoint,
        "headers": { "Authorization": format!("Bearer mbt-token-{server_id}") },
        "fileHost": "local"
      }
    },
    "servers": {
      server_id: { "name": "Mac Mini", "kind": "local" }
    },
    "projects": [{
      "name": PROJECT,
      "server": server_id,
      "writeServer": server_id,
      "about": "MBT poller event recording project",
      "cwd": project_cwd.display().to_string()
    }],
    "intervalSeconds": 30,
    "thresholds": {
      "pendingDecisionStaleMinutes": 240,
      "runLogSilentMinutes": 10,
      "connectionFailureCount": 1,
      "connectionDelaySeconds": 1
    }
  });
  std::fs::write(config_path, config_json.to_string()).expect("設定ファイルを書けます");
}

fn start_fake_takt_http_server(runtime: &Runtime, mcp_up: Arc<AtomicBool>) -> (u16, JoinHandle<()>) {
  let listener =
    runtime.block_on(TcpListener::bind((Ipv4Addr::LOCALHOST, 0))).expect("fake takt HTTP サーバーを bind できます");
  let port = listener.local_addr().expect("local_addr を取得できます").port();
  let task = runtime.spawn(async move {
    while let Ok((stream, _)) = listener.accept().await {
      let mcp_up = mcp_up.clone();
      tokio::spawn(async move {
        let _ = handle_http_connection(stream, mcp_up).await;
      });
    }
  });
  (port, task)
}

async fn handle_http_connection(stream: TcpStream, mcp_up: Arc<AtomicBool>) -> std::io::Result<()> {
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
          "serverInfo": { "name": "fake-takt-mbt", "version": "0.0.0" }
        }
      }),
    ),
    | "tools/call" => {
      let params = request.get("params").expect("tools/call に params があります");
      let tool_name = params.get("name").and_then(Value::as_str).expect("道具名があります");
      let result = handle_tool_call(tool_name, mcp_up.load(Ordering::SeqCst));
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

fn handle_tool_call(tool_name: &str, mcp_up: bool) -> Value {
  if !mcp_up {
    return json!({
      "isError": true,
      "content": [{ "type": "text", "text": "simulated mcp failure" }]
    });
  }
  let text = match tool_name {
    | "takt_list_goals" => json!({ "goals": [], "hasMore": false }).to_string(),
    | "takt_list_tasks" => json!({ "tasks": [], "hasMore": false }).to_string(),
    | "takt_list_standalone_inquiries" => json!({ "inquiries": [], "hasMore": false }).to_string(),
    | "takt_list_goal_registration_proposals" => json!({ "proposals": [] }).to_string(),
    | "takt_list_notifications" => json!({ "notifications": [], "hasMore": false }).to_string(),
    | other => panic!("想定外の道具呼び出しです: {other}"),
  };
  json!({ "content": [{ "type": "text", "text": text }] })
}

#[quint_run(
  spec = "../specs/quint/poller-event-recording/pollerEventRecording.qnt",
  main = "fixed",
  max_samples = 100,
  max_steps = 25,
  seed = "0x26"
)]
fn mbt_poller_matches_event_recording_spec() -> impl Driver {
  PollerEventRecordingDriver::default()
}
