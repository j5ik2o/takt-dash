//! #40. Each cycle reads an isolated mock and an independently writable local project.
mod common;
mod tiers;
use std::{fs, path::Path, time::Duration};

use proptest::prelude::*;
use serde_json::{json, Value};
use takt_dash_backend::{
  model::{GoalStatus, TaskStatus},
  poller::{next_cycle_at, read_scope, run_until_stopped, CycleReport, Poller, ReadScope},
};
use tiers::*;
use tokio::time::Instant;

impl Fixture {
  fn poller(&self, skip: bool) -> Poller {
    self.base_poller().with_tasks_skip(skip).with_key_settle(Duration::ZERO)
  }

  pub async fn read(&self, p: &mut Poller, k: u64) -> CycleReport {
    let now = self.base + Duration::from_secs(k);
    p.read_cycle_once_on(chrono::Utc::now(), now).await.unwrap()
  }

  pub async fn cycle(&self, p: &mut Poller, k: u64) -> Vec<Value> {
    let before = self.server.recorded_calls().len();
    let r = self.read(p, k).await;
    assert_eq!((r.projects_read, r.projects_failed), (1, 0), "cycle {k}");
    self.server.recorded_calls().split_off(before)
  }
}

proptest! {
  #[test]
  fn e33_full_read_conditions(
    snapshot in any::<bool>(), record in any::<bool>(), demand in any::<bool>(),
    elapsed in 0u32..=31, changed in any::<bool>(), keys in any::<bool>(),
  ) {
    let start = Instant::now();
    let config = SECOND * 30;
    let effective = if demand { SECOND } else { config };
    let scope = read_scope(snapshot, record.then_some((start, 0)), effective, config,
                           start + SECOND * elapsed, u64::from(changed), keys);
    prop_assert_eq!(scope == ReadScope::Fast, snapshot && record && demand && elapsed < 30 && !changed && keys);
  }

  #[test]
  fn e40_stall_deadline_caps_and_reset(
    elapsed in 0u32..=100, stalls in 0u32..=100, interval in 2u32..=90, demand in any::<bool>(),
  ) {
    let start = Instant::now();
    let end = start + SECOND * elapsed;
    let config = SECOND * interval;
    let effective = if demand { SECOND } else { config };
    let nominal = start + effective;
    let expected = if stalls == 0 || !demand {
      nominal
    } else {
      let backoff = 5u32.saturating_mul(2u32.saturating_pow(stalls - 1)).min(interval);
      nominal.max(end + SECOND * backoff)
    };
    prop_assert_eq!(next_cycle_at(start, end, effective, stalls, config), expected);
  }
}

