//! `specs/quint/mcp-http-session-endpoint/sessionEndpoint.qnt`（`fixed`）の `--mbt` トレースを
//! 実コードの [`McpClientRegistry`]（`http_session` / `retain_configured`）および
//! [`HttpSession`]（`SessionInner::drop` による `DELETE` 送信）へリプレイする Quint MBT テスト。

use std::{
  collections::{BTreeMap, BTreeSet},
  net::Ipv4Addr,
  sync::{Arc, Mutex},
  time::Duration,
};

use quint_connect::{quint_run, switch, Driver, Result, State, Step};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::{
  io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
  net::{TcpListener, TcpStream},
  runtime::Runtime,
  sync::Notify,
  task::JoinHandle,
};

use super::{HttpReadHandle, HttpSession, McpClientRegistry};
use crate::config::{HttpMcpServer, HttpServerEndpoint};

const SERVER_ID: &str = "resident";
const ENDPOINT_1: i64 = 1;
const ENDPOINT_2: i64 = 2;
const REMOVED: i64 = -1;
const UNCONFIGURED: i64 = -2;
const NONE: i64 = -1;
const TOKEN_1: &str = "Bearer mbt-token-1";
const TOKEN_2: &str = "Bearer mbt-token-2";
const MCP_PROTOCOL_VERSION: &str = "2025-06-18";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const DELETE_WAIT_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize)]
#[serde(tag = "tag")]
enum Phase {
  Resolved,
  Holding,
  Done,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize)]
struct RequestState {
  phase:    Phase,
  endpoint: i64,
  sid:      i64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize)]
struct SessionState {
  endpoint: i64,
  live:     bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize)]
struct SlotState {
  endpoint: i64,
  sid:      i64,
}

#[derive(Debug, Eq, PartialEq, Deserialize)]
struct SessionEndpointState {
  #[serde(rename = "fixed::sessionEndpoint::file")]
  file:      i64,
  #[serde(rename = "fixed::sessionEndpoint::reflected")]
  reflected: i64,
  #[serde(rename = "fixed::sessionEndpoint::slot")]
  slot:      SlotState,
  #[serde(rename = "fixed::sessionEndpoint::sessions")]
  sessions:  BTreeMap<i64, SessionState>,
  #[serde(rename = "fixed::sessionEndpoint::requests")]
  requests:  BTreeMap<i64, RequestState>,
  #[serde(rename = "fixed::sessionEndpoint::nextSid")]
  next_sid:  i64,
  #[serde(rename = "fixed::sessionEndpoint::edits")]
  edits:     i64,
}

struct RequestSlot {
  phase:    Phase,
  endpoint: i64,
  sid:      i64,
  session:  Option<HttpSession>,
}

struct FakeSessionsState {
  generation:  u64,
  next_sid:    i64,
  sessions:    BTreeMap<i64, SessionState>,
  auth_errors: Vec<String>,
}

impl FakeSessionsState {
  fn new() -> Self {
    Self { generation: 0, next_sid: 0, sessions: BTreeMap::new(), auth_errors: Vec::new() }
  }

  fn reset(&mut self) {
    self.generation += 1;
    self.next_sid = 0;
    self.sessions.clear();
    self.auth_errors.clear();
  }
}

#[derive(Clone, Copy)]
enum ServerRouting {
  FixedEndpoint { endpoint: i64, expected_auth: &'static str },
  ByAuthorization,
}

struct SessionEndpointDriver {
  runtime:       Runtime,
  registry:      McpClientRegistry,
  server_1:      HttpMcpServer,
  server_2:      HttpMcpServer,
  fake_sessions: Arc<Mutex<FakeSessionsState>>,
  notify:        Arc<Notify>,
  server_tasks:  Vec<JoinHandle<()>>,
  file:          i64,
  edits:         i64,
  slot_sid:      Option<i64>,
  requests:      BTreeMap<i64, RequestSlot>,
}

impl Drop for SessionEndpointDriver {
  fn drop(&mut self) {
    for task in &self.server_tasks {
      task.abort();
    }
  }
}

impl SessionEndpointDriver {
  fn distinct_ports_and_tokens() -> Self {
    let runtime = tokio::runtime::Builder::new_current_thread()
      .enable_all()
      .build()
      .expect("単一スレッド Tokio ランタイムを作成できます");
    let fake_sessions = Arc::new(Mutex::new(FakeSessionsState::new()));
    let notify = Arc::new(Notify::new());

    let (port_1, task_1) = spawn_fake_server(
      &runtime,
      ServerRouting::FixedEndpoint { endpoint: ENDPOINT_1, expected_auth: TOKEN_1 },
      fake_sessions.clone(),
      notify.clone(),
    );
    let (port_2, task_2) = spawn_fake_server(
      &runtime,
      ServerRouting::FixedEndpoint { endpoint: ENDPOINT_2, expected_auth: TOKEN_2 },
      fake_sessions.clone(),
      notify.clone(),
    );

    let mut driver = Self {
      runtime,
      registry: McpClientRegistry::new(),
      server_1: make_http_server(port_1, TOKEN_1),
      server_2: make_http_server(port_2, TOKEN_2),
      fake_sessions,
      notify,
      server_tasks: vec![task_1, task_2],
      file: ENDPOINT_1,
      edits: 0,
      slot_sid: None,
      requests: BTreeMap::new(),
    };
    driver.reset();
    driver
  }

