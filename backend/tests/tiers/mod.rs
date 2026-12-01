//! Isolated HTTP project, its local TAKT files and the independent mock answers.
use std::{
  fs,
  path::{Path, PathBuf},
  sync::Arc,
  time::Duration,
};

use serde_json::{json, Value};
use takt_dash_backend::{
  activity::ActivityStore,
  config::load_config,
  mcp::McpClientRegistry,
  model::ProjectSnapshot,
  poller::Poller,
  refresh::{Attempt, DemandGuard, RefreshDemand, ScreenId},
  store::StateStore,
};
use tokio::time::Instant;

use crate::common::HttpMockServer;

pub const TASKS: &str = "takt_list_tasks";
pub const GOALS: &str = "takt_list_goals";
pub const QUESTIONS: &str = "takt_list_goal_questions";
pub const NOTICES: &str = "takt_get_goal";
pub const INQUIRIES: &str = "takt_list_standalone_inquiries";
pub const PROPOSALS: &str = "takt_list_goal_registration_proposals";
pub const SECOND: Duration = Duration::from_secs(1);
pub fn goal(id: &str) -> Value {
  json!({"id":id,"status":"created","executionStatus":"active","objective":format!("ゴール {id}"),"integrationBranch":format!("takt/{id}")})
}
pub fn state() -> Value {
  json!({"goals":[goal("g1")],"tasks":[{"name":"t1","status":"pending"}]})
}
pub fn notice(id: &str) -> Value {
  json!({"id":id,"kind":"blocked","body":"依存解決に失敗しました","recordedAt":"2026-11-13T09:30:00Z"})
}
pub fn question() -> Value {
  json!({"id":"q1","status":"pending","kind":"question","body":"どうしますか","createdAt":"2026-11-13T09:00:00Z"})
}
pub fn replace(path: &Path, bytes: impl AsRef<[u8]>) {
  let tmp = path.with_extension("tmp");
  fs::write(&tmp, bytes).unwrap();
  fs::rename(tmp, path).unwrap();
}
pub fn yaml(tasks: &Value) -> String {
  let tasks = tasks.as_array().unwrap();
  if tasks.is_empty() {
    return "tasks: []\n".into();
  }
  let mut s = String::from("tasks:\n");
  for task in tasks {
    s.push_str(&format!(
      "  - name: {}\n    status: {}\n",
      task["name"].as_str().unwrap(),
      task["status"].as_str().unwrap()
    ));
    if let Some(slug) = task["runSlug"].as_str() {
      s.push_str(&format!("    run_slug: {slug}\n"));
    }
  }
  s
}
pub fn goal_file(cwd: &Path, id: &str) -> PathBuf {
  cwd.join(".takt/goals").join(id).join("goal.json")
}
pub fn mirror(cwd: &Path, s: &Value) {
  fs::create_dir_all(cwd.join(".takt")).unwrap();
  replace(&cwd.join(".takt/tasks.yaml"), yaml(&s["tasks"]));
  for g in s["goals"].as_array().unwrap() {
    let p = goal_file(cwd, g["id"].as_str().unwrap());
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    replace(&p, g.to_string());
  }
}
pub struct Fixture {
  pub server:     HttpMockServer,
  pub cwd:        PathBuf,
  pub config:     PathBuf,
  pub state_path: PathBuf,
  pub db:         PathBuf,
  pub store:      Arc<StateStore>,
  pub registry:   McpClientRegistry,
  pub demand:     RefreshDemand,
  pub guard:      Option<DemandGuard>,
  pub base:       Instant,
  pub activity:   Arc<ActivityStore>,
  _dir:           tempfile::TempDir,
}
impl Fixture {
  pub fn new(s: &Value) -> Self {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let state_path = root.join("state.json");
    replace(&state_path, s.to_string());
    let server = HttpMockServer::start_with_token(&state_path, None, &["tier", "fixture"].join("-"));
    let cwd = root.join("project");
    mirror(&cwd, s);
    let db = root.join("activity.sqlite");
    let config = root.join("config.json");
    replace(&config,json!({
 "mcpServers":{"mock":{"type":"http","url":server.url(),"headers":{"Authorization":format!("Bearer {}",server.token())},"fileHost":"local"}},
 "servers":{"mock":{"name":"mock","kind":"Mac mini","concurrency":4}},
 "projects":[{"name":"project","server":"mock","writeServer":"mock","about":"","cwd":cwd}],
 "intervalSeconds":30,"thresholds":{"pendingDecisionStaleMinutes":240,"runLogSilentMinutes":10},
 "sqlite":{"path":db},"autoTerminateClosedGoals":false
 }).to_string());
    let cfg = load_config(&config).unwrap();
    let store = Arc::new(StateStore::new(cfg.server_meta, cfg.projects, cfg.thresholds));
    let activity = Arc::new(ActivityStore::open(&db).unwrap());
    let demand = RefreshDemand::new();
    let base = Instant::now();
    let guard = Some(
      demand
        .acquire(
          ScreenId::try_from("0123456789abcdef0123456789abcdef").unwrap(),
          Attempt::try_from(1).unwrap(),
          SECOND,
          base,
        )
        .unwrap(),
    );
    Self {
      server,
      cwd,
      config,
      state_path,
      db,
      store,
      activity,
      registry: McpClientRegistry::new(),
      demand,
      guard,
      base,
      _dir: dir,
    }
  }

  pub fn base_poller(&self) -> Poller {
    let (tx, _) = tokio::sync::broadcast::channel(16);
    Poller::new(self.config.clone(), self.activity.clone(), self.store.clone(), tx, self.registry.clone())
      .with_refresh_demand(self.demand.clone())
  }

  pub fn config_edit(&self, edit: impl FnOnce(&mut Value)) {
    let mut cfg = serde_json::from_slice(&fs::read(&self.config).unwrap()).unwrap();
    edit(&mut cfg);
    replace(&self.config, cfg.to_string());
  }

  pub fn save(&self, s: &Value) {
    replace(&self.state_path, s.to_string())
  }

  pub fn tasks(&self) -> PathBuf {
    self.cwd.join(".takt/tasks.yaml")
  }

  pub fn sync_tasks(&self, s: &Value) {
    replace(&self.tasks(), yaml(&s["tasks"]));
    self.save(s)
  }

  pub fn snapshot(&self) -> ProjectSnapshot {
    self.store.slot("project").unwrap().snapshot.unwrap()
  }

  pub fn write(&self) {
    self.registry.record_write("mock", "project");
  }
}
pub fn count(calls: &[Value], tool: &str) -> usize {
  calls.iter().filter(|c| c["name"] == tool).count()
}
pub async fn wait_for(mut ready: impl FnMut() -> bool) {
  tokio::time::timeout(Duration::from_secs(10), async {
    while !ready() {
      tokio::time::sleep(Duration::from_millis(5)).await
    }
  })
  .await
  .expect("mock observation deadline");
}