#[tokio::test]
async fn e34_full_at_zero_and_thirty_with_live_demand() {
  let f = Fixture::new(&state());
  let mut p = f.poller(false);
  for k in 0..32u32 {
    f.demand.touch(f.guard.as_ref().unwrap(), SECOND, f.base + SECOND * k).unwrap();
    let c = f.cycle(&mut p, k.into()).await;
    assert_eq!(count(&c, GOALS), usize::from(k % 30 == 0), "cycle {k}");
    for tool in [TASKS, INQUIRIES, QUESTIONS, PROPOSALS] {
      assert_eq!(count(&c, tool), 1, "{tool} at {k}");
    }
    assert_eq!(count(&c, NOTICES), usize::from(k % 30 == 0));
  }
}
#[tokio::test]
async fn e34_expired_demand_returns_to_full() {
  let f = Fixture::new(&state());
  let mut p = f.poller(false);
  for (k, expected) in [(0, 1), (14, 0), (15, 1), (16, 1)] {
    assert_eq!(count(&f.cycle(&mut p, k).await, GOALS), expected);
  }
}
#[tokio::test]
async fn e35_fast_preserves_goals_and_detects_standalone_task() {
  let mut s = state();
  s["goals"][0]["status"] = json!("awaiting_merge");
  let mut notification = notice("n1");
  notification["kind"] = json!("awaiting_merge");
  s["notifications"] = json!({"g1":[notification]});
  let f = Fixture::new(&s);
  let mut p = f.poller(false);
  f.cycle(&mut p, 0).await;
  let old = f.snapshot();
  assert!(old.goals[0].awaiting_merge_at.is_some());
  s["tasks"][0]["status"] = json!("failed");
  f.sync_tasks(&s);
  let r = f.read(&mut p, 1).await;
  assert_eq!(r.events_recorded, 1);
  let snap = f.snapshot();
  assert_eq!(snap.goals, old.goals);
  assert_eq!(snap.notifications, old.notifications);
  assert_eq!(snap.tasks[0].status, TaskStatus::Failed);
  assert_eq!(count(&f.server.recorded_calls(), GOALS), 1);
}
#[tokio::test]
async fn e36_discard_full_read_after_concurrent_write() {
  let mut s = state();
  let f = Fixture::new(&s);
  let mut p = f.poller(false);
  f.cycle(&mut p, 0).await;
  f.write();
  s["delayMs"] = json!({GOALS:100});
  f.save(&s);
  let stale = f.read(&mut p, 1);
  let write = async {
    wait_for(|| count(&f.server.recorded_calls(), GOALS) == 2).await;
    f.write();
  };
  let (report, ()) = tokio::join!(stale, write);
  assert_eq!(report.projects_read, 0);
  assert_eq!(count(&f.cycle(&mut p, 2).await, GOALS), 1);
  assert_eq!(count(&f.cycle(&mut p, 3).await, GOALS), 0);
}
#[tokio::test]
async fn e37_notification_counts_are_committed_on_success() {
  let mut s = state();
  s["goals"] = json!([goal("g1"), goal("g2")]);
  s["listNotificationCount"] = json!(true);
  s["notifications"] = json!({"g1":[notice("n1")]});
  let mut f = Fixture::new(&s);
  f.guard.take();
  let mut p = f.poller(false);
  assert_eq!(count(&f.cycle(&mut p, 0).await, NOTICES), 2);
  assert_eq!(count(&f.cycle(&mut p, 1).await, NOTICES), 0);
  s["notifications"]["g1"].as_array_mut().unwrap().push(notice("n2"));
  s["isError"] = json!(["takt_get_goal:g1"]);
  f.save(&s);
  for k in [2, 3] {
    let c = f.cycle(&mut p, k).await;
    let calls: Vec<_> = c.iter().filter(|c| c["name"] == NOTICES).collect();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0]["arguments"]["goalId"], "g1");
    assert_eq!(f.snapshot().notifications.len(), if k == 2 { 1 } else { 2 });
    s["isError"] = json!([]);
    f.save(&s);
  }
  assert_eq!(count(&f.cycle(&mut p, 4).await, NOTICES), 0);
  s["listNotificationCount"] = json!(false);
  f.save(&s);
  for k in [5, 6] {
    assert_eq!(count(&f.cycle(&mut p, k).await, NOTICES), 2);
  }
}
fn timeline(path: &Path) -> Vec<Value> {
  fs::read_to_string(path).unwrap_or_default().lines().map(|l| serde_json::from_str(l).unwrap()).collect()
}
#[tokio::test]
async fn e38_endpoint_permits_bound_overlapping_http_calls() {
  for projects in [1, 2] {
    let mut s = state();
    let f = Fixture::new(&s);
    let trace = f.cwd.join("timeline");
    s["timeline"] = json!(trace);
    s["delayMs"] = json!({GOALS:200,TASKS:200,INQUIRIES:200});
    if projects == 2 {
      let a = f.cwd.with_file_name("short");
      let empty = json!({"goals":[],"tasks":[]});
      mirror(&a, &empty);
      s["byCwd"] = json!({a.to_str().unwrap():empty});
      f.config_edit(|cfg| {
        let mut project = cfg["projects"][0].clone();
        project["name"] = json!("short");
        project["cwd"] = json!(a);
        cfg["projects"].as_array_mut().unwrap().push(project);
      });
    }
    f.save(&s);
    let mut p = f.poller(false);
    assert_eq!(f.read(&mut p, 0).await.projects_read, projects);
    let mut active = 0;
    let mut tasks = false;
    let mut inquiries = false;
    let mut overlap = false;
    for event in timeline(&trace) {
      let start = event["phase"] == "start";
      if start {
        active += 1
      } else {
        active -= 1
      }
      assert!((0..=projects as isize).contains(&active));
      if event["cwd"] == json!(f.cwd) {
        if event["name"] == TASKS {
          tasks = start;
        }
        if event["name"] == INQUIRIES {
          inquiries = start;
        }
        overlap |= tasks && inquiries;
      }
    }
    assert_eq!(active, 0);
    assert_eq!(overlap, projects == 2);
  }
}
#[tokio::test]
async fn e39_timeout_skips_remaining_questions_but_adopts_all_task_pages() {
  let mut s = state();
  s["goals"] = json!([goal("g1"), goal("g2")]);
  s["goalQuestions"] = json!({"g2":[question()]});
  let f = Fixture::new(&s);
  fs::remove_file(f.tasks()).unwrap();
  let mut p = f.poller(false).with_read_timeout(Duration::from_millis(200));
  f.cycle(&mut p, 0).await;
  s["delayMs"] = json!({QUESTIONS:600});
  s["goalQuestions"] = json!({});
  let mut standalone = question();
  standalone["id"] = json!("s1");
  s["standaloneInquiries"] = json!([standalone]);
  s["tasks"] = json!((0..201).map(|i| json!({"name":format!("t{i}"),"status":"pending"})).collect::<Vec<_>>());
  f.save(&s);
  let (logs, _guard) = common::capture_logs();
  let c = f.cycle(&mut p, 1).await;
  assert_eq!(count(&c, TASKS), 5);
  assert_eq!(count(&c, QUESTIONS), 1);
  let stopped = c.iter().position(|call| call["name"] == QUESTIONS).unwrap();
  assert_eq!(c[stopped]["arguments"]["goalId"], "g1");
  assert!(c[stopped + 1..]
    .iter()
    .any(|call| call["name"] == TASKS && call["arguments"]["offset"].as_u64().unwrap_or(0) > 0));
  assert!(c[stopped + 1..].iter().all(|call| call["name"] == TASKS));
  assert_eq!(f.snapshot().tasks.len(), 201);
  let snapshot = f.snapshot();
  let ids: std::collections::BTreeSet<_> = snapshot.inquiries.iter().map(|q| q.inquiry_id.as_str()).collect();
  assert_eq!(ids, ["q1", "s1"].into_iter().collect());
  let log = logs.contents();
  let line = log.lines().find(|l| l.contains("cycle_ms=")).unwrap();
  assert_eq!(field(line, "tool_calls"), c.len());
  assert!(field(line, "tool_skipped") > 0);
}
fn assert_cycle_counter(logs: &common::CapturedLogs, key: &str, expected: usize) {
  let text = logs.contents();
  let line = text.lines().rev().find(|line| line.contains("cycle_ms=")).unwrap();
  assert_eq!(field(line, key), expected, "{line}");
}

