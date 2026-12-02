//! `specs/quint/decision-pending-check/pendingCheck.qnt`（`fixed`）の `--mbt` トレースを
//! 実コードの [`TaktDashServiceImpl`]・[`StateStore`]・書き込み照合（`writes.rs`）へリプレイする
//! Quint MBT テスト。

use std::{
  collections::{BTreeMap, BTreeSet},
  net::Ipv4Addr,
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
  sync::{broadcast, watch},
  task::JoinHandle,
};
use tonic::{Code, Request};

use crate::{
  activity::ActivityStore,
  config::{load_config, Project, ServerMeta, Thresholds},
  conversation::{ConversationPaths, ConversationReader},
  domain::{
    ConversationId, GoalId, InquiryId, ProjectName, RegistrationRevision, ServerHost, ServerId, SilentMinutes,
    StaleMinutes,
  },
  grpc::{ServiceDeps, TaktDashServiceImpl},
  mcp::{connection_key, McpClientRegistry},
  model::{
    InquiryEntry, InquiryKind, InquiryRecipient, PendingDecisionFilter, ProjectSnapshot, ProposalSource,
    RegistrationProposalEntry,
  },
  refresh::RefreshDemand,
  store::StateStore,
  takt_dash::v1::{
    takt_dash_service_server::TaktDashService, AnswerInquiryRequest, ApproveGoalRegistrationRequest,
    ListGoalRegistrationProposalsRequest, RejectGoalRegistrationRequest,
  },
};

const SERVER_ID: &str = "mac-mini";
const PROJECT: &str = "takt-dash";
const OWNER_GOAL: &str = "g1";
const OTHER_GOAL: &str = "g2";
const OWNER_GOAL_UUID: &str = "11111111-1111-4111-8111-111111111111";
const OTHER_GOAL_UUID: &str = "22222222-2222-4222-8222-222222222222";
const INQUIRY_ID: &str = "8f14e45f-ceea-4f6a-9a3c-0f1a2b3c4d5e";
const CONVERSATION_ID: &str = "conv-mbt-pending-check";
const HTTP_SESSION_ID: &str = "mbt-pending-check-session";
const MCP_PROTOCOL_VERSION: &str = "2025-06-18";

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Deserialize)]
struct SentRevision {
  revision: i64,
  listed:   i64,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Deserialize)]
struct AppliedRevision {
  revision: i64,
  current:  i64,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Deserialize)]
struct SentAnswer {
  goal:   String,
  listed: String,
}

#[derive(Debug, Eq, PartialEq, Deserialize)]
struct PendingCheckState {
  #[serde(rename = "fixed::pendingCheck::taktRevision")]
  takt_revision:       i64,
  #[serde(rename = "fixed::pendingCheck::taktPending")]
  takt_pending:        bool,
  #[serde(rename = "fixed::pendingCheck::storeRevision")]
  store_revision:      i64,
  #[serde(rename = "fixed::pendingCheck::screenRevision")]
  screen_revision:     i64,
  #[serde(rename = "fixed::pendingCheck::sentRevisions")]
  sent_revisions:      BTreeSet<SentRevision>,
  #[serde(rename = "fixed::pendingCheck::appliedRevisions")]
  applied_revisions:   BTreeSet<AppliedRevision>,
  #[serde(rename = "fixed::pendingCheck::questionListed")]
  question_listed:     bool,
  #[serde(rename = "fixed::pendingCheck::sentAnswers")]
  sent_answers:        BTreeSet<SentAnswer>,
  #[serde(rename = "fixed::pendingCheck::rejectedByBackend")]
  rejected_by_backend: usize,
}

struct FakeTaktState {
  takt_revision:      i64,
  takt_pending:       bool,
  sent_revisions:     BTreeSet<SentRevision>,
  applied_revisions:  BTreeSet<AppliedRevision>,
  sent_answers:       BTreeSet<SentAnswer>,
  registration_calls: usize,
  answer_calls:       usize,
}

impl FakeTaktState {
  fn reset(&mut self) {
    self.takt_revision = 0;
    self.takt_pending = false;
    self.sent_revisions.clear();
    self.applied_revisions.clear();
    self.sent_answers.clear();
    self.registration_calls = 0;
    self.answer_calls = 0;
  }
}

