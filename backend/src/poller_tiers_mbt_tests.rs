//! `specs/quint/poller-tiers/pollerTiers.qnt`（`fixed`）の `--mbt` トレースを
//! 実コード（[`read_scope`]・[`next_cycle_at_with_base`]・[`read_result_is_stale`]・
//! [`ReadToolSet::read_snapshot_scoped`]）へリプレイする Quint MBT テスト。

use std::{
  cell::RefCell,
  collections::HashMap,
  fs,
  os::unix::fs::MetadataExt,
  path::PathBuf,
  pin::Pin,
  sync::{Arc, Mutex},
  time::{Duration, SystemTime, UNIX_EPOCH},
};

use chrono::{DateTime, Utc};
use quint_connect::{quint_run, switch, Driver, Result, State, Step};
use serde::Deserialize;
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::{runtime::Runtime, sync::oneshot, task::JoinHandle, time::Instant};

use super::{next_cycle_at_with_base, stall_wait};
use crate::{
  domain::GoalId,
  mcp::{
    tools::read_keys::FileKeyFn, AuxBudget, CallError, ReadScope, ReadToolSet, ScopedOptions, ScopedRead,
    ToolCallError, ToolCaller, ToolError, TransportError,
  },
  model::ProjectSnapshot,
  poller::{read_result_is_stale, read_scope},
  run_progress::RunLogHandles,
};

const CONFIG_SECS: i64 = 10;
const IDLE_CONFIG_SECS: i64 = 20;
const FAST_SECS: i64 = 1;
const STALL_BASE_SECS: i64 = 3;
const SETTLE_SECS: i64 = 2;
const MAX_STALLS: u32 = 5;
const NONE: i64 = -100;
const BASE_TS_SECS: i64 = 1_700_000_000;
const SCALE_SECS: i64 = 100;
const SCALE_NS: i128 = (SCALE_SECS as i128) * 1_000_000_000;
const VIRTUAL_ORIGIN_TICKS: i64 = 10_000;
const GOAL_ID: &str = "g1";
const TASK_NAME: &str = "t1";

#[derive(Default)]
struct FileKeyTable {
  anchor_ns:      i128,
  tasks_ino:      u64,
  tasks_stat:     u64,
  tasks_write_at: i64,
  goals_ino:      u64,
  goals_stat:     u64,
  goals_write_at: i64,
}

thread_local! {
  static FILE_KEY_TABLE: RefCell<FileKeyTable> = RefCell::new(FileKeyTable::default());
}

fn virtual_file_key(metadata: &fs::Metadata) -> (u64, u64, u64, i128, i128) {
  let ino = metadata.ino();
  FILE_KEY_TABLE.with(|cell| {
    let table = cell.borrow();
    let (stat, write_at) = if ino == table.tasks_ino {
      (table.tasks_stat, table.tasks_write_at)
    } else if ino == table.goals_ino {
      (table.goals_stat, table.goals_write_at)
    } else {
      (0, -CONFIG_SECS)
    };
    let mtime_ns = table.anchor_ns - (VIRTUAL_ORIGIN_TICKS as i128) * SCALE_NS + (write_at as i128) * SCALE_NS;
    (stat, ino, 0, mtime_ns, mtime_ns)
  })
}

fn key_settle_for(now: i64) -> Duration {
  let secs = (VIRTUAL_ORIGIN_TICKS + SETTLE_SECS - now) * SCALE_SECS - (SCALE_SECS / 2);
  Duration::from_secs(secs.max(0) as u64)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize)]
#[serde(tag = "tag")]
enum Phase {
  Idle,
  Reading,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize)]
#[serde(tag = "tag")]
enum Kind {
  Fast,
  Full,
}

