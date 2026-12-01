//! `specs/quint/merge-wait-start/mergeWaitStart.qnt`（`fixed`）の `--mbt` トレースを
//! 実コードの [`super::resolve_awaiting_merge_at`] と [`crate::store::is_human_merge_wait`] へ
//! リプレイする Quint MBT テスト。

use chrono::{DateTime, Duration, TimeZone, Utc};
use quint_connect::{quint_run, switch, Driver, Result, State, Step};
use serde::Deserialize;

use super::resolve_awaiting_merge_at;
use crate::{
  domain::{GoalId, TaskName},
  model::{ExecutionStatus, GoalEntry, GoalStatus, PreviewText, ProjectSnapshot, TaskEntry, TaskStatus},
  store::is_human_merge_wait,
};

const GOAL_ID: &str = "g1";
const MERGE_TASK_NAME: &str = "merge-task";
const TERMINAL_STATUSES: [TaskStatus; 4] =
  [TaskStatus::Completed, TaskStatus::Failed, TaskStatus::Exceeded, TaskStatus::PrFailed];

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize)]
#[serde(tag = "tag", content = "value")]
enum Start {
  NoStart,
  At(i64),
}

impl Start {
  fn at_least(self, bound: i64) -> bool {
    matches!(self, Self::At(t) if t >= bound)
  }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize)]
#[serde(tag = "tag")]
enum Phase {
  Created,
  AwaitingMerge,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize)]
