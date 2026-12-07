//! 呼び出しごとの 1 つの絶対期限（#576 要因2、`docs/design/issue-576.md` §3.3・§3.7）を、
//! 応答の先頭と本文の時間を操れる偽の HTTP サーバーで確かめる。
//!
//! 時計は止めて（`start_paused`）進めます。止めた時計は、ランタイムにすることが無くなると次の
//! 期限まで進みます。TCP の待ちもランタイムからは「することが無い」に見えるので、ループバックの
//! TCP を使うと、応答が届く前に時計が期限まで飛びます。そこで、試験のビルドだけ接続を
//! 同じプロセスの中の管（[`tokio::io::duplex`]）に差し替え（[`Connector`]）、偽のサーバーも同じ
//! ランタイムで動かします。遅れはサーバーの `tokio::time::sleep` で作るので、時計はその時刻まで
//! 進みます。

use std::{
  future::Future,
  pin::Pin,
  sync::{Arc, Mutex},
  task::{Context, Poll},
  time::Duration,
};

use hyper_util::{
  client::legacy::connect::{Connected, Connection, HttpConnector},
  rt::TokioIo,
};
use serde_json::{json, Value};
use tokio::{
  io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader, DuplexStream},
  net::TcpStream,
  sync::{mpsc, Notify},
  time::Instant,
};

use super::{HttpReadHandle, HttpSession, SessionInner, CLOSE_TIMEOUT};
use crate::{
  config::{HttpMcpServer, HttpServerEndpoint},
  mcp::{CallError, ToolCaller, TransportError},
};

/// 試験のビルドの接続の張り方。普段は本番と同じ TCP で、偽のサーバーへは管でつなぎます。
#[derive(Clone)]
pub(super) enum Connector {
  Tcp(HttpConnector),
  /// 接続のたびに管を作り、サーバー側の端を偽のサーバーへ渡す。
  Memory(mpsc::UnboundedSender<DuplexStream>),
}

impl From<HttpConnector> for Connector {
  fn from(connector: HttpConnector) -> Self {
    Connector::Tcp(connector)
  }
}

pub(super) enum Stream {
  Tcp(TokioIo<TcpStream>),
  Memory(TokioIo<DuplexStream>),
}

type ConnectError = Box<dyn std::error::Error + Send + Sync>;

impl tower_service::Service<hyper::Uri> for Connector {
  type Error = ConnectError;
  type Future = Pin<Box<dyn Future<Output = Result<Stream, ConnectError>> + Send>>;
  type Response = Stream;

  fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), ConnectError>> {
    match self {
      | Connector::Tcp(connector) => connector.poll_ready(cx).map_err(Into::into),
      | Connector::Memory(_) => Poll::Ready(Ok(())),
    }
  }

  fn call(&mut self, uri: hyper::Uri) -> Self::Future {
    match self {
      | Connector::Tcp(connector) => {
        let connecting = connector.call(uri);
        Box::pin(async move { Ok(Stream::Tcp(connecting.await?)) })
      },
      | Connector::Memory(server) => {
        let (client, accepted) = tokio::io::duplex(64 * 1024);
        let sent = server.send(accepted).map_err(|_| ConnectError::from("偽のサーバーが止まっています"));
        Box::pin(async move { sent.map(|()| Stream::Memory(TokioIo::new(client))) })
      },
    }
  }
}

impl Connection for Stream {
  fn connected(&self) -> Connected {
    match self {
      | Stream::Tcp(stream) => stream.connected(),
      | Stream::Memory(_) => Connected::new(),
    }
  }
}

impl hyper::rt::Read for Stream {
  fn poll_read(
    self: Pin<&mut Self>,
    cx: &mut Context<'_>,
    buf: hyper::rt::ReadBufCursor<'_>,
  ) -> Poll<std::io::Result<()>> {
    match self.get_mut() {
      | Stream::Tcp(stream) => Pin::new(stream).poll_read(cx, buf),
      | Stream::Memory(stream) => Pin::new(stream).poll_read(cx, buf),
    }
  }
}