fn field(line: &str, key: &str) -> usize {
  line
    .split_whitespace()
    .find_map(|w| w.strip_prefix(&format!("{key}=")))
    .unwrap_or_else(|| panic!("missing {key}: {line}"))
    .parse()
    .unwrap()
}

#[tokio::test]
async fn e43_finishing_task_promotes_goal_in_same_cycle() {
  let mut s = state();
  s["goals"][0]["status"] = json!("awaiting_merge");
  s["tasks"][0] = json!({"name":"finish","goalId":"g1","mergeTask":true,"status":"running"});
  let f = Fixture::new(&s);
  let mut p = f.poller(false);
  f.cycle(&mut p, 0).await;
  s["goals"][0]["status"] = json!("completed");
  s["tasks"][0]["status"] = json!("completed");
  f.sync_tasks(&s);
  let c = f.cycle(&mut p, 1).await;
  assert_eq!(count(&c, GOALS), 1);
  assert_eq!(count(&c, NOTICES), 1);
  assert_eq!(f.snapshot().goals[0].status, GoalStatus::Completed);
  assert_eq!(f.snapshot().tasks[0].status, TaskStatus::Completed);
  assert!(f
    .store
    .pending_decisions(chrono::Utc::now(), takt_dash_backend::model::PendingDecisionFilter::AwaitingMerge)
    .is_empty());
  assert!(f
    .activity
    .recent_events(20)
    .unwrap()
    .iter()
    .all(|event| event.kind != takt_dash_backend::model::EventKind::AwaitingMerge));
}
#[tokio::test]
async fn e44_unchanged_key_skips_only_fast_reads() {
  let mut f = Fixture::new(&state());
  let mut p = f.poller(true);
  f.cycle(&mut p, 0).await;
  let tasks = f.snapshot().tasks;
  assert_eq!(count(&f.cycle(&mut p, 1).await, TASKS), 0);
  assert_eq!(f.snapshot().tasks, tasks);
  f.guard.take();
  for k in [2, 3] {
    assert_eq!(count(&f.cycle(&mut p, k).await, TASKS), 1);
  }
}
#[tokio::test]
async fn e45_ten_empty_claims_skip_by_content() {
  let f = Fixture::new(&state());
  let mut p = f.poller(true);
  f.cycle(&mut p, 0).await;
  let (logs, _guard) = common::capture_logs();
  let bytes = fs::read(f.tasks()).unwrap();
  for k in 1..=10 {
    replace(&f.tasks(), &bytes);
    assert_eq!(count(&f.cycle(&mut p, k).await, TASKS), 0);
    assert_cycle_counter(&logs, "content_skipped", 1);
    assert_cycle_counter(&logs, "tasks_skipped", 1);
  }
}
#[tokio::test]
async fn e46_changed_rename_reads_once_even_before_settling() {
  let mut s = state();
  let f = Fixture::new(&s);
  let mut p = f.poller(true).with_key_settle(Duration::from_secs(60));
  f.cycle(&mut p, 0).await;
  s["tasks"][0]["name"] = json!("t2");
  f.sync_tasks(&s);
  assert_eq!(count(&f.cycle(&mut p, 1).await, TASKS), 1);
  assert_eq!(f.snapshot().tasks[0].name.as_str(), "t2");
  assert_eq!(count(&f.cycle(&mut p, 2).await, TASKS), 0);
}
#[tokio::test]
async fn e47_in_place_overwrite_with_restored_mtime() {
  let mut s = state();
  let f = Fixture::new(&s);
  let mut p = f.poller(true);
  f.cycle(&mut p, 0).await;
  let mtime = fs::metadata(f.tasks()).unwrap().modified().unwrap();
  s["tasks"][0]["name"] = json!("t2");
  f.save(&s);
  fs::write(f.tasks(), yaml(&s["tasks"])).unwrap();
  fs::File::options().write(true).open(f.tasks()).unwrap().set_modified(mtime).unwrap();
  assert_eq!(count(&f.cycle(&mut p, 1).await, TASKS), 1);
  assert_eq!(f.snapshot().tasks[0].name.as_str(), "t2");
  assert_eq!(count(&f.cycle(&mut p, 2).await, TASKS), 0);
}
#[tokio::test]
async fn e48_key_spans_all_pages() {
  for changed in [true, false] {
    let mut s = state();
    s["tasks"] = json!((0..51).map(|i| json!({"name":format!("t{i}"),"status":"pending"})).collect::<Vec<_>>());
    s["delayMs"] = json!({TASKS:100});
    let f = Fixture::new(&s);
    let mut p = f.poller(true);
    let write = async {
      wait_for(|| count(&f.server.recorded_calls(), TASKS) == 2).await;
      if changed {
        s["tasks"][0]["name"] = json!("new");
      }
      f.sync_tasks(&s);
    };
    let (calls, ()) = tokio::join!(f.cycle(&mut p, 0), write);
    assert_eq!(count(&calls, TASKS), 2);
    assert_eq!(count(&f.cycle(&mut p, 1).await, TASKS), if changed { 2 } else { 0 });
  }
}
#[tokio::test]
async fn e49_unusable_local_copy_always_reads_full() {
  for why in ["name", "status", "order", "goals", "missing", "symlink", "directory"] {
    let mut s = state();
    s["tasks"].as_array_mut().unwrap().push(json!({"name":"t2","status":"completed"}));
    let f = Fixture::new(&s);
    let path = f.tasks();
    match why {
      | "name" => s["tasks"][0]["name"] = json!("other"),
      | "status" => s["tasks"][0]["status"] = json!("failed"),
      | "order" => s["tasks"].as_array_mut().unwrap().reverse(),
      | "goals" => s["goals"] = json!([]),
      | "missing" => fs::remove_file(&path).unwrap(),
      | "directory" => {
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
      },
      | "symlink" => {
        let target = f.cwd.join("copy");
        fs::rename(&path, &target).unwrap();
        std::os::unix::fs::symlink(target, path).unwrap();
      },
      | _ => unreachable!(),
    }
    f.save(&s);
    let mut p = f.poller(true);
    let (logs, _guard) = common::capture_logs();
    for k in 0..3 {
      let c = f.cycle(&mut p, k).await;
      assert_eq!((count(&c, GOALS), count(&c, TASKS)), (1, 1), "{why}");
      if matches!(why, "name" | "order" | "status" | "goals") {
        assert_cycle_counter(&logs, "local_mismatch", 1);
      }
    }
  }
}
#[tokio::test]
async fn e50_external_change_appears_at_full_deadline() {
  let mut s = state();
  let f = Fixture::new(&s);
  let mut p = f.poller(true);
  f.cycle(&mut p, 0).await;
  s["tasks"][0]["name"] = json!("outside");
  f.save(&s);
  for k in 1..=30u32 {
    f.demand.touch(f.guard.as_ref().unwrap(), SECOND, f.base + SECOND * k).unwrap();
    let c = f.cycle(&mut p, k.into()).await;
    assert_eq!(count(&c, TASKS), usize::from(k == 30));
    assert_eq!(f.snapshot().tasks[0].name.as_str(), if k == 30 { "outside" } else { "t1" });
  }
}
#[tokio::test]
async fn e51_aux_timeout_forces_tasks_and_preserves_failure_baseline() {
  let mut s = state();
  s["goalQuestions"] = json!({"g1":[question()]});
  let f = Fixture::new(&s);
  let mut p = f.poller(true).with_read_timeout(Duration::from_millis(200));
  f.cycle(&mut p, 0).await;
  s["delayMs"] = json!({QUESTIONS:600});
  s["goalQuestions"] = json!({});
  f.save(&s);
  let (logs, _guard) = common::capture_logs();
  let c = f.cycle(&mut p, 1).await;
  assert_eq!(count(&c, TASKS), 1);
  assert_cycle_counter(&logs, "forced_tasks", 1);
  let old = f.snapshot();
  assert_eq!(old.inquiries.len(), 1);
  let at = f.store.slot("project").unwrap().last_read_at;
  s["delayMs"][TASKS] = json!(600);
  f.save(&s);
  let before = f.server.recorded_calls().len();
  assert_eq!(f.read(&mut p, 2).await.projects_failed, 1);
  let c = f.server.recorded_calls();
  assert_eq!(count(&c[before..], TASKS), 2);
  let slot = f.store.slot("project").unwrap();
  assert_eq!(slot.last_read_at, at);
  assert_eq!(slot.snapshot.unwrap().tasks, old.tasks);
  assert_eq!(slot.consecutive_failures, 1);
}
fn running() -> Value {
  let mut s = state();
  s["tasks"] = json!([{"name":"task-r1","status":"running","runSlug":"r1","startedAt":"2026-11-13T08:00:00Z"}]);
  s["workflows"] = json!({"development-core":["plan","implement"]});
  s
}
fn meta(f: &Fixture, step: &str) {
  common::RunFixture::new(&f.cwd)
    .write_meta("r1", &common::running_meta(step, 1, "development-core", "2026-11-13T09:00:00Z"));
}
fn run_fixture() -> Fixture {
  let f = Fixture::new(&running());
  meta(&f, "plan");
  common::RunFixture::new(&f.cwd).append_records("r1", &[common::workflow_start_record("development-core")]);
  f
}
#[tokio::test]
async fn e52_skipped_task_uses_current_local_run_step() {
  let f = run_fixture();
  let mut p = f.poller(true);
  f.cycle(&mut p, 0).await;
  meta(&f, "implement");
  assert_eq!(count(&f.cycle(&mut p, 1).await, TASKS), 0);
  assert_eq!(f.snapshot().tasks[0].current_step.as_deref(), Some("implement"));
}
#[tokio::test]
async fn e53_failed_event_record_does_not_commit_key() {
  let mut s = state();
  let f = Fixture::new(&s);
  let mut p = f.poller(true);
  f.cycle(&mut p, 0).await;
  let db = rusqlite::Connection::open(&f.db).unwrap();
  db.execute_batch("CREATE TRIGGER reject_events BEFORE INSERT ON events BEGIN SELECT RAISE(ABORT,'test'); END;")
    .unwrap();
  s["tasks"][0]["status"] = json!("failed");
  f.sync_tasks(&s);
  assert!(p.read_cycle_once_on(chrono::Utc::now(), f.base + SECOND).await.is_err());
  assert_eq!(f.snapshot().tasks[0].status, TaskStatus::Pending);
  db.execute_batch("DROP TRIGGER reject_events").unwrap();
  assert_eq!(count(&f.cycle(&mut p, 2).await, TASKS), 1);
  assert_eq!(f.snapshot().tasks[0].status, TaskStatus::Failed);
  assert_eq!(count(&f.cycle(&mut p, 3).await, TASKS), 0);
}
#[tokio::test]
async fn e55_goal_changes_promote_without_postponing_task_deadline() {
  let mut s = state();
  let f = Fixture::new(&s);
  let mut p = f.poller(true).with_key_settle(SECOND * 60);
  f.cycle(&mut p, 0).await;
  s["goals"][0]["objective"] = json!("updated");
  replace(&goal_file(&f.cwd, "g1"), s["goals"][0].to_string());
  f.save(&s);
  let (logs, _guard) = common::capture_logs();
  let c = f.cycle(&mut p, 1).await;
  assert_cycle_counter(&logs, "goals_upgraded", 1);
  assert_eq!((count(&c, GOALS), count(&c, TASKS), count(&c, NOTICES)), (1, 0, 1));
  assert_eq!(f.snapshot().goals[0].objective.text.as_str(), "updated");
  assert_eq!(count(&f.cycle(&mut p, 2).await, GOALS), 0);
  s["goals"].as_array_mut().unwrap().push(goal("g2"));
  s["goalQuestions"] = json!({"g2":[question()]});
  let file = goal_file(&f.cwd, "g2");
  fs::create_dir_all(file.parent().unwrap()).unwrap();
  replace(&file, "{}");
  f.save(&s);
  let c = f.cycle(&mut p, 3).await;
  assert_eq!(count(&c, TASKS), 0);
  assert!(c.iter().any(|c| c["name"] == QUESTIONS && c["arguments"]["goalId"] == "g2"));
  assert_eq!(f.snapshot().inquiries.len(), 1);
  for k in 4..=30u32 {
    f.demand.touch(f.guard.as_ref().unwrap(), SECOND, f.base + SECOND * k).unwrap();
    let c = f.cycle(&mut p, k.into()).await;
    assert_eq!(count(&c, TASKS), usize::from(k == 30));
  }
}
#[tokio::test]
async fn e56_workflow_cache_lasts_until_next_full_read() {
  let f = run_fixture();
  let mut p = f.poller(true);
  for (k, wanted) in [(0, 1), (1, 0), (2, 1)] {
    if k == 2 {
      f.write();
    }
    assert_eq!(count(&f.cycle(&mut p, k).await, "takt_get_workflow"), wanted);
  }
}
#[tokio::test]
async fn e58_failed_promotion_retries_both_change_sources() {
  for goal_key in [true, false] {
    for timeout in [false, true] {
      let mut s = state();
      let f = Fixture::new(&s);
      let mut p = f.poller(true).with_read_timeout(Duration::from_millis(200));
      f.cycle(&mut p, 0).await;
      s["goals"][0]["objective"] = json!("changed");
      if goal_key {
        replace(&goal_file(&f.cwd, "g1"), s["goals"][0].to_string());
      } else {
        s["tasks"][0]["goalId"] = json!("g1");
        s["tasks"][0]["status"] = json!("failed");
        f.sync_tasks(&s);
      }
      if timeout {
        s["delayMs"] = json!({GOALS:600});
      } else {
        s["isError"] = json!([GOALS]);
      }
      f.save(&s);
      assert_eq!(f.read(&mut p, 1).await.projects_failed, 1);
      assert_ne!(f.snapshot().goals[0].objective.text.as_str(), "changed");
      s["delayMs"] = json!({});
      s["isError"] = json!([]);
      f.save(&s);
      assert_eq!(count(&f.cycle(&mut p, 2).await, GOALS), 1);
      assert_eq!(f.snapshot().goals[0].objective.text.as_str(), "changed");
    }
  }
}

