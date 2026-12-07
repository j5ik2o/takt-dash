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

  pub async fn read(&self, poller: &mut Poller, k: u64) -> CycleReport {
    let now = self.base + Duration::from_secs(k);
    poller.read_cycle_once_on(chrono::Utc::now(), now).await.unwrap()
  }

  pub async fn cycle(&self, poller: &mut Poller, k: u64) -> Vec<Value> {
    let before = self.server.recorded_calls().len();
    let report = self.read(poller, k).await;
    assert_eq!((report.projects_read, report.projects_failed), (1, 0), "cycle {k}");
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
  let fixture = Fixture::new(&state());
  let mut poller = fixture.poller(false);
  let (logs, _guard) = common::capture_logs();
  for k in 0..32u32 {
    fixture.demand.touch(fixture.guard.as_ref().unwrap(), SECOND, fixture.base + SECOND * k).unwrap();
    let calls = fixture.cycle(&mut poller, k.into()).await;
    assert_eq!(count(&calls, GOALS), usize::from(k % 30 == 0), "cycle {k}");
    if k == 1 {
      assert_cycle_counter(&logs, "fast_projects", 1);
    }
    for tool in [TASKS, INQUIRIES, QUESTIONS, PROPOSALS] {
      assert_eq!(count(&calls, tool), 1, "{tool} at {k}");
    }
    assert_eq!(count(&calls, NOTICES), usize::from(k % 30 == 0));
  }
}
#[tokio::test]
async fn e34_expired_demand_returns_to_full() {
  let fixture = Fixture::new(&state());
  let mut poller = fixture.poller(false);
  for (k, expected) in [(0, 1), (14, 0), (15, 1), (16, 1)] {
    assert_eq!(count(&fixture.cycle(&mut poller, k).await, GOALS), expected);
  }
}
#[tokio::test]
async fn e35_fast_preserves_goals_and_detects_standalone_task() {
  let mut state = state();
  state["goals"][0]["status"] = json!("awaiting_merge");
  let mut notification = notice("n1");
  notification["kind"] = json!("awaiting_merge");
  state["notifications"] = json!({"g1":[notification]});
  let fixture = Fixture::new(&state);
  let mut poller = fixture.poller(false);
  fixture.cycle(&mut poller, 0).await;
  let old = fixture.snapshot();
  assert!(old.goals[0].awaiting_merge_at.is_some());
  state["tasks"][0]["status"] = json!("failed");
  fixture.sync_tasks(&state);
  let report = fixture.read(&mut poller, 1).await;
  assert_eq!(report.events_recorded, 1);
  assert_eq!(fixture.activity.recent_events(1).unwrap()[0].kind, takt_dash_backend::model::EventKind::TaskFailed);
  let snap = fixture.snapshot();
  assert_eq!(snap.goals, old.goals);
  assert_eq!(snap.notifications, old.notifications);
  assert_eq!(snap.tasks[0].status, TaskStatus::Failed);
  assert_eq!(count(&fixture.server.recorded_calls(), GOALS), 1);
}
#[tokio::test]
async fn e36_discard_full_read_after_concurrent_write() {
  let mut state = state();
  let fixture = Fixture::new(&state);
  let mut poller = fixture.poller(false);
  fixture.cycle(&mut poller, 0).await;
  fixture.write();
  state["holdPage"] = json!({"name":GOALS,"offset":0});
  fixture.save(&state);
  let stale = fixture.read(&mut poller, 1);
  let write = async {
    wait_for(|| count(&fixture.server.recorded_calls(), GOALS) == 2).await;
    fixture.write();
    state.as_object_mut().unwrap().remove("holdPage");
    fixture.save(&state);
  };
  let (report, ()) = tokio::join!(stale, write);
  assert_eq!(report.projects_read, 0);
  assert_eq!(count(&fixture.cycle(&mut poller, 2).await, GOALS), 1);
  assert_eq!(count(&fixture.cycle(&mut poller, 3).await, GOALS), 0);
}
#[tokio::test]
async fn e37_notification_counts_are_committed_on_success() {
  let mut state = state();
  state["goals"] = json!([goal("g1"), goal("g2")]);
  state["listNotificationCount"] = json!(true);
  state["notifications"] = json!({"g1":[notice("n1")]});
  let mut fixture = Fixture::new(&state);
  fixture.guard.take();
  let mut poller = fixture.poller(false);
  assert_eq!(count(&fixture.cycle(&mut poller, 0).await, NOTICES), 2);
  assert_eq!(count(&fixture.cycle(&mut poller, 1).await, NOTICES), 0);
  state["notifications"]["g1"].as_array_mut().unwrap().push(notice("n2"));
  state["isError"] = json!(["takt_get_goal:g1"]);
  fixture.save(&state);
  for k in [2, 3] {
    let calls = fixture.cycle(&mut poller, k).await;
    let calls: Vec<_> = calls.iter().filter(|call| call["name"] == NOTICES).collect();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0]["arguments"]["goalId"], "g1");
    assert_eq!(fixture.snapshot().notifications.len(), if k == 2 { 1 } else { 2 });
    state["isError"] = json!([]);
    fixture.save(&state);
  }
  assert_eq!(count(&fixture.cycle(&mut poller, 4).await, NOTICES), 0);
  state["listNotificationCount"] = json!(false);
  fixture.save(&state);
  for k in [5, 6] {
    assert_eq!(count(&fixture.cycle(&mut poller, k).await, NOTICES), 2);
  }
}
fn timeline(path: &Path) -> Vec<Value> {
  let log = fs::read_to_string(path).unwrap_or_default();
  let complete = log.rsplit_once('\n').map_or("", |(complete, _)| complete);
  complete.lines().map(|line| serde_json::from_str(line).unwrap()).collect()
}
fn add_short_project(fixture: &Fixture, state: &mut Value) {
  let a = fixture.cwd.with_file_name("short");
  let empty = json!({"goals":[],"tasks":[]});
  mirror(&a, &empty);
  state["byCwd"] = json!({a.to_str().unwrap():empty});
  fixture.config_edit(|cfg| {
    let mut project = cfg["projects"][0].clone();
    project["name"] = json!("short");
    project["cwd"] = json!(a);
    cfg["projects"].as_array_mut().unwrap().push(project);
  });
}