  fn same_port_distinct_tokens() -> Self {
    let runtime = tokio::runtime::Builder::new_current_thread()
      .enable_all()
      .build()
      .expect("単一スレッド Tokio ランタイムを作成できます");
    let fake_sessions = Arc::new(Mutex::new(FakeSessionsState::new()));
    let notify = Arc::new(Notify::new());

    let (port, task) =
      spawn_fake_server(&runtime, ServerRouting::ByAuthorization, fake_sessions.clone(), notify.clone());

    let mut driver = Self {
      runtime,
      registry: McpClientRegistry::new(),
      server_1: make_http_server(port, TOKEN_1),
      server_2: make_http_server(port, TOKEN_2),
      fake_sessions,
      notify,
      server_tasks: vec![task],
      file: ENDPOINT_1,
      edits: 0,
      slot_sid: None,
      requests: BTreeMap::new(),
    };
    driver.reset();
    driver
  }

  fn reset(&mut self) {
    let old_requests = std::mem::take(&mut self.requests);
    let old_registry = std::mem::replace(&mut self.registry, McpClientRegistry::new());
    self.runtime.block_on(async move {
      drop(old_requests);
      drop(old_registry);
      tokio::task::yield_now().await;
    });
    self.fake_sessions.lock().expect("fake sessions のロックが壊れています").reset();
    self.file = ENDPOINT_1;
    self.edits = 0;
    self.slot_sid = None;
  }

  fn server_for(&self, endpoint: i64) -> &HttpMcpServer {
    match endpoint {
      | ENDPOINT_1 => &self.server_1,
      | ENDPOINT_2 => &self.server_2,
      | other => panic!("想定外の endpoint です: {other}"),
    }
  }

  fn endpoint_id(&self, server: &HttpMcpServer) -> i64 {
    if server == &self.server_1 {
      ENDPOINT_1
    } else if server == &self.server_2 {
      ENDPOINT_2
    } else {
      panic!("未知の HttpMcpServer です: {server:?}")
    }
  }

  fn has_holding_request(&self, sid: i64, exclude_id: Option<i64>) -> bool {
    self.requests.iter().any(|(&id, req)| Some(id) != exclude_id && req.phase == Phase::Holding && req.sid == sid)
  }

  fn wait_until_closed(&self, sid: i64) {
    let fake_sessions = self.fake_sessions.clone();
    let notify = self.notify.clone();
    let _ = self.runtime.block_on(async move {
      tokio::time::timeout(DELETE_WAIT_TIMEOUT, async move {
        loop {
          let notified = notify.notified();
          {
            let state = fake_sessions.lock().expect("fake sessions のロックが壊れています");
            if state.sessions.get(&sid).is_some_and(|session| !session.live) {
              return;
            }
          }
          notified.await;
        }
      })
      .await
    });
  }

  fn edit_config(&mut self, endpoint: i64) {
    self.file = endpoint;
    self.edits += 1;
  }

  fn reflect(&mut self) {
    let mut http_map = BTreeMap::new();
    if self.file != REMOVED {
      http_map.insert(SERVER_ID.to_owned(), self.server_for(self.file).clone());
    }

    let expect_delete_sid = {
      let inner = self.registry.inner.lock().expect("takt-mcp レジストリのロックが壊れています");
      inner.http_sessions.get(SERVER_ID).and_then(|entry| {
        let will_evict = http_map.get(SERVER_ID) != Some(&entry.server);
        if will_evict {
          let old_sid = self.slot_sid.expect("既存 slot に sid が対応しています");
          (!self.has_holding_request(old_sid, None)).then_some(old_sid)
        } else {
          None
        }
      })
    };

    self.runtime.block_on(async {
      self.registry.retain_configured(&BTreeSet::new(), http_map);
    });

    let slot_present = {
      let inner = self.registry.inner.lock().expect("takt-mcp レジストリのロックが壊れています");
      inner.http_sessions.contains_key(SERVER_ID)
    };
    if !slot_present {
      self.slot_sid = None;
    }

    if let Some(sid) = expect_delete_sid {
      self.wait_until_closed(sid);
    }
  }