fn cycle_times(logs: &common::CapturedLogs) -> Vec<(i64, i64)> {
  logs
    .contents()
    .lines()
    .filter(|l| l.contains("cycle_ms="))
    .map(|l| {
      let end = chrono::DateTime::parse_from_rfc3339(l.split_whitespace().next().unwrap()).unwrap().timestamp_millis();
      (end - field(l, "cycle_ms") as i64, end)
    })
    .collect()
}
#[tokio::test]
async fn e41_timeout_wait_survives_reregistration_and_resets() {
  let mut s = state();
  s["delayMs"] = json!({TASKS:800});
  let f = Fixture::new(&s);
  let mut p = f.poller(false).with_read_timeout(Duration::from_millis(200)).with_stall_backoff_base(SECOND);
  let (logs, _guard) = common::capture_logs();
  let (tx, rx) = tokio::sync::watch::channel(false);
  let control = async {
    wait_for(|| cycle_times(&logs).len() == 1).await;
    let _live = f
      .demand
      .acquire(
        takt_dash_backend::refresh::ScreenId::try_from("0123456789abcdef0123456789abcdef").unwrap(),
        takt_dash_backend::refresh::Attempt::try_from(2).unwrap(),
        SECOND,
        Instant::now(),
      )
      .unwrap();
    wait_for(|| cycle_times(&logs).len() == 2).await;
    s["delayMs"] = json!({});
    f.save(&s);
    wait_for(|| cycle_times(&logs).len() == 4).await;
    tx.send(true).unwrap();
  };
  tokio::join!(run_until_stopped(&mut p, rx), control);
  let t = cycle_times(&logs);
  // Millisecond fields truncate the start and end separately.
  assert!(t[1].0 - t[0].1 >= 998, "{t:?}");
  assert!(t[2].0 - t[1].1 >= 1998, "{t:?}");
  assert!((998..1900).contains(&(t[3].0 - t[2].0)), "{t:?}");
}
#[tokio::test]
async fn e57_stop_interrupts_stall_wait() {
  let mut s = state();
  s["delayMs"] = json!({TASKS:800});
  let f = Fixture::new(&s);
  let mut p = f.poller(false).with_read_timeout(Duration::from_millis(200)).with_stall_backoff_base(SECOND * 8);
  let (logs, _guard) = common::capture_logs();
  let (tx, rx) = tokio::sync::watch::channel(false);
  let control = async {
    wait_for(|| !cycle_times(&logs).is_empty()).await;
    tx.send(true).unwrap();
    Instant::now()
  };
  let ((), sent) = tokio::join!(run_until_stopped(&mut p, rx), control);
  assert!(sent.elapsed() < SECOND * 2);
  assert_eq!(cycle_times(&logs).len(), 1);
  assert!(logs.contents().contains("stall_wait_ms=8000"));
}
#[tokio::test]
async fn e55_unsettled_equal_stat_compares_goal_bytes() {
  let mut s = state();
  let f = Fixture::new(&s);
  // Model a coarse filesystem. Equal keys with different bytes cannot reliably be
  // produced by restoring mtime alone, since the kernel updates ctime.
  let mut p =
    f.poller(true).with_key_settle(Duration::from_secs(100 * 365 * 86400)).with_file_key(|_| (1, 2, 32, 3, 4));
  f.cycle(&mut p, 0).await;
  assert_eq!(count(&f.cycle(&mut p, 1).await, GOALS), 0);
  let file = goal_file(&f.cwd, "g1");
  let bytes = fs::read_to_string(&file).unwrap();
  s["goals"][0]["executionStatus"] = json!("paused");
  fs::write(&file, bytes.replace("active", "paused")).unwrap();
  f.save(&s);
  assert_eq!(count(&f.cycle(&mut p, 2).await, GOALS), 1);
}
#[tokio::test]
async fn e55_degraded_notification_invalidates_goal_key() {
  let mut s = state();
  let f = Fixture::new(&s);
  let mut p = f.poller(true);
  f.cycle(&mut p, 0).await;
  s["isError"] = json!(["takt_get_goal:g1"]);
  s["notifications"] = json!({"g1":[notice("n1")]});
  f.save(&s);
  replace(&goal_file(&f.cwd, "g1"), s["notifications"]["g1"].to_string());
  assert_eq!(count(&f.cycle(&mut p, 1).await, GOALS), 1);
  s["isError"] = json!([]);
  f.save(&s);
  let c = f.cycle(&mut p, 2).await;
  assert_eq!((count(&c, GOALS), count(&c, NOTICES)), (1, 1));
  assert_eq!(f.snapshot().notifications.len(), 1);
  assert_eq!(count(&f.cycle(&mut p, 3).await, GOALS), 0);
}