#[serde(tag = "tag", content = "value")]
enum MergeTask {
  NoTask,
  Pending,
  Running,
  Done(i64),
  DoneNoTime,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReadState {
  start:      Start,
  awaiting:   bool,
  human_wait: bool,
  time:       i64,
  restarts:   i64,
}

impl ReadState {
  const EMPTY: Self =
    Self { start: Start::NoStart, awaiting: false, human_wait: false, time: -1, restarts: -1 };
}

#[derive(Debug, Eq, PartialEq, Deserialize)]
struct MergeWaitStartState {
  #[serde(rename = "fixed::mergeWaitStart::clock")]
  clock:       i64,
  #[serde(rename = "fixed::mergeWaitStart::phase")]
  phase:       Phase,
  #[serde(rename = "fixed::mergeWaitStart::task")]
  task:        MergeTask,
  #[serde(rename = "fixed::mergeWaitStart::notif")]
  notif:       Start,
  #[serde(rename = "fixed::mergeWaitStart::prevStart")]
  prev_start:  Start,
  #[serde(rename = "fixed::mergeWaitStart::restarts")]
  restarts:    i64,
  #[serde(rename = "fixed::mergeWaitStart::lastRead")]
  last_read:   ReadState,
  #[serde(rename = "fixed::mergeWaitStart::beforeLast")]
  before_last: ReadState,
}

#[derive(Clone, Copy, Debug)]
struct ReadAudit {
  began:    Start,
  evidence: bool,
  period:   i64,
}

impl ReadAudit {
  const EMPTY: Self = Self { began: Start::NoStart, evidence: false, period: -1 };
}

struct MergeWaitStartDriver {
  goal_id:            GoalId,
  task_name:          TaskName,
  clock:              i64,
  goal_status:        GoalStatus,
  merge_task:         Option<TaskEntry>,
  notif:              Option<DateTime<Utc>>,
  prev_snapshot:      Option<ProjectSnapshot>,
  restarts:           i64,
  finish_count:       usize,
  last_read:          ReadState,
  before_last:        ReadState,
  wait_began:         Start,
  period:             i64,
  changed_between:    bool,
  changed_since_read: bool,
  last_audit:         ReadAudit,
  before_last_audit:  ReadAudit,
}

impl Default for MergeWaitStartDriver {
  fn default() -> Self {
    let mut driver = Self {
      goal_id:            GoalId::try_from(GOAL_ID).expect("テストのゴール ID は有効です"),
      task_name:          TaskName::try_from(MERGE_TASK_NAME).expect("テストのタスク名は有効です"),
      clock:              0,
      goal_status:        GoalStatus::Created,
      merge_task:         None,
      notif:              None,
      prev_snapshot:      None,
      restarts:           0,
      finish_count:       0,
      last_read:          ReadState::EMPTY,
      before_last:        ReadState::EMPTY,
      wait_began:         Start::NoStart,
      period:             0,
      changed_between:    false,
      changed_since_read: false,
      last_audit:         ReadAudit::EMPTY,
      before_last_audit:  ReadAudit::EMPTY,
    };
    driver.reset();
    driver
  }
}

impl State<MergeWaitStartDriver> for MergeWaitStartState {
  fn from_driver(driver: &MergeWaitStartDriver) -> Result<Self> {
    let phase = match driver.goal_status {
      | GoalStatus::Created => Phase::Created,
      | GoalStatus::AwaitingMerge => Phase::AwaitingMerge,
      | other => panic!("モデル外のゴール状態です: {other:?}"),
    };
    let task = match &driver.merge_task {
      | None => MergeTask::NoTask,
      | Some(entry) => match entry.status {
        | TaskStatus::Pending => MergeTask::Pending,
        | TaskStatus::Running => MergeTask::Running,
        | TaskStatus::Completed | TaskStatus::Failed | TaskStatus::Exceeded | TaskStatus::PrFailed => {
          match entry.completed_at {
            | Some(completed_at) => MergeTask::Done(time_to_tick(completed_at)),
            | None => MergeTask::DoneNoTime,
          }
        },
      },
    };
    let prev_start = option_time_to_start(
      driver
        .prev_snapshot
        .as_ref()
        .and_then(|snapshot| snapshot.goals.iter().find(|entry| entry.goal_id == driver.goal_id))
        .and_then(|entry| entry.awaiting_merge_at),
    );
    let state = Self {
      clock: driver.clock,
      phase,
      task,
      notif: option_time_to_start(driver.notif),
      prev_start,
      restarts: driver.restarts,
      last_read: driver.last_read,
      before_last: driver.before_last,
    };

    // 仕様の安全不変条件 5 件を実装の観測結果でも直接検証する。
    if state.last_read.human_wait && driver.last_audit.evidence {
      match driver.last_audit.began {
        | Start::At(began) => assert!(
          state.last_read.start.at_least(began),
          "notBeforeWait 違反: start={:?}, began={began}",
          state.last_read.start
        ),
        | Start::NoStart => panic!("notBeforeWait 違反: humanWait だが began が NoStart です"),
      }
    }
    if state.last_read.awaiting && !state.last_read.human_wait {
      assert_eq!(state.last_read.start, Start::NoStart, "noStartWhileFinishing 違反");
    }
    if state.last_read.human_wait && state.before_last.human_wait && !driver.changed_between {
      assert_eq!(state.last_read.start, state.before_last.start, "noReset 違反");
    }
    if state.last_read.human_wait
      && state.before_last.human_wait
      && driver.last_audit.period == driver.before_last_audit.period
      && state.last_read.restarts == state.before_last.restarts
    {
      if let Start::At(prev) = state.before_last.start {
        assert!(
          state.last_read.start.at_least(prev),
          "neverMovesBack 違反: prev={prev}, current={:?}",
          state.last_read.start
        );
      }
    }
    if let Start::At(start) = state.last_read.start {
      assert!(start <= state.last_read.time, "notInFuture 違反: start={start}, time={}", state.last_read.time);
    }

    Ok(state)
  }
}

impl Driver for MergeWaitStartDriver {
  type State = MergeWaitStartState;