impl hyper::rt::Write for Stream {
  fn poll_write(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<std::io::Result<usize>> {
    match self.get_mut() {
      | Stream::Tcp(stream) => Pin::new(stream).poll_write(cx, buf),
      | Stream::Memory(stream) => Pin::new(stream).poll_write(cx, buf),
    }
  }

  fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
    match self.get_mut() {
      | Stream::Tcp(stream) => Pin::new(stream).poll_flush(cx),
      | Stream::Memory(stream) => Pin::new(stream).poll_flush(cx),
    }
  }

  fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
    match self.get_mut() {
      | Stream::Tcp(stream) => Pin::new(stream).poll_shutdown(cx),
      | Stream::Memory(stream) => Pin::new(stream).poll_shutdown(cx),
    }
  }
}

/// 1 回の呼び出しの期限（T）。
const T: Duration = Duration::from_secs(15);
const SECOND: Duration = Duration::from_secs(1);

/// 偽のサーバーが受けた 1 つの要求。
#[derive(Clone, Debug)]
struct Received {
  /// `DELETE`、または JSON-RPC の
  /// method（`initialize`・`notifications/initialized`・`tools/call`）。
  kind: String,
}

/// 1 つの要求への応え方。
enum Reply {
  /// `head_after` のあとに応答の先頭を返し、`body` のとおりに本文を返す。
  Respond { head_after: Duration, status: u16, session_id: Option<String>, body: Body },
  /// `after` のあとに、応答を返さずに接続を閉じる（呼び出し側では I/O の失敗になる）。
  Drop { after: Duration },
}

enum Body {
  /// `after` のあとに本文を返す。
  After(Duration, Value),
  /// 本文を返さずに止める。
  Stall,
}

impl Reply {
  fn ok(head_after: Duration, session_id: Option<&str>, body: Body) -> Reply {
    Reply::Respond { head_after, status: 200, session_id: session_id.map(str::to_owned), body }
  }
}

type Script = dyn Fn(&str, usize) -> Reply + Send + Sync;

/// 応え方を台本で決める偽の takt-mcp HTTP サーバー。台本は、要求の種類と、その種類の何番目
/// （0 始まり）かを受け取ります。
struct FakeServer {
  server:    HttpMcpServer,
  connector: mpsc::UnboundedSender<DuplexStream>,
  received:  Arc<Mutex<Vec<Received>>>,
  arrived:   Arc<Notify>,
}

impl FakeServer {
  async fn start(script: impl Fn(&str, usize) -> Reply + Send + Sync + 'static) -> FakeServer {
    let (connector, mut accepted) = mpsc::unbounded_channel::<DuplexStream>();
    let received = Arc::new(Mutex::new(Vec::new()));
    let arrived = Arc::new(Notify::new());
    let script: Arc<Script> = Arc::new(script);
    {
      let received = received.clone();
      let arrived = arrived.clone();
      tokio::spawn(async move {
        while let Some(stream) = accepted.recv().await {
          tokio::spawn(serve(stream, script.clone(), received.clone(), arrived.clone()));
        }
      });
    }
    // 接続は管で張るので、URL の宛先へは届きません。
    let server = HttpMcpServer {
      endpoint:      HttpServerEndpoint::try_from("http://127.0.0.1:9/").expect("ループバックの URL を解釈できます"),
      authorization: ["Bearer", "fake"].join(" "),
    };
    FakeServer { server, connector, received, arrived }
  }

  fn session(&self) -> HttpSession {
    HttpSession::with_connector(self.server.clone(), Connector::Memory(self.connector.clone()))
  }

  fn read_handle(&self) -> HttpReadHandle {
    HttpReadHandle::with_session(self.session(), T)
  }

  fn write_handle(&self) -> HttpReadHandle {
    HttpReadHandle::with_session_for_write(self.session(), T)
  }

