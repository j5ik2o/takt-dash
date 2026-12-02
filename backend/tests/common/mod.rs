//! テストで共有する mock MCP サーバの起動と、model 型のフィクスチャ生成。

#![allow(dead_code)]

use std::{
  cell::RefCell,
  io::Write,
  path::{Path, PathBuf},
  process::{Child, Command, Stdio},
  sync::{Arc, Mutex, Once},
  time::{Duration, Instant},
};

use chrono::{DateTime, Utc};
use takt_dash_backend::{
  config::{HttpMcpServer, HttpServerEndpoint, McpConnection, Project, ServerMeta, StdioMcpServer, Thresholds},
  domain::{GoalId, InquiryId, PullRequestNumber, SilentMinutes, StaleMinutes, TaskName},
  mcp::{McpClient, McpClientConfig, ReadToolSet, WriteToolSet},
  model::{
    ExecutionStatus, GoalEntry, GoalStatus, InquiryEntry, InquiryKind, InquiryRecipient, NotificationEntry,
    ProjectSnapshot, RunEntry, TaskEntry, TaskStatus,
  },
};

/// 指定した pid のプロセスが存在するか。停止後の子プロセスの後始末を観測するために使う。
pub fn process_exists(pid: u32) -> bool {
  std::process::Command::new("ps")
    .arg("-p")
    .arg(pid.to_string())
    .output()
    .map(|output| output.status.success())
    .unwrap_or(false)
}

/// mock MCP サーバのスクリプトへの絶対パス。
pub fn mock_script() -> PathBuf {
  Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("mock_mcp_server.mjs")
}

/// mock サーバの起動設定を作る。`--state` と `--behavior` を渡します。
pub fn mock_config(cwd: &Path, state: &Path, behavior: Option<&str>) -> McpClientConfig {
  mock_config_with_timeout(cwd, state, behavior, 5)
}

/// タイムアウトを明示して mock サーバの起動設定を作る。
pub fn mock_config_with_timeout(
  cwd: &Path,
  state: &Path,
  behavior: Option<&str>,
  timeout_secs: u64,
) -> McpClientConfig {
  let script = mock_script();
  let mut args = vec![script.display().to_string(), "--state".to_owned(), state.display().to_string()];
  if let Some(behavior) = behavior {
    args.push("--behavior".to_owned());
    args.push(behavior.to_owned());
  }
  McpClientConfig {
    command: "node".to_owned(),
    args,
    env: Default::default(),
    cwd: cwd.to_path_buf(),
    request_timeout: std::time::Duration::from_secs(timeout_secs),
    tool_timeouts: Default::default(),
  }
}

/// 道具呼び出しの記録先を指定して mock サーバの起動設定を作る。
pub fn mock_config_with_call_log(cwd: &Path, state: &Path, call_log: &Path) -> McpClientConfig {
  let mut config = mock_config(cwd, state, None);
  config.args.push("--call-log".to_owned());
  config.args.push(call_log.display().to_string());
  config
}

/// mock サーバへ接続するクライアントを作る。
pub fn mock_client(config: McpClientConfig) -> McpClient {
  McpClient::new(config)
}

/// mock サーバが記録した道具名の一覧を読む。
pub fn recorded_calls(path: &Path) -> Vec<String> {
  match std::fs::read_to_string(path) {
    | Ok(text) => text.lines().filter(|line| !line.is_empty()).map(str::to_owned).collect(),
    | Err(_) => Vec::new(),
  }
}

/// 道具呼び出しの記録を空にする。
pub fn clear_recorded_calls(path: &Path) {
  std::fs::write(path, "").expect("道具呼び出しの記録を空にできます");
}