  #[allow(non_snake_case)]
  fn step(&mut self, step: &Step) -> Result {
    switch!(step {
      init => self.reset(),
      // Quint 0.32.0 Rust evaluator がトレース先頭に "step" を残す場合に備えて初期化と同等に扱う。
      step => self.reset(),
      tick => self.tick(),
      enterAwaitingMerge => self.enter_awaiting_merge(),
      enqueueMergeTask => self.enqueue_merge_task(),
      startMergeTask => self.start_merge_task(),
      finishMergeTask(withTime) => self.finish_merge_task(withTime),
      cleanupTasks => self.cleanup_tasks(),
      reopen => self.reopen(),
      restart => self.restart(),
      read => self.read(),
    })
  }
}

impl MergeWaitStartDriver {
  fn reset(&mut self) {
    self.clock = 0;
    self.goal_status = GoalStatus::Created;
    self.merge_task = None;
    self.notif = None;
    self.prev_snapshot = None;
    self.restarts = 0;
    self.finish_count = 0;
    self.last_read = ReadState::EMPTY;
    self.before_last = ReadState::EMPTY;
    self.wait_began = Start::NoStart;
    self.period = 0;
    self.changed_between = false;
    self.changed_since_read = false;
    self.last_audit = ReadAudit::EMPTY;
    self.before_last_audit = ReadAudit::EMPTY;
  }

  fn tick(&mut self) {
    self.clock += 1;
  }

  fn current_human_wait(&self) -> bool {
    let tasks: Vec<&TaskEntry> = self.merge_task.iter().collect();
    is_human_merge_wait(self.goal_status, &self.goal_id, &tasks)
  }

  fn update_upstream(
    &mut self,
    next_status: GoalStatus,
    next_task: Option<TaskEntry>,
    next_notif: Option<DateTime<Utc>>,
  ) {
    let was_waiting = self.current_human_wait();
    let prev_completed = self.merge_task.as_ref().and_then(|task| task.completed_at);
    let was_done_no_time = self.is_done_no_time(self.merge_task.as_ref());

    self.goal_status = next_status;
    self.merge_task = next_task;
    self.notif = next_notif;

    let now_waiting = self.current_human_wait();
    let next_completed = self.merge_task.as_ref().and_then(|task| task.completed_at);
    let now_done_no_time = self.is_done_no_time(self.merge_task.as_ref());

    let next_began = if !now_waiting {
      Start::NoStart
    } else if !was_waiting {
      Start::At(self.clock)
    } else if next_completed != prev_completed && next_completed.is_some() {
      option_time_to_start(next_completed)
    } else if now_done_no_time && !was_done_no_time {
      Start::At(self.clock)
    } else {
      self.wait_began
    };

    if next_began != self.wait_began {
      self.period += 1;
    }
    self.wait_began = next_began;
    self.changed_since_read = true;
  }

  fn is_done_no_time(&self, task: Option<&TaskEntry>) -> bool {
    task.is_some_and(|entry| !entry.is_active_merge_task_of(&self.goal_id) && entry.completed_at.is_none())
  }

  fn make_task(&self, status: TaskStatus, completed_at: Option<DateTime<Utc>>) -> TaskEntry {
    TaskEntry {
      name: self.task_name.clone(),
      goal_id: Some(self.goal_id.clone()),
      status,
      started_at: None,
      completed_at,
      run_slug: None,
      source_run_slug: None,
      current_step: None,
      merge_task: true,
    }
  }

  fn make_goal(&self, awaiting_merge_at: Option<DateTime<Utc>>) -> GoalEntry {
    GoalEntry {
      goal_id: self.goal_id.clone(),
      status: self.goal_status,
      execution_status: ExecutionStatus::Active,
      objective: PreviewText::default(),
      integration_branch: String::new(),
      pull_request_number: None,
      pull_request_url: None,
      pull_request_state: None,
      awaiting_merge_at,
      paused_reason: None,
    }
  }

  fn enter_awaiting_merge(&mut self) {
    let next_task = self.merge_task.clone();
    self.update_upstream(GoalStatus::AwaitingMerge, next_task, Some(tick_to_time(self.clock)));
  }

  fn enqueue_merge_task(&mut self) {
    let task = self.make_task(TaskStatus::Pending, None);
    self.update_upstream(self.goal_status, Some(task), self.notif);
  }