  fn count(&self, kind: &str) -> usize {
    self.received.lock().expect("記録のロックが壊れています").iter().filter(|r| r.kind == kind).count()
  }

  fn received(&self) -> Vec<Received> {
    self.received.lock().expect("記録のロックが壊れています").clone()
  }

  /// `kind` の要求が `count` 件届くまで待つ。止めた時計で `limit` を過ぎたら諦めます。
  async fn wait_for(&self, kind: &str, count: usize, limit: Duration) -> bool {
    let until = Instant::now() + limit;
    loop {
      let notified = self.arrived.notified();
      if self.count(kind) >= count {
        return true;
      }
      if tokio::time::timeout_at(until, notified).await.is_err() {
        return self.count(kind) >= count;
      }
    }
  }
}

async fn serve(
  stream: impl AsyncRead + AsyncWrite + Unpin,
  script: Arc<Script>,
  received: Arc<Mutex<Vec<Received>>>,
  arrived: Arc<Notify>,
) {
  let mut reader = BufReader::new(stream);
  let mut request_line = String::new();
  if reader.read_line(&mut request_line).await.unwrap_or(0) == 0 {
    return;
  }
  let method = request_line.split_whitespace().next().unwrap_or("").to_owned();
  let mut content_length = 0usize;
  loop {
    let mut header = String::new();
    let read = reader.read_line(&mut header).await.unwrap_or(0);
    if read == 0 || header == "\r\n" || header == "\n" {
      break;
    }
    if let Some((name, value)) = header.split_once(':') {
      if name.eq_ignore_ascii_case("content-length") {
        content_length = value.trim().parse().unwrap_or(0);
      }
    }
  }
  let mut body = vec![0u8; content_length];
  if content_length > 0 && reader.read_exact(&mut body).await.is_err() {
    return;
  }
  let mut stream = reader.into_inner();
  let (kind, id) = if method == "DELETE" {
    ("DELETE".to_owned(), Value::Null)
  } else {
    let request: Value = serde_json::from_slice(&body).expect("JSON-RPC の要求を解釈できます");
    (
      request.get("method").and_then(Value::as_str).unwrap_or("").to_owned(),
      request.get("id").cloned().unwrap_or(Value::Null),
    )
  };
  let nth = {
    let mut log = received.lock().expect("記録のロックが壊れています");
    let nth = log.iter().filter(|r| r.kind == kind).count();
    log.push(Received { kind: kind.clone() });
    nth
  };
  arrived.notify_waiters();
  if kind == "DELETE" {
    let _ = stream.write_all(b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
    let _ = stream.shutdown().await;
    return;
  }
  match script(&kind, nth) {
    | Reply::Drop { after } => {
      tokio::time::sleep(after).await;
      drop(stream);
    },
    | Reply::Respond { head_after, status, session_id, body } => {
      tokio::time::sleep(head_after).await;
      let (body_after, payload) = match body {
        | Body::After(after, mut value) => {
          if let Some(object) = value.as_object_mut() {
            object.insert("id".to_owned(), id);
          }
          (Some(after), serde_json::to_vec(&value).expect("応答を直列化できます"))
        },
        // 長さだけ申告して、本文を返しません。
        | Body::Stall => (None, b"{\"jsonrpc\":\"2.0\"}".to_vec()),
      };
      let session_header = session_id.map(|id| format!("Mcp-Session-Id: {id}\r\n")).unwrap_or_default();
      let reason = match status {
        | 200 => "OK",
        | 202 => "Accepted",
        | 404 => "Not Found",
        | _ => "Other",
      };
      let head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\n{session_header}Content-Length: {}\r\nConnection: close\r\n\r\n",
        payload.len()
      );
      if stream.write_all(head.as_bytes()).await.is_err() {
        return;
      }
      let _ = stream.flush().await;
      match body_after {
        | Some(after) => {
          tokio::time::sleep(after).await;
          let _ = stream.write_all(&payload).await;
          let _ = stream.shutdown().await;
        },
        | None => std::future::pending::<()>().await,
      }
    },
  }
}

