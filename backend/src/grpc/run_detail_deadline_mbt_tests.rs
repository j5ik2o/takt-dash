//! `specs/quint/run-detail-deadline/runDetailDeadline.qnt`（`fixed`）の `--mbt` トレースを
//! 実コードの [`detached`]・[`AwaitedCaller`]・[`within_budget`]・[`RUN_DETAIL_BUDGET`] および
//! `frontend/web/src/grpc/client.ts` の `RUN_DETAIL_DEADLINE_MS` へリプレイする Quint MBT テスト。

use std::{
  fs,
  future::Future,
  path::Path,
  pin::Pin,
  sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
  },
  task::Poll,
  time::Duration,
};

use quint_connect::{quint_run, switch, Driver, Result, State, Step};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::{
  runtime::Runtime,
  sync::{oneshot, Mutex as AsyncMutex},
  time::Instant,
};
use tonic::{Code, Status};

use super::{detached_read::detached, run_detail::within_budget, RUN_DETAIL_BUDGET};
use crate::{
  domain::RunSlug,
  mcp::{CallError, ToolCaller, ToolError, TransportError},
};

const CALLS: i64 = 3;
const FAR_FUTURE_DELTA: i64 = 1000;

type ReqOutput = std::result::Result<std::result::Result<(), Status>, tokio::time::error::Elapsed>;
type ReqFuture = Pin<Box<dyn Future<Output = ReqOutput> + Send>>;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize)]
#[serde(tag = "tag")]
enum OpPhase {
  #[serde(rename = "OpNone")]
  None,
  #[serde(rename = "OpInit")]
  Init,
  #[serde(rename = "OpCalling")]
  Calling,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OutcomeState {
  id:          i64,
  result:      String,
  elapsed:     i64,
  found_ready: bool,
  during_init: bool,
}

#[derive(Debug, Eq, PartialEq, Deserialize)]
struct RunDetailDeadlineState {
  #[serde(rename = "fixed::runDetailDeadline::now")]
  now:              i64,
  #[serde(rename = "fixed::runDetailDeadline::procReady")]
  proc_ready:       bool,
  #[serde(rename = "fixed::runDetailDeadline::spawns")]
  spawns:           i64,
  #[serde(rename = "fixed::runDetailDeadline::killedByCancel")]
  killed_by_cancel: bool,
  #[serde(rename = "fixed::runDetailDeadline::opPhase")]
  op_phase:         OpPhase,
  #[serde(rename = "fixed::runDetailDeadline::opEventAt")]
  op_event_at:      i64,
  #[serde(rename = "fixed::runDetailDeadline::opCallsLeft")]
  op_calls_left:    i64,
  #[serde(rename = "fixed::runDetailDeadline::opOrphan")]
  op_orphan:        bool,
  #[serde(rename = "fixed::runDetailDeadline::reqCount")]
  req_count:        i64,
  #[serde(rename = "fixed::runDetailDeadline::reqActive")]
  req_active:       bool,
  #[serde(rename = "fixed::runDetailDeadline::reqStartedAt")]
  req_started_at:   i64,
  #[serde(rename = "fixed::runDetailDeadline::reqQueued")]
  req_queued:       bool,
  #[serde(rename = "fixed::runDetailDeadline::reqFoundReady")]
  req_found_ready:  bool,
  #[serde(rename = "fixed::runDetailDeadline::outcomes")]
  outcomes:         Vec<OutcomeState>,
  #[serde(rename = "fixed::runDetailDeadline::waitingTasks")]
  waiting_tasks:    i64,
  #[serde(rename = "fixed::runDetailDeadline::abandonedOps")]
  abandoned_ops:    i64,
  #[serde(rename = "fixed::runDetailDeadline::orphanCalls")]
  orphan_calls:     i64,
}

struct SharedState {
  proc_ready:       bool,
  spawns:           i64,
  killed_by_cancel: bool,
  op_phase:         OpPhase,
  op_calls_left:    i64,
  op_owner:         Option<Arc<AtomicBool>>,
  init_tx:          Option<oneshot::Sender<()>>,
  call_tx:          Option<oneshot::Sender<()>>,
  abandoned_ops:    i64,
  orphan_calls:     i64,
}

impl Default for SharedState {
  fn default() -> Self {
    Self {
      proc_ready:       false,
      spawns:           0,
      killed_by_cancel: false,
      op_phase:         OpPhase::None,
      op_calls_left:    0,
      op_owner:         None,
      init_tx:          None,
      call_tx:          None,
      abandoned_ops:    0,
      orphan_calls:     0,
    }
  }
}

struct CancelGuard {
  shared: Arc<Mutex<SharedState>>,
  armed:  bool,
}

impl CancelGuard {
  fn arm(shared: Arc<Mutex<SharedState>>) -> Self {
    Self { shared, armed: true }
  }