  fn start_merge_task(&mut self) {
    let task = self.make_task(TaskStatus::Running, None);
    self.update_upstream(self.goal_status, Some(task), self.notif);
  }

  fn finish_merge_task(&mut self, with_time: bool) {
    // 完了・失敗・上限超過・PR 失敗の 4 状態すべてが同じ終端として扱われることを巡回検証する。
    let status = TERMINAL_STATUSES[self.finish_count % TERMINAL_STATUSES.len()];
    self.finish_count += 1;
    let completed_at = with_time.then(|| tick_to_time(self.clock));
    let task = self.make_task(status, completed_at);
    self.update_upstream(self.goal_status, Some(task), self.notif);
  }

  fn cleanup_tasks(&mut self) {
    self.update_upstream(self.goal_status, None, self.notif);
  }

  fn reopen(&mut self) {
    let next_task = self.merge_task.clone();
    self.update_upstream(GoalStatus::Created, next_task, self.notif);
  }

  fn restart(&mut self) {
    self.prev_snapshot = None;
    self.restarts += 1;
    self.changed_since_read = true;
  }

  fn read(&mut self) {
    let observed_at = tick_to_time(self.clock);
    let goal = self.make_goal(None);
    let tasks: Vec<TaskEntry> = self.merge_task.clone().into_iter().collect();
    let prev_start_before = option_time_to_start(
      self
        .prev_snapshot
        .as_ref()
        .and_then(|snapshot| snapshot.goals.iter().find(|entry| entry.goal_id == self.goal_id))
        .and_then(|entry| entry.awaiting_merge_at),
    );
    let evidence = match self.wait_began {
      | Start::NoStart => true,
      | Start::At(began) => {
        let completed = option_time_to_start(self.merge_task.as_ref().and_then(|task| task.completed_at));
        let notif = option_time_to_start(self.notif);
        prev_start_before.at_least(began)
          || completed.at_least(began)
          || notif.at_least(began)
          || (self.is_done_no_time(self.merge_task.as_ref()) && prev_start_before == Start::NoStart)
      },
    };

    let resolved = resolve_awaiting_merge_at(&goal, self.notif, &tasks, self.prev_snapshot.as_ref(), observed_at);
    let human_wait = self.current_human_wait();

    self.prev_snapshot =
      Some(ProjectSnapshot { goals: vec![self.make_goal(resolved)], tasks, ..ProjectSnapshot::empty() });
    self.before_last = self.last_read;
    self.before_last_audit = self.last_audit;
    self.last_read = ReadState {
      start: option_time_to_start(resolved),
      awaiting: self.goal_status == GoalStatus::AwaitingMerge,
      human_wait,
      time: self.clock,
      restarts: self.restarts,
    };
    self.last_audit = ReadAudit { began: self.wait_began, evidence, period: self.period };
    self.changed_between = self.changed_since_read;
    self.changed_since_read = false;
  }
}

fn base_time() -> DateTime<Utc> {
  Utc.with_ymd_and_hms(2026, 11, 13, 0, 0, 0).single().expect("基準の時刻は有効です")
}

fn tick_to_time(tick: i64) -> DateTime<Utc> {
  base_time() + Duration::minutes(tick)
}

fn time_to_tick(time: DateTime<Utc>) -> i64 {
  (time - base_time()).num_minutes()
}

fn option_time_to_start(time: Option<DateTime<Utc>>) -> Start {
  match time {
    | Some(value) => Start::At(time_to_tick(value)),
    | None => Start::NoStart,
  }
}

#[quint_run(
  spec = "../specs/quint/merge-wait-start/mergeWaitStart.qnt",
  main = "fixed",
  max_samples = 100,
  max_steps = 30,
  seed = "0x90"
)]
fn mbt_resolve_awaiting_merge_at_matches_merge_wait_start_spec() -> impl Driver {
  MergeWaitStartDriver::default()
}