fn initialize_result() -> Value {
  json!({ "jsonrpc": "2.0", "result": { "protocolVersion": "2025-06-18", "capabilities": {} } })
}

fn tool_result() -> Value {
  json!({ "jsonrpc": "2.0", "result": { "content": [{ "type": "text", "text": "ok" }] } })
}

fn session_expired() -> Value {
  json!({ "jsonrpc": "2.0", "error": { "code": -32001, "message": "Session not found" } })
}

/// 即座に確立できる応え方。`initialize` は `s<n>` のセッションを返します。
fn quick_establishment(kind: &str, nth: usize) -> Option<Reply> {
  match kind {
    | "initialize" => {
      Some(Reply::ok(Duration::ZERO, Some(&format!("s{nth}")), Body::After(Duration::ZERO, initialize_result())))
    },
    | "notifications/initialized" => Some(Reply::Respond {
      head_after: Duration::ZERO,
      status:     202,
      session_id: None,
      body:       Body::After(Duration::ZERO, json!({})),
    }),
    | _ => None,
  }
}

async fn call(handle: &mut HttpReadHandle) -> Result<String, CallError> {
  handle.call_tool("takt_list_goals", json!({})).await
}

fn transport(result: Result<String, CallError>) -> TransportError {
  match result {
    | Err(CallError::Transport(error)) => error,
    | other => panic!("輸送の失敗を期待しました: {other:?}"),
  }
}

#[test]
fn establish_wait_covers_two_round_trips_and_the_close() {
  // 確立の 1 往復は request_timeout で終わるので、鍵を持つ間は 2 往復と DELETE が上限です。
  assert_eq!(SessionInner::establish_wait(T), T * 2 + CLOSE_TIMEOUT);
}

#[tokio::test(start_paused = true)]
async fn a_stalled_body_after_a_late_head_times_out_at_the_call_deadline() {
  // 先頭を T − 1 秒で返し、本文を止める。呼び出しは T で時間切れです（直す前は 2T − 1 秒）。
  let server = FakeServer::start(|kind, nth| {
    quick_establishment(kind, nth).unwrap_or_else(|| Reply::ok(T - SECOND, None, Body::Stall))
  })
  .await;
  let mut handle = server.read_handle();
  handle.connect().await.expect("確立できます");

  let started = Instant::now();
  let error = transport(call(&mut handle).await);

  assert!(matches!(error, TransportError::Timeout(15)), "送ったあとの時間切れです: {error:?}");
  assert_eq!(started.elapsed(), T, "本文の段は、呼び出しの期限の残りで打ち切ります");
}

#[tokio::test(start_paused = true)]
async fn a_slow_establishment_returns_not_sent_timeout_at_the_deadline_and_still_saves_the_session() {
  // initialize を T − 1 秒、notifications/initialized を T − 1 秒で返す。どちらの往復も T の内側
  // なので確立は成功するが、呼び出しは T で離れる。確立のタスクは最後まで走ってセッションを
  // 保存し、次の呼び出しは確立し直さずに送る。
  let server = FakeServer::start(|kind, nth| match kind {
    | "initialize" => Reply::ok(T - SECOND, Some(&format!("s{nth}")), Body::After(Duration::ZERO, initialize_result())),
    | "notifications/initialized" => Reply::Respond {
      head_after: T - SECOND,
      status:     202,
      session_id: None,
      body:       Body::After(Duration::ZERO, json!({})),
    },
    | _ => Reply::ok(Duration::ZERO, None, Body::After(Duration::ZERO, tool_result())),
  })
  .await;
  let mut handle = server.read_handle();

  let started = Instant::now();
  let error = transport(call(&mut handle).await);

  assert!(matches!(error, TransportError::NotSentTimeout(15)), "確立の期限切れは送る前の期限切れです: {error:?}");
  assert_eq!(started.elapsed(), T, "確立の待ちは呼び出しの期限で打ち切ります");
  assert_eq!(server.count("tools/call"), 0, "道具は送っていません");

  // 確立のタスクが notifications/initialized の応答を受けてセッションを保存するまで進める。
  tokio::time::sleep(T).await;
  assert_eq!(handle.session_count(), 1, "確立のタスクが作り終えたセッションを保存しています");

  assert_eq!(call(&mut handle).await.expect("保存されたセッションで送れます"), "ok");
  assert_eq!(server.count("initialize"), 1, "確立し直していません: {:?}", server.received());
}