struct PendingCheckDriver {
  runtime:             Runtime,
  _temp_dir:           tempfile::TempDir,
  service:             TaktDashServiceImpl,
  store:               Arc<StateStore>,
  fake_takt:           Arc<Mutex<FakeTaktState>>,
  proposal_source:     ProposalSource,
  server_id:           ServerId,
  project:             ProjectName,
  fixed_now:           DateTime<Utc>,
  screen_revision:     i64,
  rejected_by_backend: usize,
  question_answered:   bool,
  decide_calls:        usize,
  _shutdown_tx:        watch::Sender<bool>,
  server_task:         JoinHandle<()>,
}

impl Drop for PendingCheckDriver {
  fn drop(&mut self) {
    self.server_task.abort();
  }
}

impl Default for PendingCheckDriver {
  fn default() -> Self {
    let runtime = tokio::runtime::Builder::new_current_thread()
      .enable_all()
      .build()
      .expect("単一スレッド Tokio ランタイムを作成できます");

    let temp_dir = tempfile::tempdir().expect("一時ディレクトリを作成できます");
    let project_cwd = temp_dir.path().join("project");
    std::fs::create_dir_all(&project_cwd).expect("プロジェクト cwd を作成できます");
    let project_cwd = std::fs::canonicalize(&project_cwd).expect("プロジェクト cwd を解決できます");

    let server_id = ServerId::try_from(SERVER_ID).expect("テストの server_id は有効です");
    let project_name = ProjectName::try_from(PROJECT).expect("テストの project は有効です");
    let fixed_now =
      DateTime::parse_from_rfc3339("2026-12-01T12:00:00Z").expect("固定時刻は有効です").with_timezone(&Utc);

    let mut servers = BTreeMap::new();
    servers.insert(SERVER_ID.to_owned(), ServerMeta { name: "Mac Mini".to_owned(), kind: "local".to_owned() });
    let projects = vec![Project {
      name:         PROJECT.to_owned(),
      server:       SERVER_ID.to_owned(),
      write_server: SERVER_ID.to_owned(),
      about:        "MBT test project".to_owned(),
      cwd:          project_cwd.clone(),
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
    let fake_takt = Arc::new(Mutex::new(FakeTaktState {
      takt_revision:      0,
      takt_pending:       false,
      sent_revisions:     BTreeSet::new(),
      applied_revisions:  BTreeSet::new(),
      sent_answers:       BTreeSet::new(),
      registration_calls: 0,
      answer_calls:       0,
    }));

    let (port, server_task) =
      start_fake_takt_http_server(&runtime, fake_takt.clone(), store.clone(), server_id.clone(), project_name.clone());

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

    let loaded = load_config(&config_path).expect("設定を読み込めます");
    let connection = loaded.servers.get(SERVER_ID).expect("テストサーバー設定が存在します").connection();
    let proposal_source = ProposalSource { connection: connection_key(&connection), cwd: project_cwd };

    let activity = Arc::new(ActivityStore::open_in_memory().expect("in-memory ActivityStore を開けます"));
    let conversation = Arc::new(ConversationReader::new(ConversationPaths::new(
      temp_dir.path().join("conversations"),
      temp_dir.path().join("conversations.db"),
    )));
    let (changes, _) = broadcast::channel(16);
    let (shutdown_tx, shutdown) = watch::channel(false);
    let service = TaktDashServiceImpl::with_clock(
      ServiceDeps {
        store: store.clone(),
        activity,
        config_path,
        conversation,
        changes,
        shutdown,
        registry: McpClientRegistry::new(),
        refresh_demand: RefreshDemand::new(),
      },
      Arc::new(move || fixed_now),
    );

    let mut driver = Self {
      runtime,
      _temp_dir: temp_dir,
      service,
      store,
      fake_takt,
      proposal_source,
      server_id,
      project: project_name,
      fixed_now,
      screen_revision: 0,
      rejected_by_backend: 0,
      question_answered: false,
      decide_calls: 0,
      _shutdown_tx: shutdown_tx,
      server_task,
    };
    driver.reset();
    driver
  }
}

impl State<PendingCheckDriver> for PendingCheckState {
  fn from_driver(driver: &PendingCheckDriver) -> Result<Self> {
    let store_revision = read_store_revision(&driver.store, &driver.server_id, &driver.project);
    let question_listed = driver
      .store
      .pending_decisions(driver.fixed_now, PendingDecisionFilter::Inquiry)
      .iter()
      .any(|decision| decision.inquiry_id.as_ref().map(InquiryId::as_str) == Some(INQUIRY_ID));

    let fake = driver.fake_takt.lock().expect("fake takt のロックが壊れています");
    let state = Self {
      takt_revision: fake.takt_revision,
      takt_pending: fake.takt_pending,
      store_revision,
      screen_revision: driver.screen_revision,
      sent_revisions: fake.sent_revisions.clone(),
      applied_revisions: fake.applied_revisions.clone(),
      question_listed,
      sent_answers: fake.sent_answers.clone(),
      rejected_by_backend: driver.rejected_by_backend,
    };

    // 仕様の安全不変条件を実装の観測状態でも直接確認する。
    assert!(
      state.sent_revisions.iter().all(|entry| entry.revision == entry.listed),
      "sentRevisionIsListed 違反: {:?}",
      state.sent_revisions
    );
    assert!(
      state.sent_answers.iter().all(|entry| entry.goal == entry.listed),
      "sentAnswerGoesToListedGoal 違反: {:?}",
      state.sent_answers
    );
    assert!(
      state.applied_revisions.iter().all(|entry| entry.revision == entry.current),
      "appliedRevisionIsCurrent 違反: {:?}",
      state.applied_revisions
    );

    Ok(state)
  }
}

impl Driver for PendingCheckDriver {
  type State = PendingCheckState;

  fn step(&mut self, step: &Step) -> Result {
    switch!(step {
      init => self.reset(),
      // Quint 0.32.0 Rust evaluator がトレース先頭に "step" を残す場合に備えて初期化と同等に扱う。
      step => self.reset(),
      taktRevise => self.takt_revise(),
      poll => self.poll(),
      render => self.render(),
      decideRegistration => self.decide_registration(),
      answer(requested) => self.answer(requested),
    })
  }
}

impl PendingCheckDriver {
  fn reset(&mut self) {
    self.fake_takt.lock().expect("fake takt のロックが壊れています").reset();
    self.screen_revision = 0;
    self.rejected_by_backend = 0;
    self.question_answered = false;
    self.decide_calls = 0;
    self.write_store_snapshot(None, false);
    let _ = self.store.take_invalidated_goal_questions(PROJECT);
  }

  fn takt_revise(&mut self) {
    let mut fake = self.fake_takt.lock().expect("fake takt のロックが壊れています");
    fake.takt_revision += 1;
    fake.takt_pending = true;
  }

  fn poll(&mut self) {
    let (pending, revision) = {
      let fake = self.fake_takt.lock().expect("fake takt のロックが壊れています");
      (fake.takt_pending, fake.takt_revision)
    };
    let listed_revision = pending.then_some(revision);
    self.write_store_snapshot(listed_revision, self.question_answered);
  }

  fn render(&mut self) {
    let response = self
      .runtime
      .block_on(self.service.list_goal_registration_proposals(Request::new(ListGoalRegistrationProposalsRequest {
        server_id: SERVER_ID.to_owned(),
        project:   PROJECT.to_owned(),
      })))
      .expect("登録案一覧の取得は成功します")
      .into_inner();
    self.screen_revision = response.proposals.first().map_or(0, |proposal| i64::from(proposal.revision));
  }

  fn decide_registration(&mut self) {
    assert!(self.screen_revision > 0, "decideRegistration は screenRevision > 0 で呼ばれます");
    let revision = i32::try_from(self.screen_revision).expect("revision は i32 に収まります");
    let (calls_before, applied_before) = {
      let fake = self.fake_takt.lock().expect("fake takt のロックが壊れています");
      (fake.registration_calls, fake.applied_revisions.len())
    };

    // 承認と却下は同じ登録案照合（RegistrationTarget::check_pending）とエラー写像を通るため、
    // 交互に呼び出して両経路を検証する。
    let use_reject = self.decide_calls % 2 == 1;
    self.decide_calls += 1;
    let outcome = if use_reject {
      self
        .runtime
        .block_on(self.service.reject_goal_registration(Request::new(RejectGoalRegistrationRequest {
          idempotency_key: None,
          server_id: SERVER_ID.to_owned(),
          project: PROJECT.to_owned(),
          revision,
        })))
        .map(|response| response.into_inner().revision)
    } else {
      self
        .runtime
        .block_on(self.service.approve_goal_registration(Request::new(ApproveGoalRegistrationRequest {
          idempotency_key: None,
          server_id: SERVER_ID.to_owned(),
          project: PROJECT.to_owned(),
          revision,
        })))
        .map(|response| response.into_inner().revision)
    };

    let (calls_after, applied_after) = {
      let fake = self.fake_takt.lock().expect("fake takt のロックが壊れています");
      (fake.registration_calls, fake.applied_revisions.len())
    };

    if calls_after == calls_before {
      let status = outcome.expect_err("backend が拒否した書き込みはエラーを返します");
      assert_eq!(status.code(), Code::FailedPrecondition, "一覧との食い違いは FAILED_PRECONDITION です");
      self.rejected_by_backend += 1;
    } else {
      assert_eq!(calls_after, calls_before + 1, "takt への送信は 1 回だけです");
      if applied_after > applied_before {
        let returned = outcome.expect("takt が適用した書き込みは成功を返します");
        assert_eq!(returned, revision, "応答の revision が要求と一致します");
      } else {
        let status = outcome.expect_err("takt が stale_summary で断った書き込みはエラーを返します");
        assert_eq!(
          status.code(),
          Code::FailedPrecondition,
          "takt の stale_summary 拒否は FAILED_PRECONDITION に写像されます"
        );
      }
    }
  }

  fn answer(&mut self, requested: String) {
    let requested_goal_id = match requested.as_str() {
      | "" => None,
      | OWNER_GOAL => Some(OWNER_GOAL_UUID.to_owned()),
      | OTHER_GOAL => Some(OTHER_GOAL_UUID.to_owned()),
      | other => panic!("想定外のゴール識別子です: {other}"),
    };
    let calls_before = self.fake_takt.lock().expect("fake takt のロックが壊れています").answer_calls;

    let outcome = self.runtime.block_on(self.service.answer_inquiry(Request::new(AnswerInquiryRequest {
      idempotency_key: None,
      server_id:       SERVER_ID.to_owned(),
      project:         PROJECT.to_owned(),
      goal_id:         requested_goal_id,
      inquiry_id:      INQUIRY_ID.to_owned(),
      text:            Some("はい".to_owned()),
      report:          None,
    })));

    let calls_after = self.fake_takt.lock().expect("fake takt のロックが壊れています").answer_calls;
    if calls_after == calls_before {
      let status = outcome.expect_err("backend が拒否した回答はエラーを返します");
      assert!(
        matches!(status.code(), Code::NotFound | Code::FailedPrecondition),
        "backend による回答拒否は NOT_FOUND または FAILED_PRECONDITION です: {:?}",
        status.code()
      );
      self.rejected_by_backend += 1;
    } else {
      assert_eq!(calls_after, calls_before + 1, "takt への回答送信は 1 回だけです");
      let response = outcome.expect("takt へ届いた回答は成功を返します").into_inner();
      assert_eq!(response.inquiry_id, INQUIRY_ID);
      let invalidated = self.store.take_invalidated_goal_questions(PROJECT);
      let owner_goal = GoalId::try_from(OWNER_GOAL_UUID).expect("OWNER_GOAL_UUID は有効です");
      assert!(invalidated.contains(&owner_goal), "回答後に質問再読込対象へ登録されます");

      self.question_answered = true;
      let current_store_rev = read_store_revision(&self.store, &self.server_id, &self.project);
      let listed_revision = (current_store_rev > 0).then_some(current_store_rev);
      self.write_store_snapshot(listed_revision, true);
    }
  }

  fn write_store_snapshot(&self, listed_revision: Option<i64>, inquiry_answered: bool) {
    let proposals = listed_revision
      .map(|revision| {
        let rev = i32::try_from(revision).expect("revision は i32 に収まります");
        RegistrationProposalEntry {
          revision:             RegistrationRevision::try_from(rev).expect("正の revision です"),
          source:               self.proposal_source.clone(),
          conversation_id:      ConversationId::try_from(CONVERSATION_ID).expect("conversation_id は有効です"),
          repository_directory: self.proposal_source.cwd.display().to_string(),
          summary:              format!("proposal rev {rev}"),
        }
      })
      .into_iter()
      .collect();

    let inquiries = vec![InquiryEntry {
      inquiry_id: InquiryId::try_from(INQUIRY_ID).expect("inquiry_id は有効です"),
      goal_id:    Some(GoalId::try_from(OWNER_GOAL_UUID).expect("goal_id は有効です")),
      kind:       InquiryKind::Question,
      recipient:  InquiryRecipient::Human,
      body:       "確認してください".to_owned().into(),
      options:    vec!["はい".to_owned()],
      answered:   inquiry_answered,
      created_at: self.fixed_now,
    }];

    self.store.record_success(
      PROJECT,
      ProjectSnapshot { proposals, inquiries, ..ProjectSnapshot::empty() },
      self.fixed_now,
    );
  }
}

fn read_store_revision(store: &StateStore, server_id: &ServerId, project: &ProjectName) -> i64 {
  store.registration_proposals(server_id, project).first().map_or(0, |proposal| i64::from(proposal.revision.get()))
}

fn start_fake_takt_http_server(
  runtime: &Runtime,
  fake_takt: Arc<Mutex<FakeTaktState>>,
  store: Arc<StateStore>,
  server_id: ServerId,
  project: ProjectName,
) -> (u16, JoinHandle<()>) {
  let listener =
    runtime.block_on(TcpListener::bind((Ipv4Addr::LOCALHOST, 0))).expect("fake takt HTTP サーバーを bind できます");
  let port = listener.local_addr().expect("local_addr を取得できます").port();
  let task = runtime.spawn(async move {
    while let Ok((stream, _)) = listener.accept().await {
      let fake_takt = fake_takt.clone();
      let store = store.clone();
      let server_id = server_id.clone();
      let project = project.clone();
      tokio::spawn(async move {
        let _ = handle_http_connection(stream, fake_takt, store, server_id, project).await;
      });
    }
  });
  (port, task)
}

async fn handle_http_connection(
  stream: TcpStream,
  fake_takt: Arc<Mutex<FakeTaktState>>,
  store: Arc<StateStore>,
  server_id: ServerId,
  project: ProjectName,
) -> std::io::Result<()> {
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
      let arguments = params.get("arguments").expect("arguments があります");
      let result = handle_tool_call(tool_name, arguments, &fake_takt, &store, &server_id, &project);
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

fn handle_tool_call(
  tool_name: &str,
  arguments: &Value,
  fake_takt: &Arc<Mutex<FakeTaktState>>,
  store: &StateStore,
  server_id: &ServerId,
  project: &ProjectName,
) -> Value {
  match tool_name {
    | "takt_approve_goal_registration" | "takt_reject_goal_registration" => {
      let revision = arguments.get("revision").and_then(Value::as_i64).expect("revision 引数があります");
      let listed = read_store_revision(store, server_id, project);
      let mut state = fake_takt.lock().expect("fake takt のロックが壊れています");
      state.registration_calls += 1;
      state.sent_revisions.insert(SentRevision { revision, listed });

      // TAKT_GUARD = true（実物 takt-mcp の照合）を再現する。
      if state.takt_pending && revision == state.takt_revision {
        let current = state.takt_revision;
        state.applied_revisions.insert(AppliedRevision { revision, current });
        state.takt_pending = false;
        let text = if tool_name == "takt_approve_goal_registration" {
          json!({ "revision": revision, "goal": { "id": OWNER_GOAL_UUID } }).to_string()
        } else {
          json!({ "revision": revision }).to_string()
        };
        json!({ "content": [{ "type": "text", "text": text }] })
      } else {
        json!({
          "isError": true,
          "content": [{ "type": "text", "text": "stale_summary: pending registration revision changed" }]
        })
      }
    },
    | "takt_answer_goal_question" => {
      let goal_uuid = arguments.get("goalId").and_then(Value::as_str).expect("goalId 引数があります");
      let goal = match goal_uuid {
        | OWNER_GOAL_UUID => OWNER_GOAL.to_owned(),
        | OTHER_GOAL_UUID => OTHER_GOAL.to_owned(),
        | other => panic!("想定外の goalId です: {other}"),
      };
      let mut state = fake_takt.lock().expect("fake takt のロックが壊れています");
      state.answer_calls += 1;
      state.sent_answers.insert(SentAnswer { goal, listed: OWNER_GOAL.to_owned() });
      let text = json!({ "questionId": INQUIRY_ID }).to_string();
      json!({ "content": [{ "type": "text", "text": text }] })
    },
    | other => panic!("想定外の道具呼び出しです: {other}"),
  }
}

#[quint_run(
  spec = "../specs/quint/decision-pending-check/pendingCheck.qnt",
  main = "fixed",
  max_samples = 100,
  max_steps = 20,
  seed = "0x319"
)]
fn mbt_writes_match_decision_pending_check_spec() -> impl Driver {
  PendingCheckDriver::default()
}