#[derive(Debug, Eq, PartialEq, Deserialize)]
struct PollerTiersRecord {
  now:                 i64,
  demand:              bool,
  phase:               Phase,
  kind:                Kind,
  #[serde(rename = "goalsUpgrade")]
  goals_upgrade:       bool,
  #[serde(rename = "skipTasks")]
  skip_tasks:          bool,
  #[serde(rename = "cycleStart")]
  cycle_start:         i64,
  #[serde(rename = "lastStart")]
  last_start:          i64,
  #[serde(rename = "lastEnd")]
  last_end:            i64,
  #[serde(rename = "lastStalled")]
  last_stalled:        bool,
  #[serde(rename = "stallCount")]
  stall_count:         i64,
  #[serde(rename = "lastFullStart")]
  last_full_start:     i64,
  #[serde(rename = "fullWriteSeq")]
  full_write_seq:      i64,
  #[serde(rename = "writeSeq")]
  write_seq:           i64,
  #[serde(rename = "startWriteSeq")]
  start_write_seq:     i64,
  #[serde(rename = "shownTasks")]
  shown_tasks:         i64,
  #[serde(rename = "shownGoals")]
  shown_goals:         i64,
  #[serde(rename = "shownOutside")]
  shown_outside:       i64,
  #[serde(rename = "shownWriteEffect")]
  shown_write_effect:  i64,
  #[serde(rename = "shownNotifs")]
  shown_notifs:        i64,
  #[serde(rename = "shownGoalTaskVer")]
  shown_goal_task_ver: i64,
  #[serde(rename = "goalsBasisVer")]
  goals_basis_ver:     i64,
  #[serde(rename = "shownIdle")]
  shown_idle:          bool,
  #[serde(rename = "idleWait")]
  idle_wait:           bool,
  #[serde(rename = "recTasks")]
  rec_tasks:           bool,
  #[serde(rename = "recGoals")]
  rec_goals:           bool,
}

#[derive(Debug, Eq, PartialEq, Deserialize)]
struct PollerTiersState {
  #[serde(rename = "fixed::pollerTiers::s")]
  s: PollerTiersRecord,
}

#[derive(Clone, Copy)]
struct CycleWorld {
  tasks_ver:     i64,
  goals_ver:     i64,
  outside_ver:   i64,
  write_effect:  i64,
  listed_notifs: i64,
  goal_task_ver: i64,
}

#[derive(Clone, Copy)]
enum FinishCommand {
  Complete { notif_fails: bool },
  Stall,
}

struct MockShared {
  called_tools: Vec<String>,
  notif_fails:  bool,
  stalled:      bool,
}

struct MockToolCaller {
  world:    CycleWorld,
  shared:   Arc<Mutex<MockShared>>,
  pause_rx: Option<oneshot::Receiver<FinishCommand>>,
}

impl MockToolCaller {
  fn goals_response(&self) -> String {
    json!({
      "goals": [{
        "id": GOAL_ID,
        "status": "created",
        "executionStatus": "active",
        "objective": self.world.goals_ver.to_string(),
        "integrationBranch": self.world.write_effect.to_string(),
        "pausedReason": self.world.goal_task_ver.to_string(),
        "notificationCount": self.world.listed_notifs,
      }],
      "nextOffset": null,
    })
    .to_string()
  }

  fn tasks_response(&self) -> String {
    let started_at = DateTime::<Utc>::from_timestamp(BASE_TS_SECS + self.world.goal_task_ver, 0)
      .expect("有効なタイムスタンプです")
      .to_rfc3339();
    json!({
      "tasks": [{
        "name": TASK_NAME,
        "goalId": GOAL_ID,
        "status": "running",
        "startedAt": started_at,
        "sourceRunSlug": self.world.tasks_ver.to_string(),
        "currentStep": self.world.outside_ver.to_string(),
        "mergeTask": false,
      }],
      "nextOffset": null,
    })
    .to_string()
  }

  fn notifications_response(&self) -> String {
    let items: Vec<Value> = (0..self.world.listed_notifs)
      .map(|i| {
        json!({
          "id": format!("n{i}"),
          "kind": "info",
          "message": format!("notif-{i}"),
          "recordedAt": "2026-01-01T00:00:00Z",
        })
      })
      .collect();
    json!({ "items": items, "nextOffset": null }).to_string()
  }
}