  fn disarm(&mut self) {
    self.armed = false;
  }
}

impl Drop for CancelGuard {
  fn drop(&mut self) {
    if self.armed {
      let mut state = self.shared.lock().expect("共有状態のロックが壊れています");
      state.killed_by_cancel = true;
      state.op_phase = OpPhase::None;
      state.proc_ready = false;
      state.op_owner = None;
      state.init_tx = None;
      state.call_tx = None;
    }
  }
}

struct FakeToolCaller {
  shared: Arc<Mutex<SharedState>>,
}

impl FakeToolCaller {
  fn new(shared: Arc<Mutex<SharedState>>) -> Self {
    Self { shared }
  }
}

impl ToolCaller for FakeToolCaller {
  fn ensure_started<'a>(
    &'a mut self,
  ) -> Pin<Box<dyn Future<Output = std::result::Result<(), TransportError>> + Send + 'a>> {
    let shared = self.shared.clone();
    Box::pin(async move {
      let rx = {
        let mut state = shared.lock().expect("共有状態のロックが壊れています");
        if state.proc_ready {
          return Ok(());
        }
        let (tx, rx) = oneshot::channel();
        state.spawns += 1;
        state.op_phase = OpPhase::Init;
        state.init_tx = Some(tx);
        rx
      };
      let mut guard = CancelGuard::arm(shared.clone());
      match rx.await {
        | Ok(()) => {
          guard.disarm();
          shared.lock().expect("共有状態のロックが壊れています").proc_ready = true;
          Ok(())
        },
        | Err(_) => {
          guard.disarm();
          Err(TransportError::Io("MBT ドライバのリセットで初期化待機が閉じました".to_owned()))
        },
      }
    })
  }

  fn call_tool<'a>(
    &'a mut self,
    _name: &'a str,
    _arguments: Value,
  ) -> Pin<Box<dyn Future<Output = std::result::Result<String, CallError>> + Send + 'a>> {
    let shared = self.shared.clone();
    Box::pin(async move {
      let rx = {
        let mut state = shared.lock().expect("共有状態のロックが壊れています");
        if state.op_owner.as_ref().is_some_and(|alive| !alive.load(Ordering::SeqCst)) {
          state.orphan_calls += 1;
        }
        let (tx, rx) = oneshot::channel();
        state.op_phase = OpPhase::Calling;
        state.call_tx = Some(tx);
        rx
      };
      let mut guard = CancelGuard::arm(shared.clone());
      match rx.await {
        | Ok(()) => {
          guard.disarm();
          Ok(String::new())
        },
        | Err(_) => {
          guard.disarm();
          Err(CallError::Transport(TransportError::Io("MBT ドライバのリセットで呼び出し待機が閉じました".to_owned())))
        },
      }
    })
  }

  fn connection_key(&self) -> String {
    "mbt-run-detail-deadline".to_owned()
  }
}

struct ActiveRequest {
  fut:        ReqFuture,
  alive:      Arc<AtomicBool>,
  dequeue_tx: Option<oneshot::Sender<()>>,
}

struct RunDetailDeadlineDriver {
  runtime:         Runtime,
  origin:          Instant,
  web_deadline:    Duration,
  shared:          Arc<Mutex<SharedState>>,
  handle:          Arc<AsyncMutex<FakeToolCaller>>,
  active_req:      Option<ActiveRequest>,
  op_event_at:     i64,
  req_count:       i64,
  req_started_at:  i64,
  req_queued:      bool,
  req_found_ready: bool,
  outcomes:        Vec<OutcomeState>,
}