/// 受け取った道具呼び出しを JSONL で記録する mock サーバの起動設定を作る。
pub fn mock_config_with_calls(cwd: &Path, state: &Path, calls: &Path) -> McpClientConfig {
  let mut config = mock_config(cwd, state, None);
  config.args.push("--calls".to_owned());
  config.args.push(calls.display().to_string());
  config
}
/// プロジェクトの cwd を持つ読み取り専用の道具のまとまりを作る。mock は実契約と同じく cwd
/// 必須なので、テストはプロジェクトの cwd（通常は mock を起動したディレクトリ）を渡します。
pub fn tool_set<'a>(client: &'a mut McpClient, cwd: &Path) -> ReadToolSet<'a> {
  ReadToolSet::new(client, cwd.to_path_buf())
}

/// mock の takt-mcp が、conversationId を持たない登録案に付ける既定の持ち主。
pub const DEFAULT_CONVERSATION: &str = "manager-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

/// mock の takt-mcp の既定の持ち主を、登録案の持ち主の型で返す。
pub fn default_conversation_id() -> takt_dash_backend::domain::ConversationId {
  takt_dash_backend::domain::ConversationId::try_from(DEFAULT_CONVERSATION).expect("既定の持ち主は有効です")
}

/// 書き込み専用の道具のまとまりを作る。書き込みレーンのテストが使う。
pub fn write_tool_set<'a>(client: &'a mut McpClient, cwd: &Path) -> WriteToolSet<'a> {
  WriteToolSet::new(client, cwd.to_path_buf())
}

/// プロジェクトの cwd の run
/// の集計を作る。読み取り1回ごとに作ると、本体ログは毎回先頭から読みます。
pub fn run_logs(cwd: &Path) -> takt_dash_backend::run_progress::RunLogHandle {
  takt_dash_backend::run_progress::run_log_handle(cwd.to_path_buf())
}

/// takt-mcp の道具呼び出し引数へ cwd を加える。
pub fn with_cwd(cwd: &Path, extra: serde_json::Value) -> serde_json::Value {
  let mut object = serde_json::Map::new();
  object.insert("cwd".to_owned(), serde_json::Value::String(cwd.display().to_string()));
  if let serde_json::Value::Object(extra) = extra {
    object.extend(extra);
  }
  serde_json::Value::Object(object)
}

pub fn time(text: &str) -> DateTime<Utc> {
  DateTime::parse_from_rfc3339(text).expect("テストの時刻が RFC3339 ではありません").with_timezone(&Utc)
}

pub fn goal(id: &str, status: GoalStatus, execution: ExecutionStatus) -> GoalEntry {
  GoalEntry {
    goal_id: GoalId::try_from(id).expect("テストのゴール ID は有効です"),
    status,
    execution_status: execution,
    objective: format!("ゴール {id}").into(),
    integration_branch: format!("takt/{id}"),
    pull_request_number: None,
    pull_request_url: None,
    pull_request_state: None,
    awaiting_merge_at: None,
    paused_reason: None,
  }
}

pub fn merge_goal(id: &str, pull_request: i64) -> GoalEntry {
  GoalEntry {
    pull_request_number: Some(PullRequestNumber::try_from(pull_request).expect("テストの PR 番号は正です")),
    pull_request_url: Some(format!("https://example.test/pr/{pull_request}")),
    ..goal(id, GoalStatus::AwaitingMerge, ExecutionStatus::Active)
  }
}

pub fn task(name: &str, status: TaskStatus) -> TaskEntry {
  TaskEntry {
    name: TaskName::try_from(name).expect("テストのタスク名は有効です"),
    goal_id: None,
    status,
    started_at: None,
    completed_at: None,
    run_slug: None,
    source_run_slug: None,
    current_step: None,
    merge_task: false,
  }
}

pub fn task_for_goal(name: &str, goal_id: &str, status: TaskStatus, merge_task: bool) -> TaskEntry {
  TaskEntry {
    goal_id: Some(GoalId::try_from(goal_id).expect("テストのゴール ID は有効です")),
    merge_task,
    ..task(name, status)
  }
}