#[tokio::test(start_paused = true)]
async fn a_resend_after_an_io_failure_is_cut_at_the_remaining_deadline() {
  // 1 回目は 5 秒で接続が切れ、送り直しは先頭を T − 1 秒で返す。送り直しは期限の残り
  // （10 秒）で打ち切られ、呼び出しは T で時間切れです。
  let server = FakeServer::start(|kind, nth| {
    quick_establishment(kind, nth).unwrap_or_else(|| match nth {
      | 0 => Reply::Drop { after: Duration::from_secs(5) },
      | _ => Reply::ok(T - SECOND, None, Body::After(Duration::ZERO, tool_result())),
    })
  })
  .await;
  let mut handle = server.read_handle();
  handle.connect().await.expect("確立できます");

  let started = Instant::now();
  let error = transport(call(&mut handle).await);

  assert!(matches!(error, TransportError::Timeout(15)), "送り直しの時間切れです: {error:?}");
  assert_eq!(started.elapsed(), T, "送り直しも同じ期限の中です");
  assert_eq!(server.count("tools/call"), 2, "1 回だけ送り直しています");
}

#[tokio::test(start_paused = true)]
async fn an_io_failure_seen_after_the_deadline_is_not_resent() {
  // 接続の失敗を呼び出しが受け取ったのが期限のあとなら、送り直さずに最初の失敗（結果不明）を
  // 返します。呼び出しを止めている間に接続を切り、期限を過ぎてから呼び出しを進めることで、
  // 「期限を過ぎてから落ちた」状態を作ります（本番では、期限の時刻に遅れて poll された場合）。
  let server = FakeServer::start(|kind, nth| {
    quick_establishment(kind, nth).unwrap_or_else(|| match nth {
      | 0 => Reply::Drop { after: SECOND },
      | _ => Reply::ok(Duration::ZERO, None, Body::After(Duration::ZERO, tool_result())),
    })
  })
  .await;
  let mut handle = server.read_handle();
  handle.connect().await.expect("確立できます");

  let mut calling = Box::pin(call(&mut handle));
  tokio::select! {
    biased;
    arrived = server.wait_for("tools/call", 1, T) => assert!(arrived, "1 回目の tools/call が届きます"),
    result = &mut calling => panic!("1 回目が届く前に呼び出しが終わりました: {result:?}"),
  }
  // 呼び出しを poll しない間に、接続が切れ、期限を過ぎる。
  tokio::time::sleep(T + SECOND).await;
  let error = transport(calling.await);

  assert!(matches!(error, TransportError::Io(_)), "期限のあとの切断は、そのまま結果不明です: {error:?}");
  assert_eq!(server.count("tools/call"), 1, "期限を過ぎてからは送り直しません: {:?}", server.received());
}