#[tokio::test]
async fn e35_e43_e55_gh_and_manager_observe_only_adopted_full_reads() {
  use std::os::unix::fs::PermissionsExt;
  for goal_key in [false, true] {
    let mut s = state();
    s["goals"][0]["status"] = json!("awaiting_merge");
    s["goals"][0]["pullRequest"] = json!({"number":12,"url":"https://example.test/pr/12"});
    let f = Fixture::new(&s);
    let gh = f.cwd.join("gh");
    let manager = f.cwd.join("manager.jsonl");
    fs::write(
      &gh,
      "#!/bin/bash\nset -euo pipefail\nprintf '%s\\n' \"$*\" >> gh.calls\nprintf '{\"state\":\"CLOSED\"}\\n'\n",
    )
    .unwrap();
    fs::set_permissions(&gh, fs::Permissions::from_mode(0o755)).unwrap();
    f.config_edit(|cfg|{cfg["autoTerminateClosedGoals"]=json!(true);cfg["mcpServers"]["manager"]=json!({"command":"node","args":[common::mock_script(),"--state",f.state_path,"--calls",manager],"env":{},"manager":true});});
    let mut p = f.poller(goal_key).with_gh_program(gh);
    let probes = || fs::read_to_string(f.cwd.join("gh.calls")).unwrap_or_default().lines().count();
    f.cycle(&mut p, 0).await;
    assert_eq!(probes(), 1);
    assert_eq!(count(&f.cycle(&mut p, 1).await, GOALS), 0);
    assert_eq!(probes(), 1);
    assert!(timeline(&manager).is_empty());
    // The aborted goal becomes eligible for automatic termination on either upgrade.
    s["goals"][0]["executionStatus"] = json!("aborted");
    if goal_key {
      replace(&goal_file(&f.cwd, "g1"), s["goals"][0].to_string());
    } else {
      s["tasks"][0]["goalId"] = json!("g1");
      s["tasks"][0]["status"] = json!("completed");
      f.sync_tasks(&s);
    }
    f.save(&s);
    let c = f.cycle(&mut p, 2).await;
    assert_eq!(count(&c, GOALS), 1);
    assert!(probes() > 1);
    assert_eq!(count(&timeline(&manager), "takt_finish_goal"), 1);
    p.shutdown().await;
  }
}
#[tokio::test]
async fn e35_keyless_goals_probe_at_most_once_per_interval() {
  use std::os::unix::fs::PermissionsExt;
  let mut s = state();
  s["goals"][0]["status"] = json!("awaiting_merge");
  s["goals"][0]["pullRequest"] = json!({"number":12,"url":"https://example.test/pr/12"});
  let f = Fixture::new(&s);
  fs::remove_file(f.tasks()).unwrap();
  let gh = f.cwd.join("gh");
  fs::write(&gh, "#!/bin/bash\nset -euo pipefail\necho probe >> gh.calls\necho '{\"state\":\"OPEN\"}'\n").unwrap();
  fs::set_permissions(&gh, fs::Permissions::from_mode(0o755)).unwrap();
  let mut p = f.poller(false).with_gh_program(gh);
  for k in 0..=30 {
    let c = f.cycle(&mut p, k).await;
    assert_eq!(count(&c, GOALS), 1);
    assert_eq!(fs::read_to_string(f.cwd.join("gh.calls")).unwrap().lines().count(), if k < 30 { 1 } else { 2 });
  }
}
#[tokio::test]
async fn e43_goal_task_membership_promotes_and_resets_deadline() {
  let mut s = state();
  let f = Fixture::new(&s);
  let mut p = f.poller(false);
  f.cycle(&mut p, 0).await;
  for k in 1..=31u32 {
    f.demand.touch(f.guard.as_ref().unwrap(), SECOND, f.base + SECOND * k).unwrap();
    if k == 1 {
      s["tasks"].as_array_mut().unwrap().push(json!({"name":"member","status":"pending","goalId":"g1"}));
      f.sync_tasks(&s);
    }
    if k == 2 {
      s["tasks"].as_array_mut().unwrap().pop();
      f.sync_tasks(&s);
    }
    let c = f.cycle(&mut p, k.into()).await;
    assert_eq!(count(&c, GOALS), usize::from(k <= 2));
  }
  assert_eq!(count(&f.cycle(&mut p, 32).await, GOALS), 1);
}
#[tokio::test]
async fn e53_stale_cycle_and_rebuilt_project_read_tasks_again() {
  let mut s = state();
  let f = Fixture::new(&s);
  let mut p = f.poller(true);
  f.cycle(&mut p, 0).await;
  s["delayMs"] = json!({TASKS:100});
  s["tasks"][0]["name"] = json!("changed");
  f.sync_tasks(&s);
  let during = async {
    wait_for(|| count(&f.server.recorded_calls(), TASKS) == 2).await;
    f.write();
  };
  let (report, ()) = tokio::join!(f.read(&mut p, 1), during);
  assert_eq!(report.projects_read, 0);
  assert_eq!(f.snapshot().tasks[0].name.as_str(), "t1");
  assert_eq!(count(&f.cycle(&mut p, 2).await, TASKS), 1);
  assert_eq!(count(&f.cycle(&mut p, 3).await, TASKS), 0);
  let new = f.cwd.with_file_name("replacement");
  mirror(&new, &s);
  f.config_edit(|cfg| cfg["projects"][0]["cwd"] = json!(new));
  let c = f.cycle(&mut p, 4).await;
  assert_eq!((count(&c, TASKS), count(&c, GOALS)), (1, 1));
}
#[tokio::test]
async fn e51_forced_and_regular_reads_cross_same_failure_threshold() {
  for skip in [true, false] {
    let mut s = state();
    let f = Fixture::new(&s);
    f.config_edit(|cfg| {
      cfg["thresholds"]["connectionFailureCount"] = json!(3);
      cfg["thresholds"]["connectionDelaySeconds"] = json!(1);
    });
    let mut p = f.poller(skip).with_read_timeout(Duration::from_millis(200));
    f.cycle(&mut p, 0).await;
    tokio::time::sleep(SECOND).await;
    s["delayMs"] = json!({TASKS:800,QUESTIONS:800});
    f.save(&s);
    for k in 1..=3 {
      assert_eq!(f.read(&mut p, k).await.projects_failed, 1);
      let slot = f.store.slot("project").unwrap();
      assert_eq!(slot.consecutive_failures, k as u32);
      assert_eq!(
        slot.connection_state,
        Some(
          if k == 3 {
            takt_dash_backend::model::ConnectionState::Unresponsive
          } else {
            takt_dash_backend::model::ConnectionState::Delayed
          }
        )
      );
    }
  }
}
#[tokio::test]
async fn e50_real_full_read_deadline_and_stall_delay() {
  for stall in [false, true] {
    let mut s = state();
    let f = Fixture::new(&s);
    f.config_edit(|cfg| cfg["intervalSeconds"] = json!(3));
    let mut p = f.poller(true).with_read_timeout(Duration::from_millis(200)).with_stall_backoff_base(SECOND * 3);
    let (tx, rx) = tokio::sync::watch::channel(false);
    let (logs, _guard) = common::capture_logs();
    let control = async {
      wait_for(|| !cycle_times(&logs).is_empty()).await;
      s["tasks"][0]["name"] = json!("outside");
      if stall {
        s["delayMs"] = json!({QUESTIONS:800,TASKS:800});
      }
      f.save(&s);
      wait_for(|| cycle_times(&logs).len() >= 2).await;
      assert_eq!(f.snapshot().tasks[0].name.as_str(), "t1");
      s["delayMs"] = json!({});
      f.save(&s);
      wait_for(|| f.snapshot().tasks[0].name.as_str() == "outside").await;
      tx.send(true).unwrap();
    };
    tokio::join!(run_until_stopped(&mut p, rx), control);
    let t = cycle_times(&logs);
    let last = t.last().unwrap();
    let gap = last.0 - t[0].0;
    assert!(gap >= 2998);
    if stall {
      assert!(last.0 - t[1].1 >= 2998, "{t:?}");
    } else {
      // Allow for millisecond truncation and waking the executor.
      let preceding = t[t.len() - 2];
      assert!(gap <= 3000 + (preceding.1 - preceding.0) + 100, "{t:?}");
    }
  }
}
#[tokio::test]
async fn e57_cancelled_read_returns_its_permit() {
  let mut s = state();
  s["delayMs"] = json!({TASKS:10000,INQUIRIES:10000,PROPOSALS:10000,NOTICES:10000});
  let f = Fixture::new(&s);
  let permits = std::sync::Arc::new(tokio::sync::Semaphore::new(1));
  let mut p = f.poller(false).with_read_permits(f.server.url(), permits.clone());
  let (tx, rx) = tokio::sync::watch::channel(false);
  let control = async {
    wait_for(|| f.server.recorded_calls().iter().any(|c| c["name"] != GOALS)).await;
    assert_eq!(permits.available_permits(), 0);
    tx.send(true).unwrap();
  };
  tokio::time::timeout(SECOND * 6, async {
    tokio::join!(run_until_stopped(&mut p, rx), control);
  })
  .await
  .unwrap();
  assert_eq!(permits.available_permits(), 1);
}