fn load_web_run_detail_deadline() -> Duration {
  let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../frontend/web/src/grpc/client.ts");
  let source = fs::read_to_string(&path).expect("frontend/web/src/grpc/client.ts を読めます");
  let prefix = "export const RUN_DETAIL_DEADLINE_MS = ";
  let line = source
    .lines()
    .find_map(|line| line.trim().strip_prefix(prefix))
    .expect("RUN_DETAIL_DEADLINE_MS の定義が見つかります");
  let raw = line.trim_end_matches(';').trim().replace('_', "");
  let millis: u64 = raw.parse().expect("RUN_DETAIL_DEADLINE_MS は正の整数ミリ秒です");
  Duration::from_millis(millis)
}

fn test_run_slug() -> RunSlug {
  RunSlug::try_from("20261202-000000-mbt").expect("テスト用 run_slug は有効です")
}

fn build_paused_runtime() -> (Runtime, Instant) {
  let runtime = tokio::runtime::Builder::new_current_thread()
    .enable_time()
    .start_paused(true)
    .build()
    .expect("仮想時計付き単一スレッド Tokio ランタイムを作成できます");
  let origin = runtime.block_on(async { Instant::now() });
  (runtime, origin)
}

fn poll_once<F: Future + Unpin>(fut: &mut F) -> impl Future<Output = Poll<F::Output>> + '_ {
  std::future::poll_fn(|cx| Poll::Ready(Pin::new(&mut *fut).poll(cx)))
}

impl Default for RunDetailDeadlineDriver {
  fn default() -> Self {
    let (runtime, origin) = build_paused_runtime();
    let shared = Arc::new(Mutex::new(SharedState::default()));
    let handle = Arc::new(AsyncMutex::new(FakeToolCaller::new(shared.clone())));
    Self {
      runtime,
      origin,
      web_deadline: load_web_run_detail_deadline(),
      shared,
      handle,
      active_req: None,
      op_event_at: 0,
      req_count: 0,
      req_started_at: 0,
      req_queued: false,
      req_found_ready: false,
      outcomes: Vec::new(),
    }
  }
}

impl State<RunDetailDeadlineDriver> for RunDetailDeadlineState {
  fn from_driver(driver: &RunDetailDeadlineDriver) -> Result<Self> {
    let now = driver.now_secs();
    let state = driver.shared.lock().expect("共有状態のロックが壊れています");
    let active_op = usize::from(state.op_phase != OpPhase::None);
    let waiting_tasks = Arc::strong_count(&driver.handle).saturating_sub(1 + active_op) as i64;
    let op_orphan =
      state.op_phase != OpPhase::None && state.op_owner.as_ref().is_some_and(|alive| !alive.load(Ordering::SeqCst));

    Ok(Self {
      now,
      proc_ready: state.proc_ready,
      spawns: state.spawns,
      killed_by_cancel: state.killed_by_cancel,
      op_phase: state.op_phase,
      op_event_at: driver.op_event_at,
      op_calls_left: state.op_calls_left,
      op_orphan,
      req_count: driver.req_count,
      req_active: driver.active_req.is_some(),
      req_started_at: driver.req_started_at,
      req_queued: driver.req_queued,
      req_found_ready: driver.req_found_ready,
      outcomes: driver.outcomes.clone(),
      waiting_tasks,
      abandoned_ops: state.abandoned_ops,
      orphan_calls: state.orphan_calls,
    })
  }
}

impl Driver for RunDetailDeadlineDriver {
  type State = RunDetailDeadlineState;

  #[allow(non_snake_case)]
  fn step(&mut self, step: &Step) -> Result {
    switch!(step {
      init => self.reset(),
      startRequest(initD, callD) => self.start_request(initD, callD),
      dequeue(initD, callD) => self.dequeue(initD, callD),
      initDone(callD) => self.init_done(callD),
      callDone(callD) => self.call_done(callD),
      budgetExpires => self.budget_expires(),
      advance(gap) => self.advance(gap),
      stutter => self.stutter(),
      abandonedDequeue => unreachable!("fixed（CHECK_WAITER = true）では到達不能です"),
      webDeadlineExpires => unreachable!("fixed（BUDGET < WEB_DEADLINE）では到達不能です"),
    })
  }
}