impl ToolCaller for MockToolCaller {
  fn call_tool<'a>(
    &'a mut self,
    name: &'a str,
    _arguments: Value,
  ) -> Pin<Box<dyn std::future::Future<Output = std::result::Result<String, CallError>> + Send + 'a>> {
    let name = name.to_owned();
    Box::pin(async move {
      self.shared.lock().expect("モック状態のロックが壊れています").called_tools.push(name.clone());
      match name.as_str() {
        | "takt_list_goals" => Ok(self.goals_response()),
        | "takt_list_tasks" => {
          if let Some(rx) = self.pause_rx.take() {
            match rx.await.expect("終了指令が送信されます") {
              | FinishCommand::Complete { notif_fails } => {
                self.shared.lock().expect("ロック").notif_fails = notif_fails;
                Ok(self.tasks_response())
              },
              | FinishCommand::Stall => {
                self.shared.lock().expect("ロック").stalled = true;
                Err(CallError::Transport(TransportError::Timeout(3)))
              },
            }
          } else if self.shared.lock().expect("ロック").stalled {
            Err(CallError::Transport(TransportError::Timeout(3)))
          } else {
            Ok(self.tasks_response())
          }
        },
        | "takt_list_standalone_inquiries" => {
          if let Some(rx) = self.pause_rx.take() {
            match rx.await.expect("終了指令が送信されます") {
              | FinishCommand::Complete { notif_fails } => {
                self.shared.lock().expect("ロック").notif_fails = notif_fails;
                Ok(json!({ "inquiries": [], "nextOffset": null }).to_string())
              },
              | FinishCommand::Stall => {
                self.shared.lock().expect("ロック").stalled = true;
                Err(CallError::Transport(TransportError::Timeout(3)))
              },
            }
          } else {
            Ok(json!({ "inquiries": [], "nextOffset": null }).to_string())
          }
        },
        | "takt_list_goal_questions" => Ok(json!({ "questions": [], "nextOffset": null }).to_string()),
        | "takt_list_goal_registration_proposals" => Ok(json!({ "proposals": [], "nextOffset": null }).to_string()),
        | "takt_get_goal" => {
          if self.shared.lock().expect("ロック").notif_fails {
            Err(CallError::Tool(ToolCallError {
              tool:    "takt_get_goal".to_owned(),
              message: "simulated notification read failure".to_owned(),
              refused: true,
            }))
          } else {
            Ok(self.notifications_response())
          }
        },
        | other => panic!("想定外の道具が呼ばれました: {other}"),
      }
    })
  }

  fn connection_key(&self) -> String {
    "mbt:poller-tiers".to_owned()
  }
}

struct ActiveRead {
  handle:    JoinHandle<std::result::Result<ScopedRead, ToolError>>,
  finish_tx: oneshot::Sender<FinishCommand>,
  shared:    Arc<Mutex<MockShared>>,
}

struct PollerTiersDriver {
  runtime:              Runtime,
  tempdir:              TempDir,
  instant_origin:       Instant,
  // poller 状態（本番コードから観測・更新）
  now:                  i64,
  demand:               bool,
  phase:                Phase,
  kind:                 Kind,
  goals_upgrade:        bool,
  skip_tasks:           bool,
  cycle_start:          i64,
  last_start:           i64,
  last_end:             i64,
  last_stalled:         bool,
  stall_count:          u32,
  full_read:            Option<(Instant, u64)>,
  full_read_tick:       i64,
  write_seq:            u64,
  start_write_seq:      u64,
  keys_usable:          bool,
  previous:             Option<ProjectSnapshot>,
  active:               Option<ActiveRead>,
  // world（takt の実ファイルと擬似サーバー状態）
  tasks_ver:            i64,
  tasks_stat:           u64,
  tasks_write_at:       i64,
  goals_ver:            i64,
  goals_stat:           u64,
  goals_write_at:       i64,
  outside_ver:          i64,
  write_effect:         i64,
  takt_notifs:          i64,
  takt_notifs_at_start: u64,
  goal_task_ver:        i64,
  world_idle:           bool,
  s_idle:               bool,
  shown_idle:           bool,
  idle_wait:            bool,
}

impl Default for PollerTiersDriver {
  fn default() -> Self {
    let runtime =
      tokio::runtime::Builder::new_current_thread().build().expect("単一スレッド Tokio ランタイムを作成できます");
    let tempdir = tempfile::tempdir().expect("一時ディレクトリを作成できます");
    let mut driver = Self {
      runtime,
      tempdir,
      instant_origin: Instant::now(),
      now: 0,
      demand: false,
      phase: Phase::Idle,
      kind: Kind::Full,
      goals_upgrade: false,
      skip_tasks: false,
      cycle_start: 0,
      last_start: -CONFIG_SECS,
      last_end: 0,
      last_stalled: false,
      stall_count: 0,
      full_read: None,
      full_read_tick: NONE,
      write_seq: 0,
      start_write_seq: 0,
      keys_usable: true,
      previous: None,
      active: None,
      tasks_ver: 0,
      tasks_stat: 0,
      tasks_write_at: -CONFIG_SECS,
      goals_ver: 0,
      goals_stat: 0,
      goals_write_at: -CONFIG_SECS,
      outside_ver: 0,
      write_effect: 0,
      takt_notifs: 0,
      takt_notifs_at_start: 0,
      goal_task_ver: 0,
      world_idle: false,
      s_idle: false,
      shown_idle: false,
      idle_wait: false,
    };
    driver.reset();
    driver
  }
}