#[tokio::test]
async fn e38_e49_stdio_always_reads_full_and_serially() {
  let mut s = state();
  let f = Fixture::new(&s);
  let trace = f.cwd.join("stdio.timeline");
  s["timeline"] = json!(trace);
  s["delayMs"] = json!({TASKS:50,INQUIRIES:50});
  f.save(&s);
  f.config_edit(|cfg| {
    cfg["mcpServers"]["mock"] = json!({"command":"node","args":[common::mock_script(),"--state",f.state_path],"env":{}})
  });
  let mut p = f.poller(true);
  for k in 0..3 {
    let before = timeline(&trace).len();
    assert_eq!(f.read(&mut p, k).await.projects_read, 1);
    let log = timeline(&trace);
    let events = &log[before..];
    assert_eq!(count(events, GOALS), 2);
    assert_eq!(count(events, TASKS), 2);
    let mut active = 0;
    for e in events {
      if e["phase"] == "start" {
        active += 1
      } else {
        active -= 1
      }
      assert!((0..=1).contains(&active));
    }
    assert_eq!(active, 0);
  }
  p.shutdown().await;
}

#[tokio::test]
async fn e55_gh_probes_only_changed_or_newly_waiting_goal() {
  use std::os::unix::fs::PermissionsExt;
  let mut state = state();
  state["goals"] = json!([goal("g1"), goal("g2"), goal("g3")]);
  for (index, goal) in state["goals"].as_array_mut().unwrap().iter_mut().enumerate() {
    if index < 2 {
      goal["status"] = json!("awaiting_merge");
    }
    goal["pullRequest"] = json!({"number":index + 1, "url":format!("https://example.test/pr/{}", index + 1)});
  }
  let fixture = Fixture::new(&state);
  let gh = fixture.cwd.join("gh");
  fs::write(&gh, "#!/bin/bash\nset -euo pipefail\necho \"$*\" >> gh.calls\necho '{\"state\":\"OPEN\"}'\n").unwrap();
  fs::set_permissions(&gh, fs::Permissions::from_mode(0o755)).unwrap();
  let mut poller = fixture.poller(true).with_gh_program(gh);
  fixture.cycle(&mut poller, 0).await;
  let probes = fixture.cwd.join("gh.calls");
  let first = fs::read_to_string(&probes).unwrap();
  assert_eq!(first.lines().count(), 2);
  state["goals"][1]["objective"] = json!("updated");
  state["goals"][2]["status"] = json!("awaiting_merge");
  for index in [1, 2] {
    let goal = &state["goals"][index];
    replace(&goal_file(&fixture.cwd, goal["id"].as_str().unwrap()), goal.to_string());
  }
  fixture.save(&state);
  fixture.cycle(&mut poller, 1).await;
  let all = fs::read_to_string(&probes).unwrap();
  let numbers: std::collections::BTreeSet<_> =
    all.strip_prefix(&first).unwrap().lines().map(|line| line.split_whitespace().nth(2).unwrap()).collect();
  assert_eq!(numbers, ["2", "3"].into_iter().collect());
}