#[tokio::test(start_paused = true)]
async fn a_session_established_after_the_deadline_does_not_send_the_tool() {
  // 確立のタスクが期限の前に終わっていても、呼び出しが poll されたのが期限のあとなら、道具を
  // 送らずに送る前の期限切れを返します（書き込みを結果不明にしません）。
  // notifications/initialized の応答を 1 秒遅らせ、確立が終わる前に呼び出しの poll を止める。
  let server = FakeServer::start(|kind, nth| match kind {
    | "notifications/initialized" => Reply::Respond {
      head_after: SECOND,
      status:     202,
      session_id: None,
      body:       Body::After(Duration::ZERO, json!({})),
    },
    | _ => quick_establishment(kind, nth)
      .unwrap_or_else(|| Reply::ok(Duration::ZERO, None, Body::After(Duration::ZERO, tool_result()))),
  })
  .await;
  let mut handle = server.write_handle();

  let mut calling = Box::pin(call(&mut handle));
  tokio::select! {
    biased;
    arrived = server.wait_for("notifications/initialized", 1, T) => assert!(arrived, "確立が始まります"),
    result = &mut calling => panic!("確立が届く前に呼び出しが終わりました: {result:?}"),
  }
  // 呼び出しを poll しない間に、確立が終わり、期限を過ぎる。
  tokio::time::sleep(T + SECOND).await;
  let error = transport(calling.await);

  assert!(matches!(error, TransportError::NotSentTimeout(15)), "送る前の期限切れです: {error:?}");
  assert_eq!(server.count("tools/call"), 0, "期限を過ぎてからは道具を送りません: {:?}", server.received());
}

#[tokio::test(start_paused = true)]
async fn a_connect_resumed_after_the_deadline_is_a_not_sent_timeout_but_keeps_the_session() {
  // 書き込みの前の connect も、期限のあとに再開したら、確立が終わっていても期限切れを返します。
  // 作り終えたセッションは保存されていて、次の要求が使えます。
  let server = FakeServer::start(|kind, nth| match kind {
    | "notifications/initialized" => Reply::Respond {
      head_after: SECOND,
      status:     202,
      session_id: None,
      body:       Body::After(Duration::ZERO, json!({})),
    },
    | _ => quick_establishment(kind, nth)
      .unwrap_or_else(|| Reply::ok(Duration::ZERO, None, Body::After(Duration::ZERO, tool_result()))),
  })
  .await;
  let mut handle = server.write_handle();

  let error = {
    let mut connecting = Box::pin(handle.connect());
    tokio::select! {
      biased;
      arrived = server.wait_for("notifications/initialized", 1, T) => assert!(arrived, "確立が始まります"),
      result = &mut connecting => panic!("確立が届く前に connect が終わりました: {result:?}"),
    }
    tokio::time::sleep(T + SECOND).await;
    connecting.await.expect_err("期限のあとに再開した connect は期限切れです")
  };

  assert!(matches!(error, TransportError::NotSentTimeout(15)), "送る前の期限切れです: {error:?}");
  assert_eq!(handle.session_count(), 1, "作り終えたセッションは保存されています");
  assert_eq!(server.count("initialize"), 1);
}

#[tokio::test(start_paused = true)]
async fn recreating_an_expired_session_and_retrying_stay_within_the_deadline() {
  // 1 回目は 5 秒で 404（-32001）を返す。作り直しの確立は 2 秒ずつの 2 往復、再試行は先頭を
  // T − 1 秒で返す。再試行は期限の残り（6 秒）で打ち切られ、呼び出しは T で時間切れです。
  let server = FakeServer::start(|kind, nth| match (kind, nth) {
    | ("initialize", 0) | ("notifications/initialized", 0) => quick_establishment(kind, nth).expect("確立の応答です"),
    | ("initialize", _) => {
      Reply::ok(2 * SECOND, Some(&format!("s{nth}")), Body::After(Duration::ZERO, initialize_result()))
    },
    | ("notifications/initialized", _) => Reply::Respond {
      head_after: 2 * SECOND,
      status:     202,
      session_id: None,
      body:       Body::After(Duration::ZERO, json!({})),
    },
    | (_, 0) => Reply::Respond {
      head_after: Duration::from_secs(5),
      status:     404,
      session_id: None,
      body:       Body::After(Duration::ZERO, session_expired()),
    },
    | _ => Reply::ok(T - SECOND, None, Body::After(Duration::ZERO, tool_result())),
  })
  .await;
  let mut handle = server.read_handle();
  handle.connect().await.expect("確立できます");

  let started = Instant::now();
  let error = transport(call(&mut handle).await);

  assert!(matches!(error, TransportError::Timeout(15)), "再試行の時間切れです: {error:?}");
  assert_eq!(started.elapsed(), T, "作り直しと再試行は同じ期限の中です");
  assert_eq!(server.count("initialize"), 2, "セッションを 1 回作り直しています");
  assert_eq!(server.count("tools/call"), 2, "1 回だけ再試行しています");
}