pub fn inquiry(id: &str, answered: bool, created_at: DateTime<Utc>) -> InquiryEntry {
  InquiryEntry {
    inquiry_id: InquiryId::try_from(id).expect("テストの inquiry ID は有効です"),
    goal_id: None,
    kind: InquiryKind::Question,
    recipient: InquiryRecipient::Human,
    body: format!("問い合わせ {id}").into(),
    options: vec!["はい".to_owned(), "いいえ".to_owned()],
    answered,
    created_at,
  }
}

pub fn notification(id: &str, kind: &str, recorded_at: DateTime<Utc>) -> NotificationEntry {
  NotificationEntry {
    notification_id: id.to_owned(),
    goal_id: GoalId::try_from("g1").expect("テストのゴール ID は有効です"),
    kind: kind.to_owned(),
    body: format!("通知 {id}"),
    recorded_at,
  }
}

pub fn run(run_slug: &str, task_name: &str, last_log_at: DateTime<Utc>) -> RunEntry {
  RunEntry {
    run_slug:                run_slug.to_owned(),
    session_id:              String::new(),
    task_name:               TaskName::try_from(task_name).expect("テストのタスク名は有効です"),
    goal_id:                 None,
    summary:                 String::new(),
    status:                  takt_dash_backend::model::RunStatus::Running,
    current_step:            Some("implement".to_owned()),
    current_iteration:       None,
    current_step_number:     None,
    total_steps:             None,
    started_at:              Some(last_log_at),
    current_step_started_at: None,
    last_log_at:             Some(last_log_at),
    steps:                   vec![takt_dash_backend::model::RunStepEntry {
      step_name:  "implement".to_owned(),
      model:      String::new(),
      started_at: last_log_at,
      ended_at:   None,
    }],
    reports:                 Vec::new(),
  }
}

pub fn snapshot(
  goals: Vec<GoalEntry>,
  tasks: Vec<TaskEntry>,
  inquiries: Vec<InquiryEntry>,
  runs: Vec<RunEntry>,
  notifications: Vec<NotificationEntry>,
) -> ProjectSnapshot {
  ProjectSnapshot { goals, tasks, inquiries, runs, notifications, ..ProjectSnapshot::empty() }
}

pub fn server_meta() -> ServerMeta {
  ServerMeta { name: "j5ik2o-mac-mini".to_owned(), kind: "Mac mini".to_owned() }
}

pub fn project(name: &str, cwd: &Path) -> Project {
  Project {
    name:         name.to_owned(),
    server:       "mac-mini".to_owned(),
    write_server: "mac-mini".to_owned(),
    about:        format!("{name} の説明"),
    cwd:          cwd.to_path_buf(),
    concurrency:  1,
    host:         takt_dash_backend::domain::ServerHost::Local,
  }
}

/// mock HTTP MCP サーバのスクリプトへの絶対パス。
pub fn mcp_server() -> StdioMcpServer {
  StdioMcpServer {
    command: "node".to_owned(),
    args:    vec!["server.mjs".to_owned()],
    env:     Default::default(),
    manager: false,
  }
}

pub fn mock_http_script() -> PathBuf {
  Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("mock_mcp_http_server.mjs")
}

/// テスト用の接続先とトークンを持つ HTTP 接続設定。
pub fn http_connection(url: &str, token: &str) -> McpConnection {
  McpConnection::Http(HttpMcpServer {
    endpoint:      HttpServerEndpoint::try_from(url).expect("テストの HTTP 接続先は 127.0.0.1 の url です"),
    authorization: format!("Bearer {token}"),
  })
}

/// mock HTTP MCP サーバの起動に必要な入力。
pub struct HttpMockServer {
  child:      Child,
  url:        String,
  token:      String,
  calls:      PathBuf,
  sessions:   PathBuf,
  _directory: tempfile::TempDir,
}

impl HttpMockServer {
  /// mock HTTP MCP サーバを空きポートで起動し、待ち受ける URL を返す。
  ///
  /// `--state` で読み取り道具の応答になる状態ファイルを渡します。起動待ちは ready ファイルが
  /// 書かれるまで行い、固定の sleep では待ち合わせません。
  pub fn start(state: &Path, behavior: Option<&str>) -> Self {
    Self::start_with_token(state, behavior, "test-token")
  }