impl PollerTiersDriver {
  fn instant_at(&self, t: i64) -> Instant {
    let offset = u64::try_from(t + CONFIG_SECS).expect("時刻は -CONFIG 以上です");
    self.instant_origin + Duration::from_secs(offset)
  }

  fn tick_from_instant(&self, instant: Instant) -> i64 {
    instant.saturating_duration_since(self.instant_origin).as_secs() as i64 - CONFIG_SECS
  }

  fn base_interval(&self) -> Duration {
    Duration::from_secs(if self.idle_wait { IDLE_CONFIG_SECS } else { CONFIG_SECS } as u64)
  }

  fn effective_interval(&self) -> Duration {
    if self.demand {
      Duration::from_secs(FAST_SECS as u64)
    } else {
      self.base_interval()
    }
  }

  fn poller_due(&self) -> i64 {
    let due = next_cycle_at_with_base(
      self.instant_at(self.last_start),
      self.instant_at(self.last_end),
      self.effective_interval(),
      self.stall_count,
      self.base_interval(),
      Duration::from_secs(STALL_BASE_SECS as u64),
    );
    self.tick_from_instant(due)
  }

  fn tasks_path(&self) -> PathBuf {
    self.tempdir.path().join(".takt").join("tasks.yaml")
  }

  fn goal_path(&self) -> PathBuf {
    self.tempdir.path().join(".takt").join("goals").join(GOAL_ID).join("goal.json")
  }

  fn write_tasks_file(&self) -> u64 {
    let path = self.tasks_path();
    fs::create_dir_all(path.parent().expect("親ディレクトリ")).expect("tasks.yaml の親を作成できます");
    let body = format!("tasks:\n  - name: {TASK_NAME}\n    status: running\n    ver: {}\n", self.tasks_ver);
    fs::write(&path, body).expect("tasks.yaml を書けます");
    fs::symlink_metadata(&path).expect("tasks.yaml の stat を取れます").ino()
  }