  fn resolve(&mut self, id: i64) {
    self.requests.insert(id, RequestSlot {
      phase:    Phase::Resolved,
      endpoint: self.file,
      sid:      NONE,
      session:  None,
    });
  }

  fn acquire(&mut self, id: i64) {
    let endpoint = self.requests.get(&id).expect("resolve 済みの要求が存在します").endpoint;
    let wanted = self.server_for(endpoint).clone();

    let prev_slot = {
      let inner = self.registry.inner.lock().expect("takt-mcp レジストリのロックが壊れています");
      inner.http_sessions.get(SERVER_ID).map(|entry| {
        let old_sid = self.slot_sid.expect("既存 slot に sid が対応しています");
        let sole_owner = !self.has_holding_request(old_sid, None);
        (old_sid, entry.server.clone(), sole_owner)
      })
    };

    let next_sid_before = self.fake_sessions.lock().expect("fake sessions のロックが壊れています").next_sid;

    let session = self.runtime.block_on(async {
      let session = self.registry.http_session(SERVER_ID, &wanted);
      let mut handle = HttpReadHandle::with_session(session.clone(), CONNECT_TIMEOUT);
      handle.connect().await.expect("fake takt HTTP サーバーへセッションを確立できます");
      drop(handle);
      session
    });

    let next_sid_after = self.fake_sessions.lock().expect("fake sessions のロックが壊れています").next_sid;

    let (observed_sid, replaced_sole_sid) = {
      let inner = self.registry.inner.lock().expect("takt-mcp レジストリのロックが壊れています");
      let slot_shares_session = inner.http_sessions.get(SERVER_ID).is_some_and(|e| e.session.shares_with(&session));
      if next_sid_after == next_sid_before + 1 {
        let new_sid = next_sid_before;
        let replaced_sole = match &prev_slot {
          | Some((old_sid, _, true)) if slot_shares_session => Some(*old_sid),
          | _ => None,
        };
        if slot_shares_session {
          self.slot_sid = Some(new_sid);
        }
        (new_sid, replaced_sole)
      } else {
        assert_eq!(next_sid_after, next_sid_before, "1 回の acquire で複数セッションは確立しません");
        let reused_sid = if slot_shares_session {
          self.slot_sid.expect("共有された slot の sid があります")
        } else {
          self
            .requests
            .values()
            .find_map(|req| req.session.as_ref().is_some_and(|s| s.shares_with(&session)).then_some(req.sid))
            .expect("再利用されたセッションの sid を特定できます")
        };
        (reused_sid, None)
      }
    };

    if let Some(old_sid) = replaced_sole_sid {
      self.wait_until_closed(old_sid);
    }

    let req = self.requests.get_mut(&id).expect("要求が存在します");
    req.phase = Phase::Holding;
    req.sid = observed_sid;
    req.session = Some(session);
  }