  /// 期待する Authorization のトークンを指定して mock HTTP MCP サーバを起動する。
  pub fn start_with_token(state: &Path, behavior: Option<&str>, token: &str) -> Self {
    Self::start_on_port_with_token(state, behavior, token, 0)
  }

  /// 指定したポートで mock HTTP MCP サーバを起動する。`port` が 0 なら空きポートを選びます。
  ///
  /// サーバー再起動を再現し、同じ接続先で新しいプロセスを立ち上げるために使います。
  pub fn start_on_port(state: &Path, behavior: Option<&str>, port: u16) -> Self {
    Self::start_on_port_with_token(state, behavior, "test-token", port)
  }

  fn start_on_port_with_token(state: &Path, behavior: Option<&str>, token: &str, port: u16) -> Self {
    let directory = tempfile::tempdir().expect("一時ディレクトリを作れます");
    let ready = directory.path().join("ready.json");
    let calls = directory.path().join("calls.jsonl");
    let sessions = directory.path().join("sessions.log");
    let script = mock_http_script();
    let mut command = Command::new("node");
    command
      .arg(&script)
      .arg("--state")
      .arg(state)
      .arg("--ready-file")
      .arg(&ready)
      .arg("--calls")
      .arg(&calls)
      .arg("--session-log")
      .arg(&sessions)
      .arg("--require-auth")
      .arg(format!("Bearer {token}"))
      .arg("--port")
      .arg(port.to_string())
      .stdout(Stdio::null())
      .stderr(Stdio::null());
    if let Some(behavior) = behavior {
      // `slow-initialize:<ミリ秒>` のように、挙動に遅延を添えられます。
      let (name, delay) = behavior.split_once(':').unwrap_or((behavior, ""));
      command.arg("--behavior").arg(name);
      if !delay.is_empty() {
        command.arg("--delay-ms").arg(delay);
      }
    }
    let mut child = command.spawn().expect("mock HTTP MCP サーバを起動できます");
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
      if ready.exists() {
        let text = std::fs::read_to_string(&ready).expect("ready ファイルを読めます");
        let value: serde_json::Value = serde_json::from_str(&text).expect("ready ファイルは JSON です");
        let url = value["url"].as_str().expect("ready ファイルに url があります").to_owned();
        return HttpMockServer { child, url, token: token.to_owned(), calls, sessions, _directory: directory };
      }
      std::thread::sleep(Duration::from_millis(25));
    }
    let _ = child.kill();
    let _ = child.wait();
    panic!("mock HTTP MCP サーバが 10 秒以内に起動しませんでした");
  }

  pub fn url(&self) -> &str {
    &self.url
  }

  pub fn token(&self) -> &str {
    &self.token
  }

  /// mock サーバに対する takt-mcp の HTTP 接続設定。
  pub fn connection(&self) -> McpConnection {
    http_connection(&self.url, &self.token)
  }

  /// 受け取った tools/call を JSONL から読む。記録が無ければ空です。
  pub fn recorded_calls(&self) -> Vec<serde_json::Value> {
    let Ok(text) = std::fs::read_to_string(&self.calls) else {
      return Vec::new();
    };
    text
      .lines()
      .filter(|line| !line.trim().is_empty())
      .map(|line| serde_json::from_str(line).expect("記録した道具呼び出しを解析できます"))
      .collect()
  }

  /// セッションの採番と再利用の記録（"new ..." / "reuse ..."）を読む。
  pub fn session_events(&self) -> Vec<String> {
    let Ok(text) = std::fs::read_to_string(&self.sessions) else {
      return Vec::new();
    };
    text.lines().filter(|line| !line.trim().is_empty()).map(str::to_owned).collect()
  }

  /// サーバーが作ったセッションの数（"new" の数）。
  pub fn created_session_count(&self) -> usize {
    self.session_events().iter().filter(|event| event.starts_with("new ")).count()
  }

  /// サーバーに生きているセッションの数（作った数から、DELETE で閉じた数を引いたもの）。
  pub fn live_session_count(&self) -> usize {
    let events = self.session_events();
    let closed = events.iter().filter(|event| event.starts_with("close ")).count();
    events.iter().filter(|event| event.starts_with("new ")).count() - closed
  }

  /// 生きているセッションの数が `expected` になるまで待つ。破棄の DELETE は背後で送るため、
  /// 固定の sleep ではなく、記録が現れるまで待ち合わせます。
  pub async fn wait_for_live_sessions(&self, expected: usize) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
      if self.live_session_count() == expected {
        return;
      }
      tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("生きているセッションが {expected} になりませんでした: {:?}", self.session_events());
  }

  /// 接続を確認できるまで待つために、テストから URL のポート番号を返す。
  pub fn port(&self) -> u16 {
    let without_scheme = self.url.trim_start_matches("http://");
    let authority = without_scheme.trim_end_matches('/');
    authority.rsplit(':').next().and_then(|port| port.parse().ok()).expect("url からポート番号を取れます")
  }
}