impl RunDetailDeadlineDriver {
  fn now_secs(&self) -> i64 {
    self.runtime.block_on(async { Instant::now().duration_since(self.origin).as_secs() as i64 })
  }

  fn drain_runtime(&self) {
    self.runtime.block_on(async {
      for _ in 0..32 {
        tokio::task::yield_now().await;
      }
    });
  }

  fn reset(&mut self) {
    if let Some(active) = self.active_req.take() {
      active.alive.store(false, Ordering::SeqCst);
      drop(active);
    }
    {
      let mut state = self.shared.lock().expect("共有状態のロックが壊れています");
      state.init_tx.take();
      state.call_tx.take();
    }
    self.drain_runtime();

    let (runtime, origin) = build_paused_runtime();
    let shared = Arc::new(Mutex::new(SharedState::default()));
    let handle = Arc::new(AsyncMutex::new(FakeToolCaller::new(shared.clone())));
    self.runtime = runtime;
    self.origin = origin;
    self.shared = shared;
    self.handle = handle;
    self.active_req = None;
    self.op_event_at = 0;
    self.req_count = 0;
    self.req_started_at = 0;
    self.req_queued = false;
    self.req_found_ready = false;
    self.outcomes.clear();
  }

  fn start_request(&mut self, init_d: i64, call_d: i64) {
    let now = self.now_secs();
    let (proc_ready, op_idle, waiting_tasks) = {
      let state = self.shared.lock().expect("共有状態のロックが壊れています");
      let active_op = usize::from(state.op_phase != OpPhase::None);
      let waiting = Arc::strong_count(&self.handle).saturating_sub(1 + active_op);
      (state.proc_ready, state.op_phase == OpPhase::None, waiting)
    };
    let can_start_now = op_idle && waiting_tasks == 0;

    self.req_count += 1;
    self.req_started_at = now;
    self.req_found_ready = proc_ready && can_start_now;
    self.req_queued = !can_start_now;

    let alive = Arc::new(AtomicBool::new(true));
    let (dequeue_tx, dequeue_rx) = if can_start_now {
      (None, None)
    } else {
      let (tx, rx) = oneshot::channel();
      (Some(tx), Some(rx))
    };

    let shared = self.shared.clone();
    let handle = self.handle.clone();
    let req_alive = alive.clone();
    let web_deadline = self.web_deadline;
    let _enter = self.runtime.enter();
    let started_instant = Instant::now();
    let slug = test_run_slug();

    let mut fut: ReqFuture = Box::pin(tokio::time::timeout(web_deadline, async move {
      within_budget(started_instant + RUN_DETAIL_BUDGET, &slug, async move {
        detached(handle, move |mut client| async move {
          if !req_alive.load(Ordering::SeqCst) {
            shared.lock().expect("共有状態のロックが壊れています").abandoned_ops += 1;
          }
          if let Some(rx) = dequeue_rx {
            if rx.await.is_err() {
              return Err(ToolError::Transport(TransportError::Io(
                "MBT ドライバのリセットで dequeue 待機が閉じました".to_owned(),
              )));
            }
          }
          {
            let mut state = shared.lock().expect("共有状態のロックが壊れています");
            state.op_calls_left = CALLS;
            state.op_owner = Some(req_alive.clone());
          }
          let mut completed_calls = 0;
          for remaining in (1..=CALLS).rev() {
            match client.call_tool("takt_get_run", json!({})).await {
              | Ok(_) => {
                completed_calls += 1;
                let mut state = shared.lock().expect("共有状態のロックが壊れています");
                state.op_calls_left = remaining - 1;
              },
              | Err(error) => {
                let mut state = shared.lock().expect("共有状態のロックが壊れています");
                state.op_phase = OpPhase::None;
                if completed_calls > 0 {
                  state.op_calls_left = 0;
                }
                state.op_owner = None;
                return Err(ToolError::from(error));
              },
            }
          }
          {
            let mut state = shared.lock().expect("共有状態のロックが壊れています");
            state.op_phase = OpPhase::None;
            state.op_calls_left = 0;
            state.op_owner = None;
          }
          Ok(())
        })
        .await
        .map_err(|error| Status::unavailable(error.to_string()))
      })
      .await
    }));

    drop(_enter);
    let initial_poll = self.runtime.block_on(poll_once(&mut fut));
    assert!(initial_poll.is_pending(), "要求開始直後に完了してはいけません");
    self.drain_runtime();

    if can_start_now {
      self.op_event_at = now + if proc_ready { call_d } else { init_d };
    }

    self.active_req = Some(ActiveRequest { fut, alive, dequeue_tx });
  }