  fn finish(&mut self, id: i64) {
    let (sid, held) = {
      let req = self.requests.get_mut(&id).expect("要求が存在します");
      (req.sid, req.session.take().expect("Holding 中の要求は HttpSession を保持しています"))
    };

    let held_by_slot = {
      let inner = self.registry.inner.lock().expect("takt-mcp レジストリのロックが壊れています");
      inner.http_sessions.get(SERVER_ID).is_some_and(|entry| entry.session.shares_with(&held))
    };
    let held_by_other = self.requests.iter().any(|(&other_id, req)| {
      other_id != id && req.phase == Phase::Holding && req.session.as_ref().is_some_and(|s| s.shares_with(&held))
    });
    let is_last_owner = !held_by_slot && !held_by_other;

    self.runtime.block_on(async move {
      drop(held);
    });

    if is_last_owner {
      self.wait_until_closed(sid);
    }

    self.requests.get_mut(&id).expect("要求が存在します").phase = Phase::Done;
  }
}

impl State<SessionEndpointDriver> for SessionEndpointState {
  fn from_driver(driver: &SessionEndpointDriver) -> Result<Self> {
    let (sessions, next_sid, auth_errors) = {
      let fake = driver.fake_sessions.lock().expect("fake sessions のロックが壊れています");
      (fake.sessions.clone(), fake.next_sid, fake.auth_errors.clone())
    };
    if !auth_errors.is_empty() {
      return Err(anyhow::anyhow!("Authorization ヘッダ検証エラー: {}", auth_errors.join("; ")));
    }

    let (reflected, slot) = {
      let inner = driver.registry.inner.lock().expect("takt-mcp レジストリのロックが壊れています");
      let reflected = if !inner.configured {
        UNCONFIGURED
      } else {
        match inner.http_endpoints.get(SERVER_ID) {
          | Some(server) => driver.endpoint_id(server),
          | None => REMOVED,
        }
      };
      let slot = match inner.http_sessions.get(SERVER_ID) {
        | Some(entry) => SlotState {
          endpoint: driver.endpoint_id(&entry.server),
          sid:      driver.slot_sid.expect("登録済み slot に sid が対応しています"),
        },
        | None => SlotState { endpoint: NONE, sid: NONE },
      };
      (reflected, slot)
    };

    let mut requests = BTreeMap::new();
    for (&id, req) in &driver.requests {
      if let Some(session) = &req.session {
        if session.server() != driver.server_for(req.endpoint) {
          return Err(anyhow::anyhow!(
            "要求 {id} が解決した接続先と異なる HttpSession を保持しています: expected={:?}, actual={:?}",
            driver.server_for(req.endpoint),
            session.server()
          ));
        }
      }
      requests.insert(id, RequestState { phase: req.phase, endpoint: req.endpoint, sid: req.sid });
    }

    Ok(Self { file: driver.file, reflected, slot, sessions, requests, next_sid, edits: driver.edits })
  }
}

impl Driver for SessionEndpointDriver {
  type State = SessionEndpointState;