impl Drop for HttpMockServer {
  fn drop(&mut self) {
    let _ = self.child.kill();
    let _ = self.child.wait();
  }
}

/// 旧 BFF と gRPC の両方で受け取れる A1 の公開別名の形式。
pub fn is_reserved_report_alias(name: &str) -> bool {
  let hex32 = |part: &str| part.len() == 32 && part.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
  name
    .strip_prefix("td-report-")
    .and_then(|s| s.strip_suffix(".md"))
    .and_then(|s| s.split_once('-'))
    .is_some_and(|(boot, item)| hex32(boot) && hex32(item))
}

/// takt がプロジェクトの `.takt` へ書く run の保存形式（`tasks.yaml` の対応表、`meta.json`、
/// 本体ログ、`reports/`）を一時ディレクトリへ作る。
///
/// 実ホームや実在の `takt-worktrees` は参照せず、run はすべてプロジェクトの `.takt/runs` の
/// 下に置きます。本体ログの record は実物のキー構成（type、step、persona、iteration、status、
/// timestamp、workflow、stack）に合わせた合成データです。
pub struct RunFixture {
  project_cwd: PathBuf,
}

/// `tasks.yaml` の1項目。`source_run_slug` は元 run の解決だけに使う別の値です。
pub struct RunTaskLine<'a> {
  pub run_slug:        Option<&'a str>,
  pub source_run_slug: Option<&'a str>,
}

/// worktree で動く run の `tasks.yaml` の1項目。`worktree_path` は takt が書く絶対パスです。
pub struct WorktreeTaskLine<'a> {
  pub run_slug:        Option<&'a str>,
  pub source_run_slug: Option<&'a str>,
  pub worktree_path:   &'a Path,
}