  fn dequeue(&mut self, init_d: i64, call_d: i64) {
    let now = self.now_secs();
    let proc_ready = self.shared.lock().expect("共有状態のロックが壊れています").proc_ready;
    let tx = self
      .active_req
      .as_mut()
      .expect("dequeue 時は進行中要求が存在します")
      .dequeue_tx
      .take()
      .expect("dequeue ゲートが存在します");
    let _ = tx.send(());
    self.drain_runtime();
    self.req_queued = false;
    self.op_event_at = now + if proc_ready { call_d } else { init_d };
  }

  fn init_done(&mut self, call_d: i64) {
    let now = self.now_secs();
    let tx = self
      .shared
      .lock()
      .expect("共有状態のロックが壊れています")
      .init_tx
      .take()
      .expect("初期化完了チャネルが存在します");
    let _ = tx.send(());
    self.drain_runtime();

    let op_phase = self.shared.lock().expect("共有状態のロックが壊れています").op_phase;
    if op_phase == OpPhase::Calling {
      self.op_event_at = now + call_d;
    }
  }

  fn call_done(&mut self, call_d: i64) {
    let now = self.now_secs();
    let tx = self
      .shared
      .lock()
      .expect("共有状態のロックが壊れています")
      .call_tx
      .take()
      .expect("呼び出し完了チャネルが存在します");
    let _ = tx.send(());
    self.drain_runtime();

    let (op_phase, op_calls_left) = {
      let state = self.shared.lock().expect("共有状態のロックが壊れています");
      (state.op_phase, state.op_calls_left)
    };
    if op_phase == OpPhase::Calling {
      self.op_event_at = now + call_d;
      return;
    }
    if op_calls_left == 0 && self.active_req.is_some() && !self.req_queued {
      self.finish_active_request(false);
    }
  }

  fn budget_expires(&mut self) {
    let during_init =
      !self.req_queued && self.shared.lock().expect("共有状態のロックが壊れています").op_phase == OpPhase::Init;
    self.finish_active_request(during_init);
  }

  fn finish_active_request(&mut self, during_init: bool) {
    let now = self.now_secs();
    let mut active = self.active_req.take().expect("終了対象の進行中要求が存在します");
    let poll = self.runtime.block_on(poll_once(&mut active.fut));
    let result = match poll {
      | Poll::Ready(Ok(Ok(()))) => "Ok",
      | Poll::Ready(Ok(Err(status))) if status.code() == Code::DeadlineExceeded => "BackendDeadline",
      | Poll::Ready(Ok(Err(status))) => panic!("想定外の gRPC ステータスが返りました: {status}"),
      | Poll::Ready(Err(_elapsed)) => "WebDeadline",
      | Poll::Pending => panic!("期限または完了時点で要求 future が Pending のままです（now={now}）"),
    };
    active.alive.store(false, Ordering::SeqCst);
    drop(active);
    self.drain_runtime();

    self.req_queued = false;
    self.outcomes.push(OutcomeState {
      id: self.req_count - 1,
      result: result.to_owned(),
      elapsed: now - self.req_started_at,
      found_ready: self.req_found_ready,
      during_init,
    });
  }