  fn step(&mut self, step: &Step) -> Result {
    switch!(step {
      init => {
        self.reset();
      },
      editConfig(endpoint: i64) => {
        self.edit_config(endpoint);
      },
      reflect => {
        self.reflect();
      },
      resolve(id: i64) => {
        self.resolve(id);
      },
      acquire(id: i64) => {
        self.acquire(id);
      },
      finish(id: i64) => {
        self.finish(id);
      }
    })
  }
}

fn make_http_server(port: u16, authorization: &str) -> HttpMcpServer {
  HttpMcpServer {
    endpoint:      HttpServerEndpoint::try_from(format!("http://127.0.0.1:{port}/").as_str())
      .expect("ループバック URL を解釈できます"),
    authorization: authorization.to_owned(),
  }
}

fn spawn_fake_server(
  runtime: &Runtime,
  routing: ServerRouting,
  fake_sessions: Arc<Mutex<FakeSessionsState>>,
  notify: Arc<Notify>,
) -> (u16, JoinHandle<()>) {
  let listener =
    runtime.block_on(TcpListener::bind((Ipv4Addr::LOCALHOST, 0))).expect("fake takt HTTP サーバーを bind できます");
  let port = listener.local_addr().expect("local_addr を取得できます").port();
  let task = runtime.spawn(async move {
    while let Ok((stream, _)) = listener.accept().await {
      let fake_sessions = fake_sessions.clone();
      let notify = notify.clone();
      tokio::spawn(async move {
        let _ = handle_http_connection(stream, routing, fake_sessions, notify).await;
      });
    }
  });
  (port, task)
}

fn resolve_endpoint(routing: ServerRouting, authorization: Option<&str>) -> std::result::Result<i64, String> {
  match routing {
    | ServerRouting::FixedEndpoint { endpoint, expected_auth } => {
      if authorization == Some(expected_auth) {
        Ok(endpoint)
      } else {
        Err(format!("endpoint {endpoint}: expected Authorization={expected_auth:?}, got {authorization:?}"))
      }
    },
    | ServerRouting::ByAuthorization => match authorization {
      | Some(TOKEN_1) => Ok(ENDPOINT_1),
      | Some(TOKEN_2) => Ok(ENDPOINT_2),
      | other => Err(format!("same-port server: unexpected Authorization={other:?}")),
    },
  }
}

fn parse_session_header(header: &str) -> Option<(u64, i64)> {
  let (gen_part, sid_part) = header.strip_prefix('g')?.split_once("-s")?;
  Some((gen_part.parse().ok()?, sid_part.parse().ok()?))
}

async fn handle_http_connection(
  stream: TcpStream,
  routing: ServerRouting,
  fake_sessions: Arc<Mutex<FakeSessionsState>>,
  notify: Arc<Notify>,
) -> std::io::Result<()> {
  let mut reader = BufReader::new(stream);
  let mut request_line = String::new();
  if reader.read_line(&mut request_line).await? == 0 {
    return Ok(());
  }
  let method = request_line.split_whitespace().next().unwrap_or("");
  let mut content_length: usize = 0;
  let mut authorization: Option<String> = None;
  let mut session_header: Option<String> = None;
  loop {
    let mut header = String::new();
    let n = reader.read_line(&mut header).await?;
    if n == 0 || header == "\r\n" || header == "\n" {
      break;
    }
    if let Some((name, value)) = header.split_once(':') {
      let trimmed = value.trim();
      if name.eq_ignore_ascii_case("content-length") {
        content_length = trimmed.parse().unwrap_or(0);
      } else if name.eq_ignore_ascii_case("authorization") {
        authorization = Some(trimmed.to_owned());
      } else if name.eq_ignore_ascii_case("mcp-session-id") {
        session_header = Some(trimmed.to_owned());
      }
    }
  }
  let mut body = vec![0u8; content_length];
  if content_length > 0 {
    reader.read_exact(&mut body).await?;
  }

  let mut stream = reader.into_inner();
  let endpoint = match resolve_endpoint(routing, authorization.as_deref()) {
    | Ok(endpoint) => endpoint,
    | Err(message) => {
      fake_sessions.lock().expect("fake sessions のロックが壊れています").auth_errors.push(message);
      stream.write_all(b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await?;
      stream.shutdown().await?;
      return Ok(());
    },
  };

  if method == "DELETE" {
    if let Some((gen, sid)) = session_header.as_deref().and_then(parse_session_header) {
      let mut state = fake_sessions.lock().expect("fake sessions のロックが壊れています");
      if state.generation == gen {
        let mismatch = state.sessions.get_mut(&sid).and_then(|session| {
          session.live = false;
          (session.endpoint != endpoint).then_some(session.endpoint)
        });
        if let Some(session_endpoint) = mismatch {
          state
            .auth_errors
            .push(format!("DELETE sid={sid}: session endpoint {session_endpoint} != request endpoint {endpoint}"));
        }
      }
    }
    notify.notify_waiters();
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

  assert_eq!(rpc_method, "initialize", "想定外の JSON-RPC method です: {rpc_method}");
  let session_id = {
    let mut state = fake_sessions.lock().expect("fake sessions のロックが壊れています");
    let sid = state.next_sid;
    state.next_sid += 1;
    state.sessions.insert(sid, SessionState { endpoint, live: true });
    format!("g{}-s{sid}", state.generation)
  };
  let response_json = json!({
    "jsonrpc": "2.0",
    "id": id,
    "result": {
      "protocolVersion": MCP_PROTOCOL_VERSION,
      "capabilities": {},
      "serverInfo": { "name": "fake-takt-endpoint-mbt", "version": "0.0.0" }
    }
  });
  let payload = serde_json::to_vec(&response_json).expect("応答 JSON を直列化できます");
  let header = format!(
    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nMcp-Session-Id: {session_id}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
    payload.len()
  );
  stream.write_all(header.as_bytes()).await?;
  stream.write_all(&payload).await?;
  stream.shutdown().await?;
  Ok(())
}

/// 主テスト：Endpoint 1 / 2 に別ポート＋別 Bearer トークンを割り当てる。
#[quint_run(
  spec = "../specs/quint/mcp-http-session-endpoint/sessionEndpoint.qnt",
  main = "fixed",
  max_samples = 200,
  max_steps = 25,
  seed = "0x365"
)]
fn mbt_registry_matches_mcp_http_session_endpoint_spec() -> impl Driver {
  SessionEndpointDriver::distinct_ports_and_tokens()
}

/// トークン単独変更テスト（必須）：Endpoint 1 / 2 に同一ポート＋別 Bearer トークンを割り当て、
/// fake サーバーが `Authorization` ヘッダで endpoint を判別する。
#[quint_run(
  spec = "../specs/quint/mcp-http-session-endpoint/sessionEndpoint.qnt",
  main = "fixed",
  max_samples = 200,
  max_steps = 25,
  seed = "0x365"
)]
fn mbt_registry_matches_mcp_http_session_endpoint_token_rotation_spec() -> impl Driver {
  SessionEndpointDriver::same_port_distinct_tokens()
}