impl RunFixture {
  /// `worktree_path` を持つ項目だけで `tasks.yaml` の対応表を書く。
  pub fn write_worktree_tasks(&self, entries: &[WorktreeTaskLine<'_>]) {
    let mut yaml = String::from("tasks:\n");
    for entry in entries {
      let mut fields = Vec::new();
      if let Some(run_slug) = entry.run_slug {
        fields.push(format!("run_slug: {run_slug}"));
      }
      if let Some(source) = entry.source_run_slug {
        fields.push(format!("source_run_slug: {source}"));
      }
      fields.push(format!("worktree_path: {}", entry.worktree_path.display()));
      for (index, field) in fields.iter().enumerate() {
        let prefix = if index == 0 { "  - " } else { "    " };
        yaml.push_str(&format!("{prefix}{field}\n"));
      }
    }
    std::fs::write(self.project_cwd.join(".takt").join("tasks.yaml"), yaml).expect("tasks.yaml を書けます");
  }

  /// takt の LiveInterventionFileStore と同じく、プロジェクト側の
  /// `.takt/runs/<run_slug>/interventions.jsonl` へ指示書のイベントを1行ずつ書く。
  pub fn write_interventions(&self, run_slug: &str, events: &[serde_json::Value]) {
    let directory = self.project_cwd.join(".takt").join("runs").join(run_slug);
    std::fs::create_dir_all(&directory).expect("run のディレクトリを作れます");
    let text: String = events.iter().map(|event| format!("{event}\n")).collect();
    std::fs::write(directory.join("interventions.jsonl"), text).expect("interventions.jsonl を書けます");
  }

  pub fn new(project_cwd: &Path) -> RunFixture {
    std::fs::create_dir_all(project_cwd.join(".takt")).expect("プロジェクトの .takt を作れます");
    RunFixture { project_cwd: project_cwd.to_path_buf() }
  }

  /// `tasks.yaml` の対応表を書く。指定した run だけが対応表に載ります。
  pub fn write_tasks(&self, entries: &[RunTaskLine<'_>]) {
    let mut yaml = String::from("tasks:\n");
    for entry in entries {
      let mut fields = Vec::new();
      if let Some(run_slug) = entry.run_slug {
        fields.push(format!("run_slug: {run_slug}"));
      }
      if let Some(source) = entry.source_run_slug {
        fields.push(format!("source_run_slug: {source}"));
      }
      for (index, field) in fields.iter().enumerate() {
        let prefix = if index == 0 { "  - " } else { "    " };
        yaml.push_str(&format!("{prefix}{field}\n"));
      }
    }
    std::fs::write(self.project_cwd.join(".takt").join("tasks.yaml"), yaml).expect("tasks.yaml を書けます");
  }

  /// run のディレクトリ（`logs` を含む）を作って返す。
  pub fn run_dir(&self, run_slug: &str) -> PathBuf {
    let run_dir = self.project_cwd.join(".takt").join("runs").join(run_slug);
    std::fs::create_dir_all(run_dir.join("logs")).expect("run の logs ディレクトリを作れます");
    run_dir
  }

  pub fn write_meta(&self, run_slug: &str, meta: &serde_json::Value) {
    std::fs::write(self.run_dir(run_slug).join("meta.json"), meta.to_string()).expect("meta.json を書けます");
  }

  pub fn write_meta_raw(&self, run_slug: &str, text: &str) {
    std::fs::write(self.run_dir(run_slug).join("meta.json"), text).expect("meta.json を書けます");
  }

  pub fn body_log(&self, run_slug: &str) -> PathBuf {
    self.run_dir(run_slug).join("logs").join("session.jsonl")
  }

  /// 本体ログの末尾へ record を1行ずつ追記する。
  pub fn append_records(&self, run_slug: &str, records: &[serde_json::Value]) {
    use std::io::Write;
    let mut file =
      std::fs::OpenOptions::new().append(true).create(true).open(self.body_log(run_slug)).expect("本体ログを開けます");
    for record in records {
      let mut line = record.to_string();
      line.push('\n');
      file.write_all(line.as_bytes()).expect("本体ログへ追記できます");
    }
  }

  /// 本体ログの既読範囲にある `from` をすべて、同じバイト長の `to` へ書き換える。inode
  /// とファイルの大きさは
  /// 変えないため、読み取り位置を保持する読み取りは書き換えた範囲を読み直しません。
  pub fn overwrite_body_log_in_place(&self, run_slug: &str, from: &str, to: &str) {
    use std::io::{Seek, SeekFrom, Write};
    assert_eq!(from.len(), to.len(), "書き換えの前後でバイト長を揃えます");
    let path = self.body_log(run_slug);
    let text = std::fs::read_to_string(&path).expect("本体ログを読めます");
    let replaced = text.replace(from, to);
    assert_ne!(text, replaced, "書き換え対象 {from} が本体ログにあります");
    let mut file = std::fs::OpenOptions::new().write(true).open(&path).expect("本体ログを開けます");
    file.seek(SeekFrom::Start(0)).expect("先頭へ移動できます");
    file.write_all(replaced.as_bytes()).expect("本体ログを書き換えられます");
  }

  /// 本体ログの更新時刻を固定する。ログ群の最新更新時刻を決定的にするために使います。
  pub fn set_body_log_modified(&self, run_slug: &str, modified: DateTime<Utc>) {
    let file = std::fs::File::options().write(true).open(self.body_log(run_slug)).expect("本体ログを開けます");
    file.set_modified(std::time::SystemTime::from(modified)).expect("更新時刻を設定できます");
  }

  /// `reports/` の下へレポートを書く。`relative` は `/` 区切りの相対パスです。
  pub fn write_report(&self, run_slug: &str, relative: &str, content: &str) {
    let path = self.run_dir(run_slug).join("reports").join(relative);
    std::fs::create_dir_all(path.parent().expect("レポートの親があります")).expect("レポートの置き場を作れます");
    std::fs::write(path, content).expect("レポートを書けます");
  }
}

/// 実行中の run の `meta.json`。
pub fn running_meta(current_step: &str, current_iteration: i64, workflow: &str, start_time: &str) -> serde_json::Value {
  serde_json::json!({
    "workflow": workflow,
    "status": "running",
    "startTime": start_time,
    "currentStep": current_step,
    "currentIteration": current_iteration,
    "phase": 1,
    "updatedAt": start_time
  })
}

pub fn workflow_start_record(workflow: &str) -> serde_json::Value {
  serde_json::json!({ "type": "workflow_start", "workflow": workflow })
}

/// 最上位（stack の長さ 1）の step_complete。
pub fn step_complete_record(step: &str, persona: &str, iteration: i64, timestamp: &str) -> serde_json::Value {
  serde_json::json!({
    "type": "step_complete",
    "step": step,
    "persona": persona,
    "iteration": iteration,
    "status": "done",
    "timestamp": timestamp,
    "workflow": "development-core",
    "stack": [ { "workflow": "development-core", "step": step, "kind": "agent", "occurrence": 1 } ]
  })
}

/// step_start。`stack_steps` は外側から順の stack の step 名で、長さが stack の深さになります。
pub fn step_start_record(
  step: &str,
  workflow: &str,
  iteration: i64,
  timestamp: &str,
  stack_steps: &[&str],
) -> serde_json::Value {
  let stack: Vec<serde_json::Value> = stack_steps
    .iter()
    .map(|stack_step| serde_json::json!({ "workflow": workflow, "step": stack_step, "kind": "agent", "occurrence": 1 }))
    .collect();
  serde_json::json!({
    "type": "step_start",
    "step": step,
    "persona": "coder",
    "iteration": iteration,
    "timestamp": timestamp,
    "workflow": workflow,
    "stack": stack
  })
}

/// takt の `interventions.jsonl` の issued イベント。
pub fn issued_event(instruction_id: i64, issued_at: &str, content: &str) -> serde_json::Value {
  serde_json::json!({ "type": "issued", "instructionId": instruction_id, "issuedAt": issued_at, "content": content })
}

/// takt の `interventions.jsonl` の delivered イベント。`mode` は same_session / next_step /
/// batch_boundary です。
pub fn delivered_event(instruction_ids: &[i64], mode: &str, delivered_at: &str, step: &str) -> serde_json::Value {
  serde_json::json!({
    "type": "delivered",
    "instructionIds": instruction_ids,
    "deliveredAt": delivered_at,
    "mode": mode,
    "step": step,
    "phase": 1
  })
}

/// 集計の対象にならない種類（provider の出来事）の record。本体ログを大きくするために使います。
/// 1件の JSON はおよそ `payload_bytes` バイトです。
pub fn filler_record(index: usize, payload_bytes: usize) -> serde_json::Value {
  serde_json::json!({ "type": "provider_event", "index": index, "data": "x".repeat(payload_bytes) })
}

/// 本体ログの末尾へ、`total_bytes` を超えるまで集計対象外の record を追記する。
pub fn append_filler_records(fixture: &RunFixture, run_slug: &str, total_bytes: u64) {
  use std::io::Write;
  let mut file =
    std::fs::OpenOptions::new().append(true).create(true).open(fixture.body_log(run_slug)).expect("本体ログを開けます");
  let mut written = 0_u64;
  let mut index = 0;
  while written <= total_bytes {
    let mut line = filler_record(index, 4096).to_string();
    line.push('\n');
    file.write_all(line.as_bytes()).expect("本体ログへ追記できます");
    written += line.len() as u64;
    index += 1;
  }
}

pub fn thresholds() -> Thresholds {
  Thresholds {
    pending_decision_stale_minutes: StaleMinutes::try_from(240).expect("テストの閾値は有効です"),
    run_log_silent_minutes:         SilentMinutes::try_from(10).expect("テストの閾値は有効です"),
    mergeable_pr_stale_minutes:     takt_dash_backend::domain::MergeablePrStaleMinutes::try_from(30)
      .expect("テストの閾値は有効です"),
    connection_failure_count:       3,
    connection_delay_seconds:       120,
  }
}

#[derive(Clone, Default)]
pub struct CapturedLogs(Arc<Mutex<Vec<u8>>>);

impl CapturedLogs {
  pub fn contents(&self) -> String {
    let bytes = self.0.lock().expect("ログのバッファを取得できます").clone();
    String::from_utf8(bytes).expect("ログは UTF-8 です")
  }
}

thread_local! {
  /// このスレッドで動くテストのログの取り込み先。取り込み中のテストが無ければ None です。
  static CURRENT_LOGS: RefCell<Option<CapturedLogs>> = const { RefCell::new(None) };
}

/// グローバルな購読者の書き込み先。書き込んだスレッドの取り込み先へ振り分け、取り込み中の
/// テストが無いスレッドのログは捨てる。
struct ThreadLocalWriter;

impl Write for ThreadLocalWriter {
  fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
    CURRENT_LOGS.with(|current| {
      if let Some(logs) = current.borrow().as_ref() {
        logs.0.lock().expect("ログのバッファを取得できます").extend_from_slice(buffer);
      }
    });
    Ok(buffer.len())
  }

  fn flush(&mut self) -> std::io::Result<()> {
    Ok(())
  }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for ThreadLocalWriter {
  type Writer = ThreadLocalWriter;

  fn make_writer(&'a self) -> Self::Writer {
    ThreadLocalWriter
  }
}

/// drop したときに、このスレッドのログの取り込みを止める。
pub struct CaptureGuard;

impl Drop for CaptureGuard {
  fn drop(&mut self) {
    CURRENT_LOGS.with(|current| current.borrow_mut().take());
  }
}

/// このスレッドのログを取り込む。
///
/// tracing は callsite ごとの関心を全スレッドで共有してキャッシュする。テストごとに
/// `set_default` で購読者を差し替えると、購読者を持たない別のテストのスレッドが先に周期ログの
/// callsite を登録したときに「関心なし」がキャッシュされ、ログが届かなくなる。そのため購読者は
/// テストバイナリで1回だけグローバルに入れ、書き込み先をスレッドごとに振り分ける。
/// `#[tokio::test]` は current_thread で動くため、テストの中で起こしたタスクのログはテストの
/// スレッドで出る（`spawn_blocking` の中のログは取り込まない）。
pub fn capture_logs() -> (CapturedLogs, CaptureGuard) {
  static INITIALIZE: Once = Once::new();
  INITIALIZE.call_once(|| {
    tracing_subscriber::fmt()
      .with_max_level(tracing::Level::INFO)
      .with_ansi(false)
      .with_writer(ThreadLocalWriter)
      .init();
  });
  let logs = CapturedLogs::default();
  CURRENT_LOGS.with(|current| *current.borrow_mut() = Some(logs.clone()));
  (logs, CaptureGuard)
}