#[tokio::test(start_paused = true)]
async fn connect_before_a_write_returns_not_sent_timeout_at_the_request_timeout() {
  // 書き込みの前の接続の確かめも、request_timeout で送る前の期限切れを返します。
  let server = FakeServer::start(|kind, nth| match kind {
    | "initialize" => Reply::ok(T - SECOND, Some(&format!("s{nth}")), Body::After(Duration::ZERO, initialize_result())),
    | _ => Reply::Respond {
      head_after: T - SECOND,
      status:     202,
      session_id: None,
      body:       Body::After(Duration::ZERO, json!({})),
    },
  })
  .await;
  let mut handle = server.write_handle();

  let started = Instant::now();
  let error = handle.connect().await.expect_err("確立が T を超えます");

  assert!(matches!(error, TransportError::NotSentTimeout(15)), "送る前の期限切れです: {error:?}");
  assert_eq!(started.elapsed(), T);
}

#[tokio::test(start_paused = true)]
async fn an_initialize_whose_body_times_out_is_closed_by_its_session_id() {
  // initialize の先頭で Mcp-Session-Id を受け取ったあと本文が止まると、本文の段の時間切れの
  // あとで、確立は使い捨てのセッションを DELETE で閉じる。往復の全体を 1 つの期限で包むと、
  // 先頭の ID を失って閉じられません。
  let server = FakeServer::start(|kind, nth| match kind {
    | "initialize" => Reply::ok(Duration::ZERO, Some(&format!("s{nth}")), Body::Stall),
    | _ => Reply::ok(Duration::ZERO, None, Body::After(Duration::ZERO, tool_result())),
  })
  .await;
  let mut handle = server.read_handle();

  let error = handle.connect().await.expect_err("initialize の本文が届きません");

  assert!(matches!(error, TransportError::NotSentTimeout(15)), "送る前の期限切れです: {error:?}");
  assert!(
    server.wait_for("DELETE", 1, CLOSE_TIMEOUT).await,
    "使い捨てのセッションを閉じています: {:?}",
    server.received()
  );
  assert_eq!(handle.session_count(), 0);
}

#[tokio::test(start_paused = true)]
async fn a_write_connect_then_call_takes_at_most_two_request_timeouts() {
  // 書き込みは connect のあとに呼び出しを送る。connect は確立に T − 1 秒、呼び出しは先頭を
  // T − 1 秒で返して本文を止める。それぞれ T の期限なので、全体は 2T を超えません。
  let server = FakeServer::start(|kind, nth| match kind {
    | "initialize" => Reply::ok(T - SECOND, Some(&format!("s{nth}")), Body::After(Duration::ZERO, initialize_result())),
    | "notifications/initialized" => quick_establishment(kind, nth).expect("確立の応答です"),
    | _ => Reply::ok(T - SECOND, None, Body::Stall),
  })
  .await;
  let mut handle = server.write_handle();

  let started = Instant::now();
  handle.connect().await.expect("確立は T の内側で終わります");
  let error = transport(call(&mut handle).await);

  assert!(matches!(error, TransportError::Timeout(15)), "送ったあとの時間切れです: {error:?}");
  assert!(started.elapsed() <= T * 2, "書き込みの全体は 2T 以内です: {:?}", started.elapsed());
}