  fn advance(&mut self, gap: i64) {
    let now = self.now_secs();
    let op_active = self.shared.lock().expect("共有状態のロックが壊れています").op_phase != OpPhase::None;
    let op_next = if op_active { self.op_event_at } else { now + FAR_FUTURE_DELTA };
    let budget_secs = RUN_DETAIL_BUDGET.as_secs() as i64;
    let web_secs = self.web_deadline.as_secs() as i64;
    let req_next = if self.active_req.is_some() {
      (self.req_started_at + web_secs).min(self.req_started_at + budget_secs)
    } else {
      now + gap
    };
    let next_at = op_next.min(req_next);
    let delta = next_at - now;
    assert!(delta > 0, "advance の進行時間は正である必要があります（now={now}, next_at={next_at}）");
    self.runtime.block_on(tokio::time::advance(Duration::from_secs(delta as u64)));
  }

  fn stutter(&self) {
    let state = self.shared.lock().expect("共有状態のロックが壊れています");
    assert!(self.active_req.is_none());
    assert_eq!(state.op_phase, OpPhase::None);
  }
}

#[quint_run(
  spec = "../specs/quint/run-detail-deadline/runDetailDeadline.qnt",
  main = "fixed",
  max_samples = 100,
  max_steps = 60,
  seed = "0x59"
)]
fn mbt_detached_read_and_within_budget_match_run_detail_deadline_spec() -> impl Driver {
  RunDetailDeadlineDriver::default()
}

/// 補完テスト（設計書 §4.3・変異 V7）：`fixed`（`BUDGET = 45s`）では数理的に到達しない
/// 「鍵待ち中の期限切れ」を短い予算（`10s` < 先行保持 `20s`）で駆動し、
/// `detached_read.rs` の `sender.closed()` ガードが鍵待ちタスクを即座に離脱させ、
/// 鍵解放後も `abandoned_ops == 0` を保つことを検証する。
#[test]
fn mbt_detached_read_cancels_queued_waiter_before_lock_acquisition() {
  let (runtime, _origin) = build_paused_runtime();
  runtime.block_on(async {
    let shared = Arc::new(Mutex::new(SharedState::default()));
    let handle = Arc::new(AsyncMutex::new(FakeToolCaller::new(shared.clone())));
    let holder = handle.clone().lock_owned().await;
    let slug = test_run_slug();

    let started = Instant::now();
    let req_alive = Arc::new(AtomicBool::new(true));
    let req_alive_in_read = req_alive.clone();
    let shared_in_read = shared.clone();
    let handle_in_req = handle.clone();

    let mut fut = Box::pin(within_budget(started + Duration::from_secs(10), &slug, async move {
      detached(handle_in_req, move |_client| async move {
        if !req_alive_in_read.load(Ordering::SeqCst) {
          shared_in_read.lock().expect("共有状態のロックが壊れています").abandoned_ops += 1;
        }
        Ok(())
      })
      .await
      .map_err(|error| Status::unavailable(error.to_string()))
    }));

    assert!(poll_once(&mut fut).await.is_pending());
    for _ in 0..16 {
      tokio::task::yield_now().await;
    }
    // driver(1) + holder(1) + queued detached task(1) = 3
    assert_eq!(Arc::strong_count(&handle), 3, "期限前は鍵待ちタスクが 1 件存在する");

    tokio::time::advance(Duration::from_secs(10)).await;
    let outcome = poll_once(&mut fut).await;
    match outcome {
      | Poll::Ready(Err(status)) => assert_eq!(status.code(), Code::DeadlineExceeded),
      | other => panic!("10 秒予算で DEADLINE_EXCEEDED が返るはずです: {other:?}"),
    }
    req_alive.store(false, Ordering::SeqCst);
    drop(fut);
    for _ in 0..16 {
      tokio::task::yield_now().await;
    }
    assert_eq!(
      Arc::strong_count(&handle),
      2,
      "期限切れ後は sender.closed() により鍵待ちタスクが離脱し driver + holder の 2 件になる"
    );

    tokio::time::advance(Duration::from_secs(10)).await;
    drop(holder);
    for _ in 0..16 {
      tokio::task::yield_now().await;
    }
    assert_eq!(Arc::strong_count(&handle), 1, "鍵解放後は driver の 1 件だけが残る");
    assert_eq!(
      shared.lock().expect("共有状態のロックが壊れています").abandoned_ops,
      0,
      "諦められたタスクが鍵解放後に読み取りを始めてはいけない"
    );
  });
}