#[tokio::test]
async fn e38_endpoint_permits_bound_overlapping_http_calls() {
  for projects in [1, 2] {
    let mut state = state();
    let fixture = Fixture::new(&state);
    let trace = fixture.cwd.join("timeline");
    state["timeline"] = json!(trace);
    let primary = json!(fixture.cwd);
    let short = json!(fixture.cwd.with_file_name("short"));
    if projects == 2 {
      add_short_project(&fixture, &mut state);
      state["holdPages"] = json!([
        {"name":GOALS,"offset":0}, {"name":TASKS,"offset":0}, {"name":INQUIRIES,"offset":0}
      ]);
    }
    fixture.save(&state);
    let mut poller = fixture.poller(false);
    let release = async {
      if projects == 2 {
        // Keep the primary project's goal read outstanding until the short project
        // finishes its HTTP calls and both endpoint permits can serve the primary project.
        wait_for(|| {
          let events = timeline(&trace);
          [GOALS, TASKS, INQUIRIES, PROPOSALS].iter().all(|name| {
            events.iter().any(|event| event["cwd"] == short && event["name"] == *name && event["phase"] == "end")
          })
        })
        .await;
        state["holdPages"].as_array_mut().unwrap().retain(|page| page["name"] != GOALS);
        fixture.save(&state);
        // Either request may reach the mock first. Hold both until both have started.
        wait_for(|| {
          let events = timeline(&trace);
          [TASKS, INQUIRIES].iter().all(|name| {
            events.iter().any(|event| event["cwd"] == primary && event["name"] == *name && event["phase"] == "start")
          })
        })
        .await;
        state.as_object_mut().unwrap().remove("holdPages");
        fixture.save(&state);
      }
    };
    let (report, ()) = tokio::join!(fixture.read(&mut poller, 0), release);
    assert_eq!(report.projects_read, projects);
    // The client can finish reading the last body before the server logs its close.
    wait_for(|| {
      let events = timeline(&trace);
      events.iter().filter(|event| event["phase"] == "start").count() * 2 == events.len()
    })
    .await;
    let mut active = 0;
    let mut tasks = false;
    let mut inquiries = false;
    let mut overlap = false;
    let events = timeline(&trace);
    if projects == 2 {
      let short_end = events.iter().rposition(|e| e["cwd"] == short && e["phase"] == "end").unwrap();
      let first_inquiry =
        events.iter().position(|e| e["cwd"] == primary && e["name"] == INQUIRIES && e["phase"] == "start").unwrap();
      assert!(short_end < first_inquiry, "{events:?}");
    }
    for event in events {
      let start = event["phase"] == "start";
      if start {
        active += 1
      } else {
        active -= 1
      }
      assert!((0..=projects as isize).contains(&active), "{projects} projects, {active} active after {event}");
      if event["cwd"] == primary {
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
  let mut state = state();
  state["goals"] = json!([goal("g1"), goal("g2")]);
  state["goalQuestions"] = json!({"g2":[question()]});
  let fixture = Fixture::new(&state);
  add_short_project(&fixture, &mut state);
  fixture.save(&state);
  fs::remove_file(fixture.tasks()).unwrap();
  let mut poller = fixture.poller(false).with_read_timeout(Duration::from_millis(200));
  assert_eq!(fixture.read(&mut poller, 0).await.projects_read, 2);
  let trace = fixture.cwd.join("budget.timeline");
  state["timeline"] = json!(trace);
  state["delayMs"] = json!({QUESTIONS:800,TASKS:50});
  state["goalQuestions"] = json!({});
  let mut standalone = question();
  standalone["id"] = json!("s1");
  state["standaloneInquiries"] = json!([standalone]);
  state["tasks"] = json!((0..1001).map(|i| json!({"name":format!("t{i}"),"status":"pending"})).collect::<Vec<_>>());
  fixture.save(&state);
  let (logs, _guard) = common::capture_logs();
  let before = fixture.server.recorded_calls().len();
  let report = fixture.read(&mut poller, 1).await;
  assert_eq!((report.projects_read, report.projects_failed), (2, 0));
  let calls = fixture.server.recorded_calls().split_off(before);
  // Two permits let task pages continue while the first question is outstanding.
  // Compare receipt and cancellation in the order recorded by this one HTTP mock.
  let events: Vec<_> = timeline(&trace).into_iter().filter(|e| e["cwd"] == json!(fixture.cwd)).collect();
  let starts: Vec<_> = events.iter().filter(|e| e["phase"] == "start").cloned().collect();
  assert_eq!(count(&starts, TASKS), 21);
  assert_eq!(count(&starts, QUESTIONS), 1);
  let cutoff =
    events.iter().position(|e| e["phase"] == "cancel" && e["name"] == QUESTIONS && e["goalId"] == "g1").unwrap();
  let mut later = events[cutoff + 1..].iter().filter(|e| e["phase"] == "start").peekable();
  assert!(later.peek().is_some(), "expected task pages after the cancelled question");
  assert!(later.all(|e| e["name"] == TASKS && e["offset"].as_u64().unwrap() > 0));
  assert_eq!(fixture.snapshot().tasks.len(), 1001);
  let snapshot = fixture.snapshot();
  let ids: std::collections::BTreeSet<_> = snapshot.inquiries.iter().map(|q| q.inquiry_id.as_str()).collect();
  assert_eq!(ids, ["q1", "s1"].into_iter().collect());
  let log = logs.contents();
  let line = log.lines().find(|l| l.contains("cycle_ms=")).unwrap();
  assert_eq!(field(line, "tool_calls"), calls.len());
  assert!(field(line, "tool_skipped") > 0);
}

#[tokio::test]
async fn e39_aux_waiting_for_permit_is_not_sent_after_timeout() {
  let mut state = state();
  // Each independent auxiliary branch will time out if it reaches the mock.
  state["delayMs"] = json!({INQUIRIES:800, QUESTIONS:800, PROPOSALS:800, NOTICES:800});
  let fixture = Fixture::new(&state);
  fs::remove_file(fixture.tasks()).unwrap();
  let permits = std::sync::Arc::new(tokio::sync::Semaphore::new(1));
  let mut poller = fixture
    .poller(false)
    .with_read_timeout(Duration::from_millis(200))
    .with_read_permits(fixture.server.url(), permits.clone());
  let (logs, _guard) = common::capture_logs();
  let is_aux = |call: &Value| [INQUIRIES, QUESTIONS, PROPOSALS, NOTICES].iter().any(|name| call["name"] == *name);
  let occupied = async {
    wait_for(|| fixture.server.recorded_calls().iter().any(is_aux)).await;
    assert_eq!(permits.available_permits(), 0);
  };
  let (calls, ()) = tokio::join!(fixture.cycle(&mut poller, 0), occupied);
  assert_eq!(calls.iter().filter(|call| is_aux(call)).count(), 1);
  assert_eq!(count(&calls, TASKS), 1);
  assert_cycle_counter(&logs, "tool_timeouts", 1);
  assert_cycle_counter(&logs, "tool_calls", calls.len());
  let text = logs.contents();
  let line = text.lines().rev().find(|line| line.contains("cycle_ms=")).unwrap();
  assert!(field(line, "tool_skipped") > 0);
}

#[tokio::test]
async fn e39_successful_task_retry_keeps_auxiliary_budget() {
  let mut state = running();
  state["runs"] = json!({"r1": {
    "runSlug":"r1", "status":"completed", "workflow":"development-core", "currentStep":"decoy",
    "startedAt":"2026-11-13T07:00:00Z", "lastLogAt":"2026-11-13T07:30:00Z",
    "stepLogs":[{"step":"decoy","persona":"coder","status":"done","timestamp":"2026-11-13T07:30:00Z","iteration":1}],
    "reports":[{"filename":"decoy.md","sizeBytes":1}]
  }});
  state["delayFirstMs"] = json!({TASKS:800});
  let fixture = Fixture::new(&state);
  fs::remove_file(fixture.tasks()).unwrap();
  let mut poller = fixture.poller(false).with_read_timeout(Duration::from_millis(200));
  let (logs, _guard) = common::capture_logs();
  let calls = fixture.cycle(&mut poller, 0).await;
  assert_eq!(count(&calls, TASKS), 2);
  let retry = calls.iter().rposition(|call| call["name"] == TASKS).unwrap();
  // This run is discovered from the successful retry, after the core timeout.
  assert!(calls[retry + 1..].iter().any(|call| call["name"] == "takt_get_run" && call["arguments"]["runSlug"] == "r1"));
  assert_cycle_counter(&logs, "tool_timeouts", 1);
  assert_cycle_counter(&logs, "tool_skipped", 0);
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
  let mut state = state();
  state["goals"][0]["status"] = json!("awaiting_merge");
  state["tasks"][0] = json!({"name":"finish","goalId":"g1","mergeTask":true,"status":"running"});
  let fixture = Fixture::new(&state);
  let mut poller = fixture.poller(false);
  fixture.cycle(&mut poller, 0).await;
  state["goals"][0]["status"] = json!("completed");
  state["tasks"][0]["status"] = json!("completed");
  fixture.sync_tasks(&state);
  let (logs, _guard) = common::capture_logs();
  let calls = fixture.cycle(&mut poller, 1).await;
  assert_cycle_counter(&logs, "upgraded_projects", 1);
  assert_cycle_counter(&logs, "full_projects", 1);
  assert_cycle_counter(&logs, "fast_projects", 0);
  assert_eq!(count(&calls, GOALS), 1);
  assert_eq!(count(&calls, NOTICES), 1);
  assert_eq!(fixture.snapshot().goals[0].status, GoalStatus::Completed);
  assert_eq!(fixture.snapshot().tasks[0].status, TaskStatus::Completed);
  assert!(fixture
    .store
    .pending_decisions(chrono::Utc::now(), takt_dash_backend::model::PendingDecisionFilter::AwaitingMerge)
    .is_empty());
  assert!(fixture
    .activity
    .recent_events(20)
    .unwrap()
    .iter()
    .all(|event| event.kind != takt_dash_backend::model::EventKind::AwaitingMerge));
  assert_eq!(count(&fixture.cycle(&mut poller, 2).await, GOALS), 0);
}
#[tokio::test]
async fn e44_unchanged_key_skips_only_fast_reads() {
  let mut fixture = Fixture::new(&state());
  let mut poller = fixture.poller(true);
  fixture.cycle(&mut poller, 0).await;
  let tasks = fixture.snapshot().tasks;
  assert_eq!(count(&fixture.cycle(&mut poller, 1).await, TASKS), 0);
  assert_eq!(fixture.snapshot().tasks, tasks);
  fixture.guard.take();
  for k in [2, 3] {
    assert_eq!(count(&fixture.cycle(&mut poller, k).await, TASKS), 1);
  }
}
#[tokio::test]
async fn e45_ten_empty_claims_skip_by_content() {
  let fixture = Fixture::new(&state());
  let mut poller = fixture.poller(true);
  fixture.cycle(&mut poller, 0).await;
  let (logs, _guard) = common::capture_logs();
  let bytes = fs::read(fixture.tasks()).unwrap();
  for k in 1..=10 {
    replace(&fixture.tasks(), &bytes);
    assert_eq!(count(&fixture.cycle(&mut poller, k).await, TASKS), 0);
    assert_cycle_counter(&logs, "content_skipped", 1);
    assert_cycle_counter(&logs, "tasks_skipped", 1);
  }
}
#[tokio::test]
async fn e46_changed_rename_reads_once_even_before_settling() {
  let mut state = state();
  let fixture = Fixture::new(&state);
  let mut poller = fixture.poller(true).with_key_settle(Duration::from_secs(60));
  fixture.cycle(&mut poller, 0).await;
  state["tasks"][0]["name"] = json!("t2");
  fixture.sync_tasks(&state);
  assert_eq!(count(&fixture.cycle(&mut poller, 1).await, TASKS), 1);
  assert_eq!(fixture.snapshot().tasks[0].name.as_str(), "t2");
  assert_eq!(count(&fixture.cycle(&mut poller, 2).await, TASKS), 0);
}
#[tokio::test]
async fn e47_in_place_overwrite_with_restored_mtime() {
  let mut state = state();
  let fixture = Fixture::new(&state);
  let mut poller = fixture.poller(true);
  fixture.cycle(&mut poller, 0).await;
  let mtime = fs::metadata(fixture.tasks()).unwrap().modified().unwrap();
  state["tasks"][0]["name"] = json!("t2");
  fixture.save(&state);
  fs::write(fixture.tasks(), yaml(&state["tasks"])).unwrap();
  fs::File::options().write(true).open(fixture.tasks()).unwrap().set_modified(mtime).unwrap();
  assert_eq!(count(&fixture.cycle(&mut poller, 1).await, TASKS), 1);
  assert_eq!(fixture.snapshot().tasks[0].name.as_str(), "t2");
  assert_eq!(count(&fixture.cycle(&mut poller, 2).await, TASKS), 0);
}
#[tokio::test]
async fn e48_key_spans_all_pages() {
  for changed in [true, false] {
    let mut state = state();
    state["tasks"] = json!((0..51).map(|i| json!({"name":format!("t{i}"),"status":"pending"})).collect::<Vec<_>>());
    state["holdPage"] = json!({"name":TASKS,"offset":50});
    let fixture = Fixture::new(&state);
    let mut poller = fixture.poller(true);
    let write = async {
      wait_for(|| count(&fixture.server.recorded_calls(), TASKS) == 2).await;
      if changed {
        state["tasks"][50]["name"] = json!("new");
      }
      state.as_object_mut().unwrap().remove("holdPage");
      fixture.sync_tasks(&state);
    };
    let (calls, ()) = tokio::join!(fixture.cycle(&mut poller, 0), write);
    assert_eq!(count(&calls, TASKS), 2);
    assert_eq!(fixture.snapshot().tasks[50].name.as_str(), if changed { "new" } else { "t50" });
    assert_eq!(count(&fixture.cycle(&mut poller, 1).await, TASKS), if changed { 2 } else { 0 });
  }
}
#[tokio::test]
async fn e49_unusable_local_copy_always_reads_full() {
  for why in ["name", "status", "order", "goals", "missing", "symlink", "directory"] {
    let mut state = state();
    state["tasks"].as_array_mut().unwrap().push(json!({"name":"t2","status":"completed"}));
    let fixture = Fixture::new(&state);
    let path = fixture.tasks();
    match why {
      | "name" => state["tasks"][0]["name"] = json!("other"),
      | "status" => state["tasks"][0]["status"] = json!("failed"),
      | "order" => state["tasks"].as_array_mut().unwrap().reverse(),
      | "goals" => state["goals"] = json!([]),
      | "missing" => fs::remove_file(&path).unwrap(),
      | "directory" => {
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
      },
      | "symlink" => {
        let target = fixture.cwd.join("copy");
        fs::rename(&path, &target).unwrap();
        std::os::unix::fs::symlink(target, path).unwrap();
      },
      | _ => unreachable!(),
    }
    fixture.save(&state);
    let mut poller = fixture.poller(true);
    let (logs, _guard) = common::capture_logs();
    for k in 0..3 {
      let calls = fixture.cycle(&mut poller, k).await;
      assert_eq!((count(&calls, GOALS), count(&calls, TASKS)), (1, 1), "{why}");
      if matches!(why, "name" | "order" | "status" | "goals") {
        assert_cycle_counter(&logs, "local_mismatch", 1);
      }
    }
  }
}
#[tokio::test]
async fn e50_external_change_appears_at_full_deadline() {
  let mut state = state();
  let fixture = Fixture::new(&state);
  let mut poller = fixture.poller(true);
  fixture.cycle(&mut poller, 0).await;
  state["tasks"][0]["name"] = json!("outside");
  fixture.save(&state);
  for k in 1..=30u32 {
    fixture.demand.touch(fixture.guard.as_ref().unwrap(), SECOND, fixture.base + SECOND * k).unwrap();
    let calls = fixture.cycle(&mut poller, k.into()).await;
    assert_eq!(count(&calls, TASKS), usize::from(k == 30));
    assert_eq!(fixture.snapshot().tasks[0].name.as_str(), if k == 30 { "outside" } else { "t1" });
  }
}
#[tokio::test]
async fn e51_aux_timeout_forces_tasks_and_preserves_failure_baseline() {
  let mut state = state();
  state["goalQuestions"] = json!({"g1":[question()]});
  let fixture = Fixture::new(&state);
  let mut poller = fixture.poller(true).with_read_timeout(Duration::from_millis(200));
  fixture.cycle(&mut poller, 0).await;
  state["delayMs"] = json!({QUESTIONS:600});
  state["goalQuestions"] = json!({});
  fixture.save(&state);
  let (logs, _guard) = common::capture_logs();
  let calls = fixture.cycle(&mut poller, 1).await;
  assert_eq!(count(&calls, TASKS), 1);
  assert_cycle_counter(&logs, "forced_tasks", 1);
  let old = fixture.snapshot();
  assert_eq!(old.inquiries.len(), 1);
  let at = fixture.store.slot("project").unwrap().last_read_at;
  state["delayMs"][TASKS] = json!(600);
  fixture.save(&state);
  let before = fixture.server.recorded_calls().len();
  assert_eq!(fixture.read(&mut poller, 2).await.projects_failed, 1);
  let calls = fixture.server.recorded_calls();
  assert_eq!(count(&calls[before..], TASKS), 2);
  let slot = fixture.store.slot("project").unwrap();
  assert_eq!(slot.last_read_at, at);
  assert_eq!(slot.snapshot.unwrap().tasks, old.tasks);
  assert_eq!(slot.consecutive_failures, 1);
}
fn running() -> Value {
  let mut state = state();
  state["tasks"] = json!([{"name":"task-r1","status":"running","runSlug":"r1","startedAt":"2026-11-13T08:00:00Z"}]);
  state["workflows"] = json!({"development-core":["plan","implement"]});
  state
}
fn meta(fixture: &Fixture, step: &str) {
  common::RunFixture::new(&fixture.cwd)
    .write_meta("r1", &common::running_meta(step, 1, "development-core", "2026-11-13T09:00:00Z"));
}
fn run_fixture() -> Fixture {
  let fixture = Fixture::new(&running());
  meta(&fixture, "plan");
  common::RunFixture::new(&fixture.cwd).append_records("r1", &[common::workflow_start_record("development-core")]);
  fixture
}
#[tokio::test]
async fn e52_skipped_task_uses_current_local_run_step() {
  let fixture = run_fixture();
  let mut poller = fixture.poller(true);
  fixture.cycle(&mut poller, 0).await;
  meta(&fixture, "implement");
  assert_eq!(count(&fixture.cycle(&mut poller, 1).await, TASKS), 0);
  assert_eq!(fixture.snapshot().tasks[0].current_step.as_deref(), Some("implement"));
}
#[tokio::test]
async fn e53_failed_event_record_does_not_commit_key() {
  let mut state = state();
  let fixture = Fixture::new(&state);
  let mut poller = fixture.poller(true);
  fixture.cycle(&mut poller, 0).await;
  let db = rusqlite::Connection::open(&fixture.db).unwrap();
  db.execute_batch("CREATE TRIGGER reject_events BEFORE INSERT ON events BEGIN SELECT RAISE(ABORT,'test'); END;")
    .unwrap();
  state["tasks"][0]["status"] = json!("failed");
  fixture.sync_tasks(&state);
  assert!(poller.read_cycle_once_on(chrono::Utc::now(), fixture.base + SECOND).await.is_err());
  assert_eq!(fixture.snapshot().tasks[0].status, TaskStatus::Pending);
  db.execute_batch("DROP TRIGGER reject_events").unwrap();
  assert_eq!(count(&fixture.cycle(&mut poller, 2).await, TASKS), 1);
  assert_eq!(fixture.snapshot().tasks[0].status, TaskStatus::Failed);
  assert_eq!(count(&fixture.cycle(&mut poller, 3).await, TASKS), 0);
}
#[tokio::test]
async fn e55_goal_changes_promote_without_postponing_task_deadline() {
  let mut state = state();
  let fixture = Fixture::new(&state);
  let mut poller = fixture.poller(true).with_key_settle(SECOND * 60);
  fixture.cycle(&mut poller, 0).await;
  state["goals"][0]["objective"] = json!("updated");
  replace(&goal_file(&fixture.cwd, "g1"), state["goals"][0].to_string());
  fixture.save(&state);
  let (logs, _guard) = common::capture_logs();
  let calls = fixture.cycle(&mut poller, 1).await;
  assert_cycle_counter(&logs, "goals_upgraded", 1);
  assert_cycle_counter(&logs, "upgraded_projects", 1);
  assert_cycle_counter(&logs, "full_projects", 1);
  assert_cycle_counter(&logs, "fast_projects", 0);
  assert_eq!((count(&calls, GOALS), count(&calls, TASKS), count(&calls, NOTICES)), (1, 0, 1));
  assert_eq!(fixture.snapshot().goals[0].objective.text.as_str(), "updated");
  assert_eq!(count(&fixture.cycle(&mut poller, 2).await, GOALS), 0);
  state["goals"].as_array_mut().unwrap().push(goal("g2"));
  state["goalQuestions"] = json!({"g2":[question()]});
  let file = goal_file(&fixture.cwd, "g2");
  fs::create_dir_all(file.parent().unwrap()).unwrap();
  replace(&file, "{}");
  fixture.save(&state);
  let calls = fixture.cycle(&mut poller, 3).await;
  assert_eq!(count(&calls, TASKS), 0);
  assert!(calls.iter().any(|call| call["name"] == QUESTIONS && call["arguments"]["goalId"] == "g2"));
  assert_eq!(fixture.snapshot().inquiries.len(), 1);
  for k in 4..=30u32 {
    fixture.demand.touch(fixture.guard.as_ref().unwrap(), SECOND, fixture.base + SECOND * k).unwrap();
    let calls = fixture.cycle(&mut poller, k.into()).await;
    assert_eq!(count(&calls, TASKS), usize::from(k == 30));
  }
}
#[tokio::test]
async fn e56_workflow_cache_lasts_until_next_full_read() {
  let fixture = run_fixture();
  let mut poller = fixture.poller(true);
  for (k, wanted) in [(0, 1), (1, 0), (2, 1)] {
    if k == 2 {
      fixture.write();
    }
    assert_eq!(count(&fixture.cycle(&mut poller, k).await, "takt_get_workflow"), wanted);
  }
}
#[tokio::test]
async fn e58_failed_promotion_retries_both_change_sources() {
  for goal_key in [true, false] {
    for timeout in [false, true] {
      let mut state = state();
      let fixture = Fixture::new(&state);
      let mut poller = fixture.poller(true).with_read_timeout(Duration::from_millis(200));
      fixture.cycle(&mut poller, 0).await;
      state["goals"][0]["objective"] = json!("changed");
      if goal_key {
        replace(&goal_file(&fixture.cwd, "g1"), state["goals"][0].to_string());
      } else {
        state["tasks"][0]["goalId"] = json!("g1");
        state["tasks"][0]["status"] = json!("failed");
        fixture.sync_tasks(&state);
      }
      if timeout {
        state["delayMs"] = json!({GOALS:600});
      } else {
        state["isError"] = json!([GOALS]);
      }
      fixture.save(&state);
      assert_eq!(fixture.read(&mut poller, 1).await.projects_failed, 1);
      assert_ne!(fixture.snapshot().goals[0].objective.text.as_str(), "changed");
      state["delayMs"] = json!({});
      state["isError"] = json!([]);
      fixture.save(&state);
      let (logs, _guard) = common::capture_logs();
      assert_eq!(count(&fixture.cycle(&mut poller, 2).await, GOALS), 1);
      assert_cycle_counter(&logs, "upgraded_projects", 1);
      assert_cycle_counter(&logs, "goals_upgraded", usize::from(goal_key));
      assert_eq!(fixture.snapshot().goals[0].objective.text.as_str(), "changed");
      assert_eq!(count(&fixture.cycle(&mut poller, 3).await, GOALS), 0);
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
  let mut state = state();
  state["delayMs"] = json!({TASKS:800});
  let fixture = Fixture::new(&state);
  let mut poller = fixture.poller(false).with_read_timeout(Duration::from_millis(200)).with_stall_backoff_base(SECOND);
  let (logs, _guard) = common::capture_logs();
  let (tx, rx) = tokio::sync::watch::channel(false);
  let control = async {
    wait_for(|| cycle_times(&logs).len() == 1).await;
    let _live = fixture
      .demand
      .acquire(
        takt_dash_backend::refresh::ScreenId::try_from("0123456789abcdef0123456789abcdef").unwrap(),
        takt_dash_backend::refresh::Attempt::try_from(2).unwrap(),
        SECOND,
        Instant::now(),
      )
      .unwrap();
    wait_for(|| cycle_times(&logs).len() == 2).await;
    state["delayMs"] = json!({});
    fixture.save(&state);
    wait_for(|| cycle_times(&logs).len() == 4).await;
    tx.send(true).unwrap();
  };
  tokio::join!(run_until_stopped(&mut poller, rx), control);
  let t = cycle_times(&logs);
  // Millisecond fields truncate the start and end separately.
  assert!(t[1].0 - t[0].1 >= 998, "{t:?}");
  assert!(t[2].0 - t[1].1 >= 1998, "{t:?}");
  assert!((998..1900).contains(&(t[3].0 - t[2].0)), "{t:?}");
}
#[tokio::test]
async fn e57_stop_interrupts_stall_wait() {
  let mut state = state();
  state["delayMs"] = json!({TASKS:800});
  let fixture = Fixture::new(&state);
  let mut poller =
    fixture.poller(false).with_read_timeout(Duration::from_millis(200)).with_stall_backoff_base(SECOND * 8);
  let (logs, _guard) = common::capture_logs();
  let (tx, rx) = tokio::sync::watch::channel(false);
  let control = async {
    wait_for(|| !cycle_times(&logs).is_empty()).await;
    tx.send(true).unwrap();
    Instant::now()
  };
  let ((), sent) = tokio::join!(run_until_stopped(&mut poller, rx), control);
  assert!(sent.elapsed() < SECOND * 2);
  assert_eq!(cycle_times(&logs).len(), 1);
  assert!(logs.contents().contains("stall_wait_ms=8000"));
}
#[tokio::test]
async fn e55_unsettled_equal_stat_compares_goal_bytes() {
  let mut state = state();
  let fixture = Fixture::new(&state);
  // Model a coarse filesystem. Equal keys with different bytes cannot reliably be
  // produced by restoring mtime alone, since the kernel updates ctime.
  let mut poller =
    fixture.poller(true).with_key_settle(Duration::from_secs(100 * 365 * 86400)).with_file_key(|_| (1, 2, 32, 3, 4));
  fixture.cycle(&mut poller, 0).await;
  assert_eq!(count(&fixture.cycle(&mut poller, 1).await, GOALS), 0);
  let file = goal_file(&fixture.cwd, "g1");
  let bytes = fs::read_to_string(&file).unwrap();
  state["goals"][0]["executionStatus"] = json!("paused");
  fs::write(&file, bytes.replace("active", "paused")).unwrap();
  fixture.save(&state);
  assert_eq!(count(&fixture.cycle(&mut poller, 2).await, GOALS), 1);
}
#[tokio::test]
async fn e55_degraded_notification_invalidates_goal_key() {
  let mut state = state();
  let fixture = Fixture::new(&state);
  let mut poller = fixture.poller(true);
  fixture.cycle(&mut poller, 0).await;
  state["isError"] = json!(["takt_get_goal:g1"]);
  state["notifications"] = json!({"g1":[notice("n1")]});
  fixture.save(&state);
  replace(&goal_file(&fixture.cwd, "g1"), state["notifications"]["g1"].to_string());
  assert_eq!(count(&fixture.cycle(&mut poller, 1).await, GOALS), 1);
  state["isError"] = json!([]);
  fixture.save(&state);
  let calls = fixture.cycle(&mut poller, 2).await;
  assert_eq!((count(&calls, GOALS), count(&calls, NOTICES)), (1, 1));
  assert_eq!(fixture.snapshot().notifications.len(), 1);
  assert_eq!(count(&fixture.cycle(&mut poller, 3).await, GOALS), 0);
}

fn fake_gh(fixture: &Fixture, state: &str) -> std::path::PathBuf {
  use std::os::unix::fs::PermissionsExt;
  let program = fixture.cwd.join("gh");
  let response = json!({"state": state});
  fs::write(
    &program,
    format!("#!/bin/bash\nset -euo pipefail\nif [ \"${{1:-}}\" = \"api\" ]; then exit 1; fi\necho \"$*\" >> gh.calls\necho '{response}'\n"),
  )
  .unwrap();
  fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
  program
}

#[tokio::test]
async fn e35_e43_e55_gh_and_manager_observe_only_adopted_full_reads() {
  for goal_key in [false, true] {
    let mut state = state();
    let mut waiting = goal("g2");
    waiting["status"] = json!("awaiting_merge");
    waiting["pullRequest"] = json!({"number":13,"url":"https://example.test/pr/13"});
    state["goals"].as_array_mut().unwrap().push(waiting);
    state["goals"][0]["pullRequest"] = json!({"number":12,"url":"https://example.test/pr/12"});
    let fixture = Fixture::new(&state);
    let gh = fake_gh(&fixture, "CLOSED");
    let manager = fixture.cwd.join("manager.jsonl");
    fixture.config_edit(|cfg| {
      cfg["autoTerminateClosedGoals"] = json!(true);
      cfg["mcpServers"]["manager"] = json!({
        "command": "node",
        "args": [common::mock_script(), "--state", fixture.state_path, "--calls", manager],
        "env": {}, "manager": true
      });
    });
    let mut poller = fixture.poller(goal_key).with_gh_program(gh);
    let probes = || fs::read_to_string(fixture.cwd.join("gh.calls")).unwrap_or_default().lines().count();
    fixture.cycle(&mut poller, 0).await;
    assert_eq!(probes(), 1);
    assert_eq!(count(&fixture.cycle(&mut poller, 1).await, GOALS), 0);
    assert_eq!(probes(), 1);
    assert!(timeline(&manager).is_empty());
    // g1 newly enters merge wait, so either upgrade must probe it before asking the manager.
    state["goals"][0]["status"] = json!("awaiting_merge");
    state["goals"][0]["executionStatus"] = json!("aborted");
    if goal_key {
      replace(&goal_file(&fixture.cwd, "g1"), state["goals"][0].to_string());
    } else {
      state["tasks"][0]["goalId"] = json!("g1");
      state["tasks"][0]["status"] = json!("completed");
      fixture.sync_tasks(&state);
    }
    state["isError"] = json!(["takt_finish_goal"]);
    fixture.save(&state);
    let calls = fixture.cycle(&mut poller, 2).await;
    assert_eq!(count(&calls, GOALS), 1);
    assert!(probes() > 1);
    assert_eq!(count(&timeline(&manager), "takt_finish_goal"), 1);
    state["isError"] = json!([]);
    fixture.save(&state);
    let after_upgrade = probes();
    assert_eq!(count(&fixture.cycle(&mut poller, 3).await, GOALS), 0);
    assert_eq!(probes(), after_upgrade);
    assert_eq!(count(&timeline(&manager), "takt_finish_goal"), 1);
    // Both waiting goals are due for a probe. A concurrent write discards this full read.
    state["holdPage"] = json!({"name":GOALS,"offset":0});
    fixture.save(&state);
    let before = count(&fixture.server.recorded_calls(), GOALS);
    let invalidate = async {
      wait_for(|| count(&fixture.server.recorded_calls(), GOALS) > before).await;
      fixture.write();
      state.as_object_mut().unwrap().remove("holdPage");
      fixture.save(&state);
    };
    let (stale, ()) = tokio::join!(fixture.read(&mut poller, 32), invalidate);
    assert_eq!(stale.projects_read, 0);
    assert_eq!(probes(), after_upgrade);
    assert_eq!(count(&timeline(&manager), "takt_finish_goal"), 1);
    assert_eq!(count(&fixture.cycle(&mut poller, 33).await, GOALS), 1);
    assert_eq!(probes(), after_upgrade + 2);
    assert_eq!(count(&timeline(&manager), "takt_finish_goal"), 2);
    poller.shutdown().await;
  }
}
#[tokio::test]
async fn e35_keyless_goals_probe_at_most_once_per_interval() {
  let mut state = state();
  state["goals"][0]["status"] = json!("awaiting_merge");
  state["goals"][0]["pullRequest"] = json!({"number":12,"url":"https://example.test/pr/12"});
  let fixture = Fixture::new(&state);
  fs::remove_file(fixture.tasks()).unwrap();
  let gh = fake_gh(&fixture, "OPEN");
  let mut poller = fixture.poller(false).with_gh_program(gh);
  for k in 0..=30u32 {
    fixture.demand.touch(fixture.guard.as_ref().unwrap(), SECOND, fixture.base + SECOND * k).unwrap();
    let calls = fixture.cycle(&mut poller, k.into()).await;
    assert_eq!(count(&calls, GOALS), 1);
    assert_eq!(fs::read_to_string(fixture.cwd.join("gh.calls")).unwrap().lines().count(), if k < 30 { 1 } else { 2 });
  }
}
#[tokio::test]
async fn e43_goal_task_membership_promotes_and_resets_deadline() {
  let mut state = state();
  let fixture = Fixture::new(&state);
  let mut poller = fixture.poller(false);
  fixture.cycle(&mut poller, 0).await;
  for k in 1..=31u32 {
    fixture.demand.touch(fixture.guard.as_ref().unwrap(), SECOND, fixture.base + SECOND * k).unwrap();
    if k == 1 {
      state["tasks"].as_array_mut().unwrap().push(json!({"name":"member","status":"pending","goalId":"g1"}));
      fixture.sync_tasks(&state);
    }
    if k == 2 {
      state["tasks"].as_array_mut().unwrap().pop();
      fixture.sync_tasks(&state);
    }
    let calls = fixture.cycle(&mut poller, k.into()).await;
    assert_eq!(count(&calls, GOALS), usize::from(k <= 2));
  }
  assert_eq!(count(&fixture.cycle(&mut poller, 32).await, GOALS), 1);

  // Publish a new goal while the fast task read is in flight. The preflight
  // goal-directory check has already passed against the old set of IDs.
  state["holdPage"] = json!({"name":TASKS,"offset":0});
  state["tasks"].as_array_mut().unwrap().push(json!({"name":"new-member","status":"pending","goalId":"g2"}));
  fixture.sync_tasks(&state);
  let before = count(&fixture.server.recorded_calls(), TASKS);
  let publish_goal = async {
    wait_for(|| count(&fixture.server.recorded_calls(), TASKS) > before).await;
    let path = goal_file(&fixture.cwd, "g2");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    replace(&path, "{}");
    state["goals"].as_array_mut().unwrap().push(goal("g2"));
    state["goalQuestions"] = json!({"g2":[question()]});
    state.as_object_mut().unwrap().remove("holdPage");
    fixture.save(&state);
  };
  let (calls, ()) = tokio::join!(fixture.cycle(&mut poller, 33), publish_goal);
  assert_eq!(count(&calls, GOALS), 1);
  assert!(calls.iter().any(|call| call["name"] == QUESTIONS && call["arguments"]["goalId"] == "g2"));
  let snapshot = fixture.snapshot();
  assert!(snapshot.goals.iter().any(|goal| goal.goal_id.as_str() == "g2"));
  assert!(snapshot.tasks.iter().any(|task| task.goal_id.as_ref().is_some_and(|id| id.as_str() == "g2")));
}
#[tokio::test]
async fn e53_stale_cycle_and_rebuilt_project_read_tasks_again() {
  let mut state = state();
  let fixture = Fixture::new(&state);
  let mut poller = fixture.poller(true);
  fixture.cycle(&mut poller, 0).await;
  state["holdPage"] = json!({"name":TASKS,"offset":0});
  state["tasks"][0]["name"] = json!("changed");
  fixture.sync_tasks(&state);
  let during = async {
    wait_for(|| count(&fixture.server.recorded_calls(), TASKS) == 2).await;
    fixture.write();
    state.as_object_mut().unwrap().remove("holdPage");
    fixture.save(&state);
  };
  let (report, ()) = tokio::join!(fixture.read(&mut poller, 1), during);
  assert_eq!(report.projects_read, 0);
  assert_eq!(fixture.snapshot().tasks[0].name.as_str(), "t1");
  assert_eq!(count(&fixture.cycle(&mut poller, 2).await, TASKS), 1);
  assert_eq!(count(&fixture.cycle(&mut poller, 3).await, TASKS), 0);
  let new = fixture.cwd.with_file_name("replacement");
  mirror(&new, &state);
  fixture.config_edit(|cfg| cfg["projects"][0]["cwd"] = json!(new));
  let calls = fixture.cycle(&mut poller, 4).await;
  assert_eq!((count(&calls, TASKS), count(&calls, GOALS)), (1, 1));
}
#[tokio::test]
async fn e51_forced_and_regular_reads_cross_same_failure_threshold() {
  for skip in [true, false] {
    let mut state = state();
    let fixture = Fixture::new(&state);
    fixture.config_edit(|cfg| {
      cfg["thresholds"]["connectionFailureCount"] = json!(3);
      cfg["thresholds"]["connectionDelaySeconds"] = json!(1);
    });
    let mut poller = fixture.poller(skip).with_read_timeout(Duration::from_millis(200));
    fixture.cycle(&mut poller, 0).await;
    tokio::time::sleep(SECOND).await;
    state["delayMs"] = json!({TASKS:800,QUESTIONS:800});
    fixture.save(&state);
    for k in 1..=3 {
      assert_eq!(fixture.read(&mut poller, k).await.projects_failed, 1);
      let slot = fixture.store.slot("project").unwrap();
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
fn cycle_fields(logs: &common::CapturedLogs, key: &str) -> Vec<usize> {
  logs.contents().lines().filter(|line| line.contains("cycle_ms=")).map(|line| field(line, key)).collect()
}
#[tokio::test]
async fn e50_real_full_read_deadline_and_stall_delay() {
  const INTERVAL_SECS: u64 = 5;
  const INTERVAL_MS: i64 = (INTERVAL_SECS * 1000) as i64;

  for stall in [false, true] {
    let mut state = state();
    let fixture = Fixture::new(&state);
    fixture.config_edit(|cfg| cfg["intervalSeconds"] = json!(INTERVAL_SECS));
    let mut poller = fixture.poller(true).with_stall_backoff_base(SECOND * INTERVAL_SECS as u32);
    if stall {
      poller = poller.with_read_timeout(Duration::from_millis(800));
    }
    let (tx, rx) = tokio::sync::watch::channel(false);
    let (logs, _guard) = common::capture_logs();
    let keep_demand_alive = || {
      let guard = fixture.guard.as_ref().unwrap();
      fixture.demand.touch(guard, SECOND, Instant::now()).unwrap();
    };
    let control = async {
      wait_for(|| !cycle_times(&logs).is_empty()).await;
      keep_demand_alive();
      let before_change = cycle_times(&logs).len();
      state["tasks"][0]["name"] = json!("outside");
      if stall {
        state["delayMs"] = json!({QUESTIONS:3000,TASKS:3000});
      }
      fixture.save(&state);
      if stall {
        wait_for(|| {
          keep_demand_alive();
          cycle_fields(&logs, "tool_timeouts").iter().skip(before_change).any(|&n| n > 0)
        })
        .await;
      } else {
        wait_for(|| {
          keep_demand_alive();
          cycle_times(&logs).len() > before_change
        })
        .await;
      }
      assert_eq!(fixture.snapshot().tasks[0].name.as_str(), "t1");
      state["delayMs"] = json!({});
      fixture.save(&state);
      tokio::time::timeout(Duration::from_secs(20), async {
        while fixture.snapshot().tasks[0].name.as_str() != "outside" {
          keep_demand_alive();
          tokio::time::sleep(Duration::from_millis(5)).await;
        }
      })
      .await
      .expect("full read adoption deadline");
      tx.send(true).unwrap();
    };
    tokio::join!(run_until_stopped(&mut poller, rx), control);
    let t = cycle_times(&logs);
    let counts = cycle_fields(&logs, "full_projects");
    let timeouts = cycle_fields(&logs, "tool_timeouts");
    assert_eq!(counts.first(), Some(&1));
    let full_idx =
      counts[1..].iter().position(|&n| n == 1).map(|i| i + 1).expect("outside must be adopted by a full read");
    assert!(full_idx >= 2, "at least one fast cycle must run before full read: {counts:?}");
    assert!(counts[1..full_idx].iter().all(|&n| n == 0), "{counts:?}");
    let adopted = t[full_idx];
    let gap = adopted.0 - t[0].0;
    assert!(gap >= INTERVAL_MS - 2, "{t:?}");
    if stall {
      let stalled_idx = timeouts[1..full_idx]
        .iter()
        .rposition(|&n| n > 0)
        .map(|i| i + 1)
        .expect("stall run must record a timeout before the full read");
      assert!(adopted.0 - t[stalled_idx].1 >= INTERVAL_MS - 2, "{t:?}");
    } else {
      assert_eq!(timeouts[..=full_idx].iter().sum::<usize>(), 0, "non-stall run must not time out: {timeouts:?}");
      // Allow for millisecond truncation and waking the executor under CI load.
      let preceding = t[full_idx - 1];
      let fast_start_interval_ms = (preceding.1 - preceding.0).max(SECOND.as_millis() as i64);
      assert!(gap <= INTERVAL_MS + fast_start_interval_ms + 1000, "{t:?}");
    }
  }
}
#[tokio::test]
async fn e57_cancelled_read_returns_its_permit() {
  let mut state = state();
  state["delayMs"] = json!({TASKS:10000,INQUIRIES:10000,PROPOSALS:10000,NOTICES:10000});
  let fixture = Fixture::new(&state);
  let permits = std::sync::Arc::new(tokio::sync::Semaphore::new(1));
  let mut poller = fixture.poller(false).with_read_permits(fixture.server.url(), permits.clone());
  let (tx, rx) = tokio::sync::watch::channel(false);
  let control = async {
    wait_for(|| fixture.server.recorded_calls().iter().any(|call| call["name"] != GOALS)).await;
    assert_eq!(permits.available_permits(), 0);
    tx.send(true).unwrap();
  };
  tokio::time::timeout(SECOND * 6, async {
    tokio::join!(run_until_stopped(&mut poller, rx), control);
  })
  .await
  .unwrap();
  assert_eq!(permits.available_permits(), 1);
}

#[tokio::test]
async fn e38_e49_stdio_reads_goals_on_every_cycle() {
  let fixture = Fixture::new(&state());
  let calls_path = fixture.cwd.join("stdio.calls");
  fixture.config_edit(|cfg| {
    cfg["mcpServers"]["mock"] = json!({
      "command":"node", "args":[common::mock_script(),"--state",fixture.state_path,"--calls",calls_path], "env":{}, "fileHost":"local"
    });
  });
  let mut poller = fixture.poller(true);
  for k in 0..3 {
    let before = timeline(&calls_path).len();
    assert_eq!(fixture.read(&mut poller, k).await.projects_read, 1);
    let calls = timeline(&calls_path);
    assert_eq!(count(&calls[before..], GOALS), 1);
    assert_eq!(count(&calls[before..], TASKS), 1);
  }
  poller.shutdown().await;
}

#[tokio::test]
async fn e55_gh_probes_only_changed_or_newly_waiting_goal() {
  let mut state = state();
  state["goals"] = json!([goal("g1"), goal("g2"), goal("g3")]);
  for (index, goal) in state["goals"].as_array_mut().unwrap().iter_mut().enumerate() {
    if index < 2 {
      goal["status"] = json!("awaiting_merge");
    }
    goal["pullRequest"] = json!({"number":index + 1, "url":format!("https://example.test/pr/{}", index + 1)});
  }
  let fixture = Fixture::new(&state);
  let gh = fake_gh(&fixture, "OPEN");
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
  let mut numbers: Vec<_> =
    all.strip_prefix(&first).unwrap().lines().map(|line| line.split_whitespace().nth(2).unwrap()).collect();
  numbers.sort_unstable();
  assert_eq!(numbers, ["2", "3"]);
}

fn waiting_goal_state() -> Value {
  let mut state = state();
  state["goals"][0]["status"] = json!("awaiting_merge");
  state["goals"][0]["pullRequest"] = json!({"number":12,"url":"https://example.test/pr/12"});
  state
}

fn finish_task(status: &str) -> Value {
  json!({"name":"finish","goalId":"g1","mergeTask":true,"status":status})
}

async fn assert_finish_needs_current_pr(k: u64, gh_state: &str, new_pr: bool) {
  let mut state = waiting_goal_state();
  let fixture = Fixture::new(&state);
  let manager = fixture.cwd.join("manager.calls");
  fixture.config_edit(|cfg| {
    cfg["autoTerminateClosedGoals"] = json!(true);
    cfg["mcpServers"]["manager"] = json!({
      "command":"node", "args":[common::mock_script(),"--state",fixture.state_path,"--calls",manager],
      "env":{}, "manager":true
    });
  });
  // Without a usable local copy every cycle reads the goal, even inside the gh interval.
  fs::remove_file(fixture.tasks()).unwrap();
  let mut poller = fixture.poller(true).with_gh_program(fake_gh(&fixture, "CLOSED"));
  fixture.cycle(&mut poller, 0).await;
  let goal = &fixture.snapshot().goals[0].goal_id;
  assert_eq!(
    fixture.store.termination("project", goal).unwrap().pull_request.map(|pr| pr.state),
    Some(takt_dash_backend::domain::PullRequestState::Closed)
  );
  assert_eq!(count(&timeline(&manager), "takt_finish_goal"), 0);

  let gh_calls = fixture.cwd.join("gh.calls");
  let probes_before = fs::read_to_string(&gh_calls).unwrap().lines().count();
  state["goals"][0]["executionStatus"] = json!("aborted");
  if new_pr {
    state["goals"][0]["pullRequest"] = json!({"number":13,"url":"https://example.test/pr/13"});
  }
  fake_gh(&fixture, gh_state);
  fixture.save(&state);
  assert_eq!(count(&fixture.cycle(&mut poller, k).await, GOALS), 1);
  let probes = fs::read_to_string(gh_calls).unwrap();
  let probes_after = probes.lines().count();
  if k == 30 {
    assert!(probes_after > probes_before, "the new probe must actually have run");
  }
  let requests = count(&timeline(&manager), "takt_finish_goal");
  poller.shutdown().await;
  assert_eq!(requests, 0, "previous CLOSED cannot authorize termination: {probes}");
}

// 重A
#[tokio::test]
async fn review_488_unknown_pr_does_not_finish_goal() {
  assert_finish_needs_current_pr(30, "UNKNOWN", false).await;
}
#[tokio::test]
async fn review_488_throttled_pr_does_not_finish_goal() {
  assert_finish_needs_current_pr(1, "OPEN", false).await;
}
#[tokio::test]
async fn review_488_replacement_pr_does_not_inherit_closed_state() {
  assert_finish_needs_current_pr(1, "OPEN", true).await;
}

// 重B
#[tokio::test]
async fn review_488_forced_tasks_cannot_publish_a_mixed_goal() {
  let mut state = waiting_goal_state();
  state["goals"][0].as_object_mut().unwrap().remove("pullRequest");
  state["tasks"][0] = finish_task("running");
  let fixture = Fixture::new(&state);
  let mut poller = fixture.poller(true).with_read_timeout(Duration::from_millis(350));
  fixture.cycle(&mut poller, 0).await;
  state["delayMs"] = json!({QUESTIONS:1500});
  fixture.save(&state);
  let before = fixture.server.recorded_calls().len();
  let change_after_skip = async {
    wait_for(|| count(&fixture.server.recorded_calls()[before..], QUESTIONS) == 1).await;
    assert_eq!(count(&fixture.server.recorded_calls()[before..], TASKS), 0);
    state["tasks"][0]["status"] = json!("completed");
    state["goals"][0]["status"] = json!("completed");
    replace(&goal_file(&fixture.cwd, "g1"), state["goals"][0].to_string());
    fixture.sync_tasks(&state);
  };
  let (report, ()) = tokio::join!(fixture.read(&mut poller, 1), change_after_skip);
  assert!(report.tool_timeouts > 0);
  assert_eq!(count(&fixture.server.recorded_calls()[before..], TASKS), 1);
  let snapshot = fixture.snapshot();
  let expected = if report.projects_read == 1 {
    (TaskStatus::Completed, GoalStatus::Completed)
  } else {
    (TaskStatus::Running, GoalStatus::AwaitingMerge)
  };
  assert_eq!((snapshot.tasks[0].status, snapshot.goals[0].status), expected);
}

// 重C
#[tokio::test]
async fn review_488_goal_overwritten_after_listing_is_read_again() {
  use std::os::unix::fs::MetadataExt;
  let mut state = state();
  state["holdPage"] = json!({"name":TASKS,"offset":0});
  let fixture = Fixture::new(&state);
  let mut poller = fixture
    .poller(true)
    .with_key_settle(Duration::from_secs(100 * 365 * 86400))
    .with_file_key(|m| (m.dev(), m.ino(), m.len(), 0, 0));
  let write_after_goals = async {
    wait_for(|| count(&fixture.server.recorded_calls(), TASKS) == 1).await;
    state["goals"][0]["executionStatus"] = json!("paused");
    let path = goal_file(&fixture.cwd, "g1");
    let bytes = state["goals"][0].to_string();
    assert_eq!(bytes.len(), fs::read(&path).unwrap().len());
    fs::write(path, bytes).unwrap(); // same inode and stat on the simulated coarse clock
    state.as_object_mut().unwrap().remove("holdPage");
    fixture.save(&state);
  };
  tokio::join!(fixture.read(&mut poller, 0), write_after_goals);
  fixture.cycle(&mut poller, 1).await;
  assert_eq!(fixture.snapshot().goals[0].execution_status, takt_dash_backend::model::ExecutionStatus::Paused);
}

// 重D
#[tokio::test]
async fn review_488_core_parse_failure_finishes_before_auxiliary_timeout() {
  let mut state = state();
  state["tasks"][0]["status"] = json!("invalid-task-status");
  state["delayMs"] = json!({INQUIRIES:2000,TASKS:50});
  let mut fixture = Fixture::new(&state);
  fixture.guard.take();
  fixture.config_edit(|cfg| cfg["intervalSeconds"] = json!(1));
  let permits = std::sync::Arc::new(tokio::sync::Semaphore::new(2));
  let mut poller = fixture
    .poller(false)
    .with_read_permits(fixture.server.url(), permits)
    .with_read_timeout(Duration::from_millis(500));
  let report = fixture.read(&mut poller, 0).await;
  assert_eq!(report.projects_failed, 1);
  assert_eq!(report.interval, SECOND);
  assert_eq!(count(&fixture.server.recorded_calls(), TASKS), 1);
  assert_eq!(report.tool_timeouts, 0, "the malformed task list must end the read before any auxiliary deadline");
}

// 中A
#[tokio::test]
async fn review_488_discarded_cycle_preserves_pr_state_and_probe_time() {
  use takt_dash_backend::domain::PullRequestState;
  let mut state = waiting_goal_state();
  let fixture = Fixture::new(&state);
  let mut poller = fixture.poller(false).with_gh_program(fake_gh(&fixture, "OPEN"));
  fixture.cycle(&mut poller, 0).await;
  let goal = fixture.snapshot().goals[0].goal_id.clone();
  let pr = || fixture.store.termination("project", &goal).unwrap().pull_request.map(|pr| pr.state);
  assert_eq!(pr(), Some(PullRequestState::Open));
  let db = rusqlite::Connection::open(&fixture.db).unwrap();
  db.execute_batch("CREATE TRIGGER reject_events BEFORE INSERT ON events BEGIN SELECT RAISE(ABORT,'test'); END;")
    .unwrap();
  state["tasks"][0]["status"] = json!("failed");
  fixture.sync_tasks(&state);
  fake_gh(&fixture, "CLOSED");
  assert!(poller.read_cycle_once_on(chrono::Utc::now(), fixture.base + SECOND * 30).await.is_err());
  assert_eq!(fixture.snapshot().tasks[0].status, TaskStatus::Pending);
  let after_discard = pr();
  let probes = || fs::read_to_string(fixture.cwd.join("gh.calls")).unwrap().lines().count();
  let before_retry = probes();
  db.execute_batch("DROP TRIGGER reject_events").unwrap();
  fake_gh(&fixture, "OPEN");
  fixture.cycle(&mut poller, 31).await;
  assert_eq!(
    (after_discard, probes() - before_retry, pr()),
    (Some(PullRequestState::Open), 1, Some(PullRequestState::Open))
  );
}

// 中B
#[tokio::test]
async fn review_488_return_to_human_merge_wait_rechecks_pr() {
  let mut state = waiting_goal_state();
  let fixture = Fixture::new(&state);
  let mut poller = fixture.poller(false).with_gh_program(fake_gh(&fixture, "OPEN"));
  fixture.cycle(&mut poller, 0).await;
  state["tasks"][0] = finish_task("running");
  fixture.sync_tasks(&state);
  fixture.cycle(&mut poller, 1).await;
  assert!(fixture.snapshot().goals[0].awaiting_merge_at.is_none());
  let path = fixture.cwd.join("gh.calls");
  let probes = || fs::read_to_string(&path).unwrap().lines().count();
  assert_eq!(probes(), 1);
  state["tasks"][0]["status"] = json!("completed");
  fixture.sync_tasks(&state);
  fake_gh(&fixture, "CLOSED");
  assert_eq!(count(&fixture.cycle(&mut poller, 2).await, GOALS), 1);
  assert!(fixture.snapshot().goals[0].awaiting_merge_at.is_some());
  assert_eq!(probes(), 2);
}

// 中D
#[tokio::test]
async fn review_488_skipped_workflow_preserves_progress_across_promotions() {
  let fixture = run_fixture();
  let mut state = running();
  let mut poller = fixture.poller(true).with_read_timeout(Duration::from_millis(200));
  let progress = || {
    let run = &fixture.snapshot().runs[0];
    (run.current_step_number, run.total_steps)
  };
  fixture.cycle(&mut poller, 0).await;
  assert_eq!(progress(), (Some(1), Some(2)));
  fixture.write(); // ordinary full read with an empty workflow cache
  state["delayMs"] = json!({INQUIRIES:800});
  fixture.save(&state);
  let calls = fixture.cycle(&mut poller, 1).await;
  assert_eq!(count(&calls, "takt_get_workflow"), 0);
  let mut positions = vec![progress()];
  state.as_object_mut().unwrap().remove("delayMs");
  // Three task-driven promotions straddle the original 30-second full-read deadline.
  // Each promotion reads tasks and can advance the next full read.
  state["tasks"].as_array_mut().unwrap().push(json!({"name":"member","goalId":"g1","status":"pending"}));
  for (k, status) in [(12u32, "pending"), (23, "failed"), (34, "pending")] {
    fixture.demand.touch(fixture.guard.as_ref().unwrap(), SECOND, fixture.base + SECOND * k).unwrap();
    state["tasks"][1]["status"] = json!(status);
    fixture.sync_tasks(&state);
    let calls = fixture.cycle(&mut poller, k.into()).await;
    assert_eq!((count(&calls, TASKS), count(&calls, GOALS)), (1, 1));
    positions.push(progress());
  }
  // After a quiet interval the ordinary full read refreshes the workflow.
  assert_eq!(count(&fixture.cycle(&mut poller, 64).await, "takt_get_workflow"), 1);
  assert_eq!(progress(), (Some(1), Some(2)));
  assert_eq!(positions, vec![(Some(1), Some(2)); 4]);
}

// 軽B
#[tokio::test]
async fn review_488_unchanged_notice_count_preserves_merge_notification_time() {
  let mut state = state();
  state["goals"][0]["status"] = json!("awaiting_merge");
  state["tasks"][0] = finish_task("running");
  let mut notification = notice("n1");
  notification["kind"] = json!("awaiting_merge");
  state["notifications"] = json!({"g1":[notification]});
  state["listNotificationCount"] = json!(true);
  let fixture = Fixture::new(&state);
  let mut poller = fixture.poller(false);
  fixture.cycle(&mut poller, 0).await;
  let old = fixture.snapshot();
  assert!(old.goals[0].awaiting_merge_at.is_none());
  let recorded = old.notifications[0].recorded_at;
  state["tasks"] = json!([]);
  fixture.sync_tasks(&state);
  fixture.cycle(&mut poller, 1).await;
  assert_eq!(fixture.snapshot().goals[0].awaiting_merge_at, Some(recorded));
}

// 軽C
#[tokio::test]
async fn review_488_no_demand_timeout_has_no_extra_stall_wait() {
  let mut state = state();
  state["delayMs"] = json!({QUESTIONS:800});
  let mut fixture = Fixture::new(&state);
  fixture.guard.take();
  let mut poller = fixture.poller(true).with_read_timeout(Duration::from_millis(200));
  let (logs, _guard) = common::capture_logs();
  let report = poller.read_cycle_once_on(chrono::Utc::now(), Instant::now()).await.unwrap();
  assert_eq!(report.tool_timeouts, 1);
  assert_eq!(report.interval, SECOND * 30);
  assert_cycle_counter(&logs, "stall_wait_ms", 0);
}

async fn assert_run_error_precedes_proposal_error(full: bool) {
  let mut state = running();
  let fixture = Fixture::new(&state);
  // Exercise a remote run absent from the local index (NotListed).
  let mut local_tasks = state["tasks"].clone();
  local_tasks[0].as_object_mut().unwrap().remove("runSlug");
  replace(&fixture.tasks(), yaml(&local_tasks));
  let mut poller = fixture.poller(false);
  fixture.cycle(&mut poller, 0).await;
  if full {
    fixture.write();
  }
  state["httpStatus"] = json!({"takt_get_run":502, PROPOSALS:503});
  fixture.save(&state);
  let (logs, _guard) = common::capture_logs();
  assert_eq!(fixture.read(&mut poller, 1).await.projects_failed, 1);
  let text = logs.contents();
  let failure = text.lines().find(|line| line.contains("プロジェクトの読み取りに失敗しました")).unwrap();
  assert!(failure.contains("502 Bad Gateway"), "the run failure takes precedence: {failure}");
}

// 軽A: the serial reader reports run transport failures before registration proposals.
#[tokio::test]
async fn review_488_full_read_prioritizes_run_error() {
  assert_run_error_precedes_proposal_error(true).await;
}

#[tokio::test]
async fn review_488_fast_read_prioritizes_run_error() {
  assert_run_error_precedes_proposal_error(false).await;
}

#[tokio::test]
async fn unchanged_active_pr_is_not_probed_again_inside_interval() {
  let fixture = Fixture::new(&waiting_goal_state());
  // Force a full goal read while leaving the PR and goal unchanged.
  fs::rename(fixture.tasks(), fixture.cwd.join("tasks-aside.yaml")).unwrap();
  let mut poller = fixture.poller(true).with_gh_program(fake_gh(&fixture, "OPEN"));
  let probes = || fs::read_to_string(fixture.cwd.join("gh.calls")).unwrap().lines().count();
  fixture.cycle(&mut poller, 0).await;
  let before = probes();
  assert_eq!(before, 1);
  assert_eq!(count(&fixture.cycle(&mut poller, 1).await, GOALS), 1);
  assert_eq!(probes(), before);
}

#[tokio::test]
async fn missing_local_run_preserves_previous_run_and_adopts_other_tasks() {
  let fixture = run_fixture();
  let mut poller = fixture.poller(false);
  fixture.cycle(&mut poller, 0).await;
  let runs = fixture.snapshot().runs;
  assert_eq!(runs.len(), 1);
  fs::rename(fixture.cwd.join(".takt/runs/r1"), fixture.cwd.join("removed-run")).unwrap();
  let mut state = running();
  state["tasks"].as_array_mut().unwrap().push(json!({"name":"second","status":"pending"}));
  state["httpStatus"] = json!({"takt_get_run":502});
  fixture.sync_tasks(&state);
  let calls = fixture.cycle(&mut poller, 1).await;
  assert_eq!(count(&calls, "takt_get_run"), 0);
  let snapshot = fixture.snapshot();
  assert_eq!(snapshot.runs, runs);
  assert!(snapshot.tasks.iter().any(|task| task.name.as_str() == "second"));
}

#[tokio::test]
async fn forced_promotion_keeps_answers_read_for_standalone_and_known_goal() {
  let mut state = state();
  state["tasks"][0] = finish_task("running");
  state["goalQuestions"] = json!({"g1":[question()]});
  let mut standalone = question();
  standalone["id"] = json!("standalone");
  state["standaloneInquiries"] = json!([standalone]);
  let fixture = Fixture::new(&state);
  let permits = std::sync::Arc::new(tokio::sync::Semaphore::new(3));
  let mut poller =
    fixture.poller(true).with_read_permits(fixture.server.url(), permits).with_read_timeout(Duration::from_millis(600));
  fixture.cycle(&mut poller, 0).await;
  let answers = || {
    let snapshot = fixture.snapshot();
    let mut answers: Vec<_> =
      snapshot.inquiries.iter().map(|q| (q.inquiry_id.as_str().to_owned(), q.answered)).collect();
    answers.sort();
    answers
  };
  assert_eq!(answers(), [("q1".to_owned(), false), ("standalone".to_owned(), false)]);
  let trace = fixture.cwd.join("answers.timeline");
  state["timeline"] = json!(trace);
  state["delayMs"] = json!({PROPOSALS:3000});
  state["holdPage"] = json!({"name":TASKS,"offset":0});
  state["standaloneInquiries"][0]["status"] = json!("answered");
  state["goalQuestions"]["g1"][0]["status"] = json!("answered");
  fixture.save(&state);
  let change_after_answers = async {
    wait_for(|| {
      let trace = timeline(&trace);
      [INQUIRIES, QUESTIONS].iter().all(|name| trace.iter().any(|e| e["phase"] == "end" && e["name"] == *name))
    })
    .await;
    state["tasks"][0]["status"] = json!("completed");
    fixture.sync_tasks(&state);
    wait_for(|| timeline(&trace).iter().any(|e| e["name"] == TASKS && e["phase"] == "start")).await;
    state.as_object_mut().unwrap().remove("holdPage");
    fixture.save(&state);
  };
  let (report, ()) = tokio::join!(fixture.read(&mut poller, 1), change_after_answers);
  assert_eq!((report.projects_read, report.tool_timeouts), (1, 1));
  let starts: Vec<_> = timeline(&trace).into_iter().filter(|e| e["phase"] == "start").collect();
  assert_eq!((count(&starts, TASKS), count(&starts, GOALS)), (1, 1));
  assert_eq!(answers(), [("q1".to_owned(), true), ("standalone".to_owned(), true)]);
}

#[tokio::test]
async fn one_permit_sends_malformed_core_tasks_before_slow_auxiliaries() {
  let mut state = state();
  state["tasks"][0]["status"] = json!("invalid-task-status");
  state["delayMs"] = json!({INQUIRIES:2000,NOTICES:2000,PROPOSALS:2000});
  let fixture = Fixture::new(&state);
  let permits = std::sync::Arc::new(tokio::sync::Semaphore::new(1));
  let mut poller = fixture
    .poller(false)
    .with_read_permits(fixture.server.url(), permits)
    .with_read_timeout(Duration::from_millis(300));
  // Every scheduling order must let the central error end the cycle.
  for k in 0..16 {
    let before = fixture.server.recorded_calls().len();
    let report = fixture.read(&mut poller, k).await;
    let calls = fixture.server.recorded_calls().split_off(before);
    assert_eq!((report.projects_failed, count(&calls, TASKS)), (1, 1));
    assert_eq!(report.tool_timeouts, 0, "an auxiliary deadline delayed the task error: {calls:?}");
  }
}

#[tokio::test]
async fn closed_pr_is_visible_only_after_the_cycle_is_adopted() {
  use takt_dash_backend::{domain::PullRequestState, model::PendingDecisionFilter};
  let mut state = waiting_goal_state();
  let mut second = state["goals"][0].clone();
  second["id"] = json!("g2");
  second["pullRequest"] = json!({"number":13,"url":"https://example.test/pr/13"});
  state["goals"].as_array_mut().unwrap().push(second);
  let fixture = Fixture::new(&state);
  let gh = fake_gh(&fixture, "OPEN");
  let mut poller = fixture.poller(false).with_gh_program(gh.clone());
  fixture.cycle(&mut poller, 0).await;
  let goal = fixture.snapshot().goals.iter().find(|g| g.goal_id.as_str() == "g1").unwrap().goal_id.clone();
  let pr = || fixture.store.termination("project", &goal).unwrap().pull_request.map(|pr| pr.state);
  assert_eq!(pr(), Some(PullRequestState::Open));
  let pending = || {
    fixture
      .store
      .pending_decisions(chrono::Utc::now(), PendingDecisionFilter::AwaitingMerge)
      .iter()
      .any(|decision| decision.goal_id.as_ref() == Some(&goal))
  };
  assert!(pending());
  let last_read_at = fixture.store.slot("project").unwrap().last_read_at;
  // The second probe holds the adoption boundary open after the first has returned CLOSED.
  fs::write(
    gh,
    r#"#!/bin/bash
set -euo pipefail
if [[ "$3" == 13 ]]; then
  touch second-probe
  for ((i=0; i<500; i++)); do
    [[ -f release-probe ]] && break
    sleep 0.01
  done
  [[ -f release-probe ]]
fi
echo '{"state":"CLOSED"}'
"#,
  )
  .unwrap();
  let observe = async {
    wait_for(|| fixture.cwd.join("second-probe").exists()).await;
    let observed = (fixture.store.slot("project").unwrap().last_read_at, pr(), pending());
    fs::write(fixture.cwd.join("release-probe"), "").unwrap();
    observed
  };
  let (_, during) = tokio::join!(fixture.cycle(&mut poller, 30), observe);
  assert_eq!(pr(), Some(PullRequestState::Closed));
  assert!(!pending());
  assert_eq!(during, (last_read_at, Some(PullRequestState::Open), true));
}

fn workflow_progress(fixture: &Fixture) -> (Option<i32>, Option<i32>) {
  let run = &fixture.snapshot().runs[0];
  (run.current_step_number, run.total_steps)
}

#[tokio::test]
async fn repeated_promotions_refresh_expired_workflow() {
  let fixture = run_fixture();
  let mut state = running();
  let mut poller = fixture.poller(true);
  fixture.cycle(&mut poller, 0).await;
  assert_eq!(workflow_progress(&fixture), (Some(1), Some(2)));
  state["workflows"]["development-core"] = json!(["prepare", "plan", "implement"]);
  state["tasks"].as_array_mut().unwrap().push(json!({"name":"member","goalId":"g1","status":"pending"}));
  for (k, status) in [(12u32, "pending"), (23, "failed"), (34, "pending")] {
    fixture.demand.touch(fixture.guard.as_ref().unwrap(), SECOND, fixture.base + SECOND * k).unwrap();
    state["tasks"][1]["status"] = json!(status);
    fixture.sync_tasks(&state);
    let calls = fixture.cycle(&mut poller, k.into()).await;
    assert_eq!((count(&calls, TASKS), count(&calls, GOALS)), (1, 1));
    assert_eq!(count(&calls, "takt_get_workflow"), usize::from(k >= 30), "cycle {k}");
  }
  assert_eq!(workflow_progress(&fixture), (Some(2), Some(3)));
}

#[tokio::test]
async fn failed_fast_cycle_preserves_unexpired_workflow() {
  let fixture = run_fixture();
  let mut state = running();
  let mut poller = fixture.poller(false);
  fixture.cycle(&mut poller, 0).await;
  assert_eq!(workflow_progress(&fixture), (Some(1), Some(2)));
  state["httpStatus"] = json!({TASKS:502});
  fixture.save(&state);
  assert_eq!(fixture.read(&mut poller, 1).await.projects_failed, 1);
  state.as_object_mut().unwrap().remove("httpStatus");
  state["workflows"]["development-core"] = json!(["prepare", "plan", "implement"]);
  fixture.save(&state);
  let calls = fixture.cycle(&mut poller, 2).await;
  assert_eq!(count(&calls, GOALS), 0);
  assert_eq!(count(&calls, "takt_get_workflow"), 0);
  assert_eq!(workflow_progress(&fixture), (Some(1), Some(2)));
}

#[tokio::test]
async fn new_merge_wait_starts_after_forced_task_response() {
  let mut state = state();
  state["goals"][0]["status"] = json!("awaiting_merge");
  state["tasks"][0] = finish_task("running");
  let fixture = Fixture::new(&state);
  let mut poller = fixture.poller(true).with_read_timeout(Duration::from_millis(500));
  fixture.cycle(&mut poller, 0).await;
  assert!(fixture.snapshot().goals[0].awaiting_merge_at.is_none());
  state["delayMs"] = json!({QUESTIONS:2500});
  state["holdPage"] = json!({"name":TASKS,"offset":0});
  fixture.save(&state);
  let before = fixture.server.recorded_calls().len();
  let complete_during_forced_read = async {
    wait_for(|| count(&fixture.server.recorded_calls()[before..], TASKS) == 1).await;
    state["tasks"][0]["status"] = json!("completed");
    state.as_object_mut().unwrap().remove("holdPage");
    let released_at = chrono::Utc::now();
    fixture.sync_tasks(&state);
    released_at
  };
  let (report, released_at) = tokio::join!(fixture.read(&mut poller, 1), complete_during_forced_read);
  assert_eq!((report.projects_read, report.tool_timeouts), (1, 1));
  let observed = fixture.snapshot().goals[0].awaiting_merge_at.unwrap();
  assert!(
    observed.timestamp_millis() >= released_at.timestamp_millis(),
    "observed {observed}, response released at {released_at}"
  );
}

#[tokio::test]
async fn completed_goal_drops_observation_only_merge_time() {
  let mut state = state();
  state["goals"][0]["status"] = json!("awaiting_merge");
  state["listNotificationCount"] = json!(true);
  let fixture = Fixture::new(&state);
  let mut poller = fixture.poller(true);
  fixture.cycle(&mut poller, 0).await;
  assert!(fixture.snapshot().goals[0].awaiting_merge_at.is_some());
  assert!(fixture.snapshot().notifications.is_empty());
  state["goals"][0]["status"] = json!("completed");
  replace(&goal_file(&fixture.cwd, "g1"), state["goals"][0].to_string());
  fixture.save(&state);
  let calls = fixture.cycle(&mut poller, 1).await;
  assert_eq!((count(&calls, GOALS), count(&calls, NOTICES)), (1, 0));
  let snapshot = fixture.snapshot();
  assert_eq!(snapshot.goals[0].status, GoalStatus::Completed);
  assert!(snapshot.goals[0].awaiting_merge_at.is_none());
}

#[tokio::test]
async fn missing_notifications_field_commits_zero_count_and_preserves_goal_key() {
  let mut state = state();
  state["listNotificationCount"] = json!(true);
  state["missingNotificationGoals"] = json!(["g1"]);
  let mut fixture = Fixture::new(&state);
  let mut poller = fixture.poller(true);

  // Cycle 0 (Full): Selected field does not exist is treated as empty notifications,
  // committing notificationCount=0 and preserving goals_key.
  let calls0 = fixture.cycle(&mut poller, 0).await;
  assert_eq!(count(&calls0, NOTICES), 1);
  assert!(fixture.snapshot().notifications.is_empty());

  // Cycle 1 (Fast with demand): goals_key was recorded, so no unnecessary Full upgrade.
  let calls1 = fixture.cycle(&mut poller, 1).await;
  assert_eq!((count(&calls1, GOALS), count(&calls1, NOTICES)), (0, 0));

  // Drop demand -> Cycle 2 (Full): notificationCount=0 matches committed 0, so takt_get_goal is
  // skipped.
  fixture.guard.take();
  let calls2 = fixture.cycle(&mut poller, 2).await;
  assert_eq!((count(&calls2, GOALS), count(&calls2, NOTICES)), (1, 0));

  // Later a notification is appended -> notificationCount becomes 1 -> takt_get_goal is called and
  // reads it.
  state["missingNotificationGoals"] = json!([]);
  state["notifications"] = json!({"g1":[notice("n1")]});
  fixture.save(&state);
  let calls3 = fixture.cycle(&mut poller, 3).await;
  assert_eq!((count(&calls3, GOALS), count(&calls3, NOTICES)), (1, 1));
  assert_eq!(fixture.snapshot().notifications.len(), 1);
}

#[tokio::test]
async fn idle_interval_applies_only_when_all_projects_have_no_active_tasks_and_no_failures() {
  let mut state = state();
  let mut fixture = Fixture::new(&state);
  fixture.guard.take();
  fixture.config_edit(|cfg| {
    cfg["intervalSeconds"] = json!(30);
    cfg["idleIntervalSeconds"] = json!(300);
  });
  let mut poller = fixture.poller(false);

  // Pending task exists -> not idle -> stays at intervalSeconds (30s).
  fixture.cycle(&mut poller, 0).await;
  assert_eq!(poller.wait_interval(), Duration::from_secs(30));

  // Running task exists -> not idle -> stays at intervalSeconds (30s).
  state["tasks"] = json!([{"name":"t1","status":"running"}]);
  fixture.sync_tasks(&state);
  fixture.cycle(&mut poller, 1).await;
  assert_eq!(poller.wait_interval(), Duration::from_secs(30));

  // Only completed tasks (0 active tasks) and no failures -> idle -> uses idleIntervalSeconds
  // (300s).
  state["tasks"] = json!([{"name":"t1","status":"completed"}]);
  fixture.sync_tasks(&state);
  fixture.cycle(&mut poller, 2).await;
  assert_eq!(poller.wait_interval(), Duration::from_secs(300));

  // Project read failure -> not idle -> falls back to intervalSeconds (30s) so outage detection is
  // not delayed.
  state["isError"] = json!(["takt_list_tasks"]);
  fixture.save(&state);
  let failed = fixture.read(&mut poller, 3).await;
  assert_eq!((failed.projects_read, failed.projects_failed), (0, 1));
  assert_eq!(poller.wait_interval(), Duration::from_secs(30));

  // Recovers with 0 active tasks -> idle again -> 300s.
  state["isError"] = json!([]);
  fixture.save(&state);
  fixture.cycle(&mut poller, 4).await;
  assert_eq!(poller.wait_interval(), Duration::from_secs(300));

  // Unanswered goal question -> not idle -> 30s.
  state["goalQuestions"] = json!({"g1": [question()]});
  fixture.save(&state);
  fixture.cycle(&mut poller, 5).await;
  assert_eq!(poller.wait_interval(), Duration::from_secs(30));

  // Answered goal question -> idle again -> 300s.
  state["goalQuestions"]["g1"][0]["status"] = json!("answered");
  fixture.save(&state);
  fixture.cycle(&mut poller, 6).await;
  assert_eq!(poller.wait_interval(), Duration::from_secs(300));

  // Unanswered standalone inquiry -> not idle -> 30s.
  state["standaloneInquiries"] = json!([question()]);
  fixture.save(&state);
  fixture.cycle(&mut poller, 7).await;
  assert_eq!(poller.wait_interval(), Duration::from_secs(30));

  // Clear standalone inquiries -> idle again -> 300s.
  state["standaloneInquiries"] = json!([]);
  fixture.save(&state);
  fixture.cycle(&mut poller, 8).await;
  assert_eq!(poller.wait_interval(), Duration::from_secs(300));

  // Registration proposal present -> not idle -> 30s.
  state["proposals"] = json!([{
    "conversationId": "conv-1",
    "revision": 1,
    "repositoryDirectory": fixture.cwd.to_str().unwrap(),
    "summary": "新ゴール提案",
    "status": "pending",
    "createdAt": "2026-11-13T09:00:00Z"
  }]);
  fixture.save(&state);
  fixture.cycle(&mut poller, 9).await;
  assert_eq!(poller.wait_interval(), Duration::from_secs(30));

  // Clear proposals -> idle again -> 300s.
  state["proposals"] = json!([]);
  fixture.save(&state);
  fixture.cycle(&mut poller, 10).await;
  assert_eq!(poller.wait_interval(), Duration::from_secs(300));

  // Goal in awaiting_merge -> not idle -> 30s.
  state["goals"][0]["status"] = json!("awaiting_merge");
  replace(&goal_file(&fixture.cwd, "g1"), state["goals"][0].to_string());
  fixture.save(&state);
  fixture.cycle(&mut poller, 11).await;
  assert_eq!(poller.wait_interval(), Duration::from_secs(30));

  // Goal completed -> idle again -> 300s.
  state["goals"][0]["status"] = json!("completed");
  replace(&goal_file(&fixture.cwd, "g1"), state["goals"][0].to_string());
  fixture.save(&state);
  fixture.cycle(&mut poller, 12).await;
  assert_eq!(poller.wait_interval(), Duration::from_secs(300));
}

fn done(id: &str) -> Value {
  let mut goal = goal(id);
  goal["status"] = json!("completed");
  goal
}

fn answered_question() -> Value {
  let mut question = question();
  question["status"] = json!("answered");
  question
}

/// 2 つの終わったゴール（g1・g2）。通知と質問を読み、一覧に件数を載せる。
fn terminal_state() -> Value {
  let mut state = state();
  state["goals"] = json!([done("g1"), done("g2")]);
  state["listNotificationCount"] = json!(true);
  state["notifications"] = json!({"g1":[notice("n1")]});
  state["goalQuestions"] = json!({"g1":[answered_question()]});
  state
}

/// 保存のあとの再起動：poller を止め、同じ SQLite から新しい状態ストアへ復元する。
async fn restart(fixture: &mut Fixture, mut poller: Poller) -> Poller {
  poller.shutdown().await;
  let cfg = takt_dash_backend::config::load_config(&fixture.config).unwrap();
  let store = std::sync::Arc::new(takt_dash_backend::store::StateStore::new(
    cfg.server_meta.clone(),
    cfg.projects.clone(),
    cfg.thresholds,
  ));
  let scope = takt_dash_backend::authority::ActivityAuthority::scope_for(&cfg);
  assert_eq!(takt_dash_backend::snapshot_store::restore_into_state_store(&fixture.activity, &store, &cfg, &scope), 1);
  fixture.store = store;
  fixture.registry = takt_dash_backend::mcp::McpClientRegistry::new();
  fixture.poller(false)
}

fn goal_ids(calls: &[Value], tool: &str) -> Vec<String> {
  calls.iter().filter(|c| c["name"] == tool).map(|c| c["arguments"]["goalId"].as_str().unwrap().to_owned()).collect()
}

fn ids<'a>(set: impl IntoIterator<Item = &'a takt_dash_backend::domain::GoalId>) -> Vec<&'a str> {
  set.into_iter().map(|id| id.as_str()).collect()
}

/// 再起動の前に 1 周期を採用して保存し、再起動して最初の周期の呼び出しを返す。
async fn first_cycle_after_restart(state: &mut Value, while_stopped: impl FnOnce(&mut Value)) -> (Fixture, Vec<Value>) {
  let mut fixture = Fixture::new(state);
  fixture.guard.take();
  let mut poller = fixture.poller(false);
  fixture.cycle(&mut poller, 0).await;
  while_stopped(state);
  fixture.save(state);
  let mut poller = restart(&mut fixture, poller).await;
  let calls = fixture.cycle(&mut poller, 1).await;
  poller.shutdown().await;
  (fixture, calls)
}

#[tokio::test]
async fn restart_skips_unchanged_terminal_goals_like_a_normal_cycle() {
  let mut state = terminal_state();
  let (fixture, calls) = first_cycle_after_restart(&mut state, |_| {}).await;
  assert_eq!(goal_ids(&calls, QUESTIONS), Vec::<String>::new(), "状態の変わらない終わったゴールの質問は読まない");
  assert_eq!(goal_ids(&calls, NOTICES), Vec::<String>::new(), "件数が記録と同じ終わったゴールの通知は読まない");
  let snapshot = fixture.snapshot();
  assert_eq!(ids(&snapshot.terminal_reads.notifications), ["g1", "g2"], "省いたゴールが通知の記録に戻る");
  assert_eq!(snapshot.notifications.len(), 1, "復元した通知を引き継ぐ");
  assert_eq!(snapshot.inquiries.len(), 1, "復元した質問を引き継ぐ");
}

#[tokio::test]
async fn restart_reads_only_terminal_goal_whose_notification_count_grew() {
  let mut state = terminal_state();
  let (fixture, calls) = first_cycle_after_restart(&mut state, |state| {
    state["notifications"]["g2"] = json!([notice("n2")]);
  })
  .await;
  assert_eq!(goal_ids(&calls, NOTICES), ["g2"], "止まっていた間に件数が増えたゴールだけ通知を読み直す");
  assert_eq!(goal_ids(&calls, QUESTIONS), Vec::<String>::new());
  assert_eq!(fixture.snapshot().notifications.len(), 2);
}

#[tokio::test]
async fn restart_reads_notifications_when_list_has_no_count() {
  let mut state = terminal_state();
  let (_fixture, calls) = first_cycle_after_restart(&mut state, |state| {
    state["listNotificationCount"] = json!(false);
  })
  .await;
  assert_eq!(goal_ids(&calls, NOTICES), ["g1", "g2"], "件数で確かめられないゴールは通知を読み直す");
  assert_eq!(goal_ids(&calls, QUESTIONS), Vec::<String>::new());
}

/// g1 に未回答の質問がある間に保存し、`answer_after_restart` に応じて再起動の前か後に回答する。
async fn assert_answered_goal_is_read_after_restart(answer_after_restart: bool) {
  let mut state = terminal_state();
  state["goalQuestions"] = json!({"g1":[question()]});
  let mut fixture = Fixture::new(&state);
  fixture.guard.take();
  let mut poller = fixture.poller(false);
  fixture.cycle(&mut poller, 0).await;
  assert!(!fixture.snapshot().inquiries[0].answered);
  let g1 = takt_dash_backend::domain::GoalId::try_from("g1").unwrap();
  state["goalQuestions"] = json!({"g1":[answered_question()]});
  fixture.save(&state);
  if !answer_after_restart {
    fixture.store.invalidate_goal_questions("project", g1.clone());
  }
  let mut poller = restart(&mut fixture, poller).await;
  if answer_after_restart {
    fixture.store.invalidate_goal_questions("project", g1);
  }
  let calls = fixture.cycle(&mut poller, 1).await;
  poller.shutdown().await;
  assert_eq!(goal_ids(&calls, QUESTIONS), ["g1"], "回答したゴールの質問だけを読み直す");
  assert!(fixture.snapshot().inquiries[0].answered, "回答済みとして見せる");
}

#[tokio::test]
async fn answer_before_save_then_restart_reads_the_goal_questions() {
  assert_answered_goal_is_read_after_restart(false).await;
}

#[tokio::test]
async fn answer_after_restart_before_first_cycle_reads_the_goal_questions() {
  assert_answered_goal_is_read_after_restart(true).await;
}