  fn write_goal_file(&self) -> u64 {
    let path = self.goal_path();
    fs::create_dir_all(path.parent().expect("親ディレクトリ")).expect("goal.json の親を作成できます");
    let body = format!(r#"{{"id":"{GOAL_ID}","ver":{}}}"#, self.goals_ver);
    fs::write(&path, body).expect("goal.json を書けます");
    fs::symlink_metadata(&path).expect("goal.json の stat を取れます").ino()
  }

  fn sync_file_key_table(&self, tasks_ino: u64, goals_ino: u64) {
    FILE_KEY_TABLE.with(|cell| {
      let mut table = cell.borrow_mut();
      table.tasks_ino = tasks_ino;
      table.tasks_stat = self.tasks_stat;
      table.tasks_write_at = self.tasks_write_at;
      table.goals_ino = goals_ino;
      table.goals_stat = self.goals_stat;
      table.goals_write_at = self.goals_write_at;
    });
  }

  fn drain_runtime(&self) {
    self.runtime.block_on(async {
      for _ in 0..16 {
        tokio::task::yield_now().await;
      }
    });
  }

  fn reset(&mut self) {
    if let Some(active) = self.active.take() {
      active.handle.abort();
      drop(active.finish_tx);
      self.drain_runtime();
    }
    self.instant_origin = Instant::now();
    self.now = 0;
    self.demand = false;
    self.phase = Phase::Idle;
    self.kind = Kind::Full;
    self.goals_upgrade = false;
    self.skip_tasks = false;
    self.cycle_start = 0;
    self.last_start = -CONFIG_SECS;
    self.last_end = 0;
    self.last_stalled = false;
    self.stall_count = 0;
    self.full_read = None;
    self.full_read_tick = NONE;
    self.write_seq = 0;
    self.start_write_seq = 0;
    self.keys_usable = true;
    self.previous = None;
    self.tasks_ver = 0;
    self.tasks_stat = 0;
    self.tasks_write_at = -CONFIG_SECS;
    self.goals_ver = 0;
    self.goals_stat = 0;
    self.goals_write_at = -CONFIG_SECS;
    self.outside_ver = 0;
    self.write_effect = 0;
    self.takt_notifs = 0;
    self.takt_notifs_at_start = 0;
    self.goal_task_ver = 0;
    self.world_idle = false;
    self.s_idle = false;
    self.shown_idle = false;
    self.idle_wait = false;

    let anchor_ns = SystemTime::now().duration_since(UNIX_EPOCH).expect("UNIX 時刻").as_nanos() as i128;
    let tasks_ino = self.write_tasks_file();
    let goals_ino = self.write_goal_file();
    FILE_KEY_TABLE.with(|cell| {
      *cell.borrow_mut() = FileKeyTable {
        anchor_ns,
        tasks_ino,
        tasks_stat: self.tasks_stat,
        tasks_write_at: self.tasks_write_at,
        goals_ino,
        goals_stat: self.goals_stat,
        goals_write_at: self.goals_write_at,
      };
    });
  }

  fn begin(&mut self) {
    assert_eq!(self.phase, Phase::Idle);
    assert!(
      self.now >= self.poller_due(),
      "pollerDue={} を待たずに begin されました (now={})",
      self.poller_due(),
      self.now
    );

    // 詰まりの後の待ち（stall_wait）が上限 CONFIG を超えないことを確認する。
    let wait = stall_wait(
      self.stall_count,
      Duration::from_secs(STALL_BASE_SECS as u64),
      Duration::from_secs(CONFIG_SECS as u64),
    );
    assert!(wait <= Duration::from_secs(CONFIG_SECS as u64));

    let scope = read_scope(
      self.previous.is_some(),
      self.full_read,
      self.effective_interval(),
      Duration::from_secs(CONFIG_SECS as u64),
      self.instant_at(self.now),
      self.write_seq,
      self.keys_usable,
    );

    self.phase = Phase::Reading;
    self.kind = match scope {
      | ReadScope::Fast => Kind::Fast,
      | ReadScope::Full => Kind::Full,
    };
    self.cycle_start = self.now;
    self.last_start = self.now;
    self.start_write_seq = self.write_seq;
    self.takt_notifs_at_start = self.takt_notifs as u64;
    self.s_idle = self.world_idle;

    let world = CycleWorld {
      tasks_ver:     self.tasks_ver,
      goals_ver:     self.goals_ver,
      outside_ver:   self.outside_ver,
      write_effect:  self.write_effect,
      listed_notifs: self.takt_notifs,
      goal_task_ver: self.goal_task_ver,
    };
    let (finish_tx, finish_rx) = oneshot::channel();
    let shared =
      Arc::new(Mutex::new(MockShared { called_tools: Vec::new(), notif_fails: false, stalled: false }));
    let mut caller = MockToolCaller { world, shared: shared.clone(), pause_rx: Some(finish_rx) };
    let cwd = self.tempdir.path().to_path_buf();
    let prev = self.previous.clone();
    let key_settle = key_settle_for(self.now);
    let file_key: FileKeyFn = virtual_file_key;
    let run_logs = RunLogHandles::<&str>::default().handle_for(&"p1", &cwd);

    let handle = self.runtime.spawn(async move {
      let mut tools = ReadToolSet::new(&mut caller, cwd);
      let opts = ScopedOptions {
        scope,
        use_keys: true,
        tasks_skip: true,
        key_settle,
        file_key,
        workflows: HashMap::new(),
        budget: Arc::new(AuxBudget::new()),
      };
      let mut branches: Vec<ReadToolSet> = Vec::new();
      tools.read_snapshot_scoped(prev.as_ref(), &run_logs, &mut branches, opts).await
    });

    self.drain_runtime();

    let called = shared.lock().expect("ロック").called_tools.clone();
    self.goals_upgrade = self.kind == Kind::Fast && called.iter().any(|name| name == "takt_list_goals");
    self.skip_tasks = !called.iter().any(|name| name == "takt_list_tasks");
    self.active = Some(ActiveRead { handle, finish_tx, shared });
  }

  fn finish(&mut self, notif_fails: bool) {
    let active = self.active.take().expect("Reading 中のタスクが存在します");
    let _ = active.finish_tx.send(FinishCommand::Complete { notif_fails });
    let scoped = self
      .runtime
      .block_on(active.handle)
      .expect("読み取りタスクがパニックしません")
      .expect("時間切れのない周期は成功します");

    assert_eq!(scoped.goals_upgraded, self.goals_upgrade, "begin 時の goalsUpgrade 観測と一致します");
    assert_eq!(scoped.tasks_skipped, self.skip_tasks, "begin 時の skipTasks 観測と一致します");

    let stale = read_result_is_stale(self.start_write_seq, self.write_seq);
    if !stale {
      // 通知の差分読みの契約を直接検証する：
      // - 通知の読みが失敗（縮退）した全部読みでは notification_counts へ記録せず、goals_key
      //   も落とす。
      // - 通知の読みが成功した全部読みでは listed_notifs が記録される。
      let goal_id = GoalId::try_from(GOAL_ID).expect("有効なゴール ID です");
      let recorded_count = scoped.snapshot.terminal_reads.notification_counts.get(&goal_id).copied();
      if scoped.read == ReadScope::Full {
        if notif_fails && active.shared.lock().expect("ロック").called_tools.iter().any(|n| n == "takt_get_goal") {
          assert_eq!(recorded_count, None, "通知読み失敗時は件数を記録しません");
          assert!(scoped.snapshot.terminal_reads.goals_key.is_none(), "通知読み失敗時は goals_key を記録しません");
        } else {
          assert_eq!(recorded_count, Some(self.takt_notifs_at_start), "通知読み成功/スキップ時は件数が一致します");
        }
      }
      if scoped.read == ReadScope::Full && !scoped.tasks_skipped {
        self.full_read = Some((self.instant_at(self.cycle_start), self.start_write_seq));
        self.full_read_tick = self.cycle_start;
      }
      self.keys_usable = scoped.keys_usable;
      self.previous = Some(scoped.snapshot);
      self.shown_idle = self.s_idle;
      self.idle_wait = self.s_idle;
    } else {
      self.idle_wait = false;
    }

    self.phase = Phase::Idle;
    self.last_end = self.now;
    self.last_stalled = false;
    self.stall_count = 0;
  }

  fn finish_stalled(&mut self) {
    let active = self.active.take().expect("Reading 中のタスクが存在します");
    let _ = active.finish_tx.send(FinishCommand::Stall);
    let result = self.runtime.block_on(active.handle).expect("読み取りタスクがパニックしません");
    assert!(
      matches!(result, Err(ToolError::Transport(TransportError::Timeout(_)))),
      "finishStalled は Timeout で失敗します: {result:?}"
    );
    drop(active.shared);

    self.phase = Phase::Idle;
    self.last_end = self.now;
    self.last_stalled = true;
    self.stall_count = self.stall_count.saturating_add(1).min(MAX_STALLS);
    self.idle_wait = false;
  }

  fn demand_change(&mut self) {
    self.demand = !self.demand;
  }

  fn write(&mut self) {
    self.write_seq += 1;
    self.write_effect += 1;
  }

  fn notify(&mut self) {
    self.takt_notifs += 1;
    self.goals_ver += 1;
    self.goals_stat += 1;
    self.goals_write_at = self.now;
    let goals_ino = self.write_goal_file();
    let tasks_ino = fs::symlink_metadata(self.tasks_path()).expect("tasks.yaml stat").ino();
    self.sync_file_key_table(tasks_ino, goals_ino);
  }

  fn goal_write(&mut self, same_grain: bool) {
    self.goals_ver += 1;
    if !same_grain {
      self.goals_stat += 1;
      self.goals_write_at = self.now;
    }
    let goals_ino = self.write_goal_file();
    let tasks_ino = fs::symlink_metadata(self.tasks_path()).expect("tasks.yaml stat").ino();
    self.sync_file_key_table(tasks_ino, goals_ino);
  }

  fn tasks_write(&mut self, changes: bool, same_grain: bool) {
    if changes {
      self.tasks_ver += 1;
    }
    if !same_grain {
      self.tasks_stat += 1;
      self.tasks_write_at = self.now;
    }
    let tasks_ino = self.write_tasks_file();
    let goals_ino = fs::symlink_metadata(self.goal_path()).expect("goal.json stat").ino();
    self.sync_file_key_table(tasks_ino, goals_ino);
  }

  fn outside_change(&mut self) {
    self.outside_ver += 1;
  }

  fn task_change(&mut self) {
    self.tasks_ver += 1;
    self.tasks_stat += 1;
    self.tasks_write_at = self.now;
    self.goal_task_ver += 1;
    let tasks_ino = self.write_tasks_file();
    let goals_ino = fs::symlink_metadata(self.goal_path()).expect("goal.json stat").ino();
    self.sync_file_key_table(tasks_ino, goals_ino);
  }

  fn idle_change(&mut self) {
    self.world_idle = !self.world_idle;
  }

  fn tick(&mut self, d: i64) {
    let target = if self.phase == Phase::Idle { (self.now + d).min(self.poller_due()) } else { self.now + d };
    self.now = target;
  }
}

fn parse_i64(text: &str) -> i64 {
  text.parse::<i64>().expect("テスト用の整数フィールドです")
}

impl State<PollerTiersDriver> for PollerTiersState {
  fn from_driver(driver: &PollerTiersDriver) -> Result<Self> {
    let (
      shown_tasks,
      shown_goals,
      shown_outside,
      shown_write_effect,
      shown_notifs,
      shown_goal_task_ver,
      goals_basis_ver,
      rec_tasks,
      rec_goals,
    ) = match &driver.previous {
      | None => (NONE, NONE, NONE, NONE, 0, 0, 0, false, false),
      | Some(snapshot) => {
        let task = snapshot.tasks.first().expect("タスクが 1 件あります");
        let goal = snapshot.goals.first().expect("ゴールが 1 件あります");
        let shown_tasks = parse_i64(task.source_run_slug.as_deref().expect("tasksVer"));
        let shown_goals = parse_i64(&goal.objective.text);
        let shown_outside = parse_i64(task.current_step.as_deref().expect("outsideVer"));
        let shown_write_effect = parse_i64(&goal.integration_branch);
        let shown_notifs = snapshot.notifications.len() as i64;
        let shown_goal_task_ver = task.started_at.expect("startedAt").timestamp() - BASE_TS_SECS;
        let goals_basis_ver = parse_i64(goal.paused_reason.as_deref().expect("goalsBasisVer"));
        let rec_tasks = snapshot.terminal_reads.tasks_key.is_some();
        let rec_goals = snapshot.terminal_reads.goals_key.is_some();
        (
          shown_tasks,
          shown_goals,
          shown_outside,
          shown_write_effect,
          shown_notifs,
          shown_goal_task_ver,
          goals_basis_ver,
          rec_tasks,
          rec_goals,
        )
      },
    };

    Ok(Self {
      s: PollerTiersRecord {
        now: driver.now,
        demand: driver.demand,
        phase: driver.phase,
        kind: driver.kind,
        goals_upgrade: driver.goals_upgrade,
        skip_tasks: driver.skip_tasks,
        cycle_start: driver.cycle_start,
        last_start: driver.last_start,
        last_end: driver.last_end,
        last_stalled: driver.last_stalled,
        stall_count: i64::from(driver.stall_count),
        last_full_start: driver.full_read_tick,
        full_write_seq: driver.full_read.map_or(0, |(_, seq)| seq as i64),
        write_seq: driver.write_seq as i64,
        start_write_seq: driver.start_write_seq as i64,
        shown_tasks,
        shown_goals,
        shown_outside,
        shown_write_effect,
        shown_notifs,
        shown_goal_task_ver,
        goals_basis_ver,
        shown_idle: driver.shown_idle,
        idle_wait: driver.idle_wait,
        rec_tasks,
        rec_goals,
      },
    })
  }
}

impl Driver for PollerTiersDriver {
  type State = PollerTiersState;

  #[allow(non_snake_case)]
  fn step(&mut self, step: &Step) -> Result {
    switch!(step {
      init => self.reset(),
      step => self.reset(),
      begin => self.begin(),
      finish(fails) => self.finish(fails),
      finishStalled => self.finish_stalled(),
      demandChange => self.demand_change(),
      write => self.write(),
      notify => self.notify(),
      goalWrite(sameGrain) => self.goal_write(sameGrain),
      tasksWrite(changes, sameGrain) => self.tasks_write(changes, sameGrain),
      outsideChange => self.outside_change(),
      taskChange => self.task_change(),
      idleChange => self.idle_change(),
      tick(d) => self.tick(d),
    })
  }
}

#[quint_run(
  spec = "../specs/quint/poller-tiers/pollerTiers.qnt",
  main = "fixed",
  max_samples = 100,
  max_steps = 80,
  seed = "0x41"
)]
fn mbt_poller_tiers_matches_spec() -> impl Driver {
  PollerTiersDriver::default()
}
