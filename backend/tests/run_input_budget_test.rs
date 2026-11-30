//! Public local updates, file replacement, and the bounded intermediate before projection.
mod common;
mod grpc_harness;

#[path = "fixtures/e12_alloc.rs"]
mod e12_alloc;

#[path = "fixtures/a1_updates_wire.rs"]
mod a1_updates_wire;
#[cfg(all(
  target_pointer_width = "64",
  any(all(target_os = "macos", target_arch = "aarch64"), all(target_os = "linux", target_env = "gnu"))
))]
#[path = "fixtures/e12_io.rs"]
mod e12_io;

use std::{io::Write, path::Path};

use a1_updates_wire::{v1_request, Window};
use common::*;
use grpc_harness::GrpcHarness;
use prost::Message;
use serde_json::{json, Value};
use takt_dash_backend::{
  model::ProjectSnapshot,
  run_log::RunLogReader,
  takt_dash::v1::{takt_dash_service_server::TaktDashService, GetRunUpdatesRequest},
};

const MIB: usize = 1024 * 1024;
const SLUG: &str = "budget-fixture";

fn fixture() -> (GrpcHarness, RunFixture) {
  fixture_with_runs(&[SLUG])
}

fn fixture_with_runs(slugs: &[&str]) -> (GrpcHarness, RunFixture) {
  let harness = GrpcHarness::builder().project(project("fixture", Path::new("/fixture"))).build();
  let at = time("2026-11-30T09:00:00Z");
  harness.store.record_success(
    "fixture",
    ProjectSnapshot { runs: slugs.iter().map(|slug| run(slug, "plan", at)).collect(), ..ProjectSnapshot::empty() },
    at,
  );
  let files = RunFixture::new(harness.project_dir());
  let tasks: Vec<_> = slugs.iter().map(|&slug| RunTaskLine { run_slug: Some(slug), source_run_slug: None }).collect();
  files.write_tasks(&tasks);
  for slug in slugs {
    files.write_meta(slug, &running_meta("plan", 1, "workflow", "2026-11-30T09:00:00Z"));
    files.append_records(slug, &[workflow_start_record("workflow")]);
  }
  (harness, files)
}

fn request(cursor: Option<&Window>) -> tonic::Request<GetRunUpdatesRequest> {
  request_for(SLUG, cursor)
}

fn request_for(slug: &str, cursor: Option<&Window>) -> tonic::Request<GetRunUpdatesRequest> {
  let mut req = v1_request(slug);
  if let Some(window) = cursor {
    req.epoch = Some(window.epoch);
    req.after_sequence = Some(window.next);
  }
  tonic::Request::new(req)
}

fn service(harness: &GrpcHarness) -> takt_dash_backend::grpc::TaktDashServiceImpl {
  let (_stop, shutdown) = tokio::sync::watch::channel(false);
  grpc_harness::service_with_clock(harness, std::sync::Arc::new(|| time("2026-11-30T09:00:00Z")), shutdown)
}

async fn read(svc: &impl TaktDashService, cursor: Option<&Window>) -> (Window, i64) {
  read_for(svc, SLUG, cursor).await
}

async fn read_for(svc: &impl TaktDashService, slug: &str, cursor: Option<&Window>) -> (Window, i64) {
  let reply = svc.get_run_updates(request_for(slug, cursor)).await.unwrap().into_inner();
  let activity = reply.activity.as_ref().map_or(0, |a| a.tool_use_count);
  let window = Window::decode(reply.encode_to_vec().as_slice()).unwrap();
  assert_eq!(window.version, 1);
  (window, activity)
}

fn has_iteration(window: &Window, iteration: i32) -> bool {
  window.records.iter().any(|bytes| {
    let record = takt_dash_backend::takt_dash::v1::RunLogRecord::decode(bytes.as_slice()).unwrap();
    assert!(record.step.is_empty());
    record.iteration == Some(iteration)
  })
}

fn session_row(step: &str, iteration: i32) -> String {
  session_row_with_tool(step, iteration, "Read")
}

fn session_row_with_tool(step: &str, iteration: i32, tool: &str) -> String {
  format!(
    "{}\n",
    json!({"step":step,"iteration":iteration,"kind":"provider_event","event":{"type":"tool_use","data":{"tool":tool}}})
  )
}

#[tokio::test]
async fn sustained_body_appends_allow_sidecar_records_and_session_activity_to_advance() {
  let (harness, files) = fixture();
  let svc = service(&harness);
  let logs = files.run_dir(SLUG).join("logs");
  let phase = logs.join("phase1-execution");
  std::fs::create_dir(&phase).unwrap();
  let session = phase.join("plan-1-550e8400-e29b-41d4-a716-446655440000.jsonl");
  let sidecar = logs.join("session-provider-events.jsonl");
  let append = |path: &Path| std::fs::OpenOptions::new().create(true).append(true).open(path).unwrap();
  let mut body = append(&files.body_log(SLUG));
  let mut sidecar = append(&sidecar);
  let mut session = append(&session);
  writeln!(sidecar, "{}", json!({"event_type":"tool_use","step":"initial-side","iteration":11})).unwrap();
  session.write_all(session_row("initial-session", 1).as_bytes()).unwrap();
  let (mut cursor, initial_activity) = read(&svc, None).await;
  assert!(has_iteration(&cursor, 11) && initial_activity == 1);
  let mut chunk = vec![b' '; 64 * 1024];
  let row = br#"{"type":"step_start","step":"plan"}"#;
  chunk[..row.len()].copy_from_slice(row);
  *chunk.last_mut().unwrap() = b'\n';
  let mut side_seen = false;
  let mut activity = 0;
  for _ in 0..10 {
    for _ in 0..16 {
      body.write_all(&chunk).unwrap();
    }
    writeln!(sidecar, "{}", json!({"event_type":"tool_use","step":"side-control","iteration":12})).unwrap();
    session.write_all(session_row("session-control", 2).as_bytes()).unwrap();
    let (next, count) = read(&svc, Some(&cursor)).await;
    activity = count;
    side_seen |= has_iteration(&next, 12);
    cursor = next;
  }
  assert!(activity > initial_activity, "session activity starved while the body kept growing");
  assert!(side_seen, "no sidecar record was delivered during ten full body batches");
}

async fn replacement_requires_fresh_epoch(relative: &str, before: &str, after: &str, quiet_before: bool) {
  let (harness, files) = fixture();
  let server = grpc_harness::start_server(&harness).await;
  let path = files.run_dir(SLUG).join("logs").join(relative);
  std::fs::create_dir_all(path.parent().unwrap()).unwrap();
  std::fs::write(&path, before).unwrap();
  let original = a1_updates_wire::poll_run(server.address, SLUG, None).await.unwrap();
  assert!(original.reset && has_iteration(&original, 1));
  if quiet_before {
    let quiet = a1_updates_wire::poll_run(server.address, SLUG, Some((original.epoch, original.next))).await.unwrap();
    assert!(!quiet.reset && quiet.records.is_empty() && quiet.epoch == original.epoch);
  }
  let tmp = path.with_extension("tmp");
  std::fs::write(&tmp, after).unwrap();
  std::fs::rename(tmp, &path).unwrap();
  let replaced = a1_updates_wire::poll_run(server.address, SLUG, Some((original.epoch, original.next))).await.unwrap();
  assert!(has_iteration(&replaced, 2), "the replacement must be visible");
  assert!(replaced.reset && replaced.epoch != original.epoch, "the old cursor resumed across a replaced file");
  assert!(!has_iteration(&replaced, 1));
  let quiet = a1_updates_wire::poll_run(server.address, SLUG, Some((replaced.epoch, replaced.next))).await.unwrap();
  let snapshot = a1_updates_wire::poll_run(server.address, SLUG, None).await.unwrap();
  server.stop().await;
  assert!(!quiet.reset && quiet.records.is_empty());
  assert_eq!((quiet.epoch, quiet.next), (replaced.epoch, replaced.next));
  assert!(snapshot.reset && snapshot.epoch == replaced.epoch && has_iteration(&snapshot, 2));
}

#[tokio::test]
async fn replacing_a_consumed_body_resets_the_window() {
  let row =
    |step: &str, iteration: i32| format!("{}\n", json!({"type":"step_start","step":step,"iteration":iteration}));
  replacement_requires_fresh_epoch("session.jsonl", &row("original", 1), &row("replacement", 2), false).await;
}

#[tokio::test]
async fn replacing_a_consumed_sidecar_resets_the_window() {
  let row =
    |step: &str, iteration: i32| format!("{}\n", json!({"event_type":"tool_use","step":step,"iteration":iteration}));
  replacement_requires_fresh_epoch("session-provider-events.jsonl", &row("original", 1), &row("replacement", 2), false)
    .await;
}

#[tokio::test]
async fn replacing_a_consumed_session_resets_the_window() {
  replacement_requires_fresh_epoch(
    "phase1-execution/plan-1-550e8400-e29b-41d4-a716-446655440000.jsonl",
    &session_row("original", 1),
    &session_row("replacement", 2),
    false,
  )
  .await;
}

#[tokio::test]
async fn a_session_replaced_after_a_quiet_poll_changes_epoch_only_once() {
  replacement_requires_fresh_epoch(
    "phase1-execution/plan-1-550e8400-e29b-41d4-a716-446655440000.jsonl",
    &session_row("original", 1),
    &session_row("replacement", 2),
    true,
  )
  .await;
}

#[tokio::test]
async fn shrinking_a_partially_read_session_restarts_its_records_and_activity() {
  let (harness, files) = fixture();
  let svc = service(&harness);
  let dir = files.run_dir(SLUG).join("logs/phase1-execution");
  std::fs::create_dir(&dir).unwrap();
  let path = dir.join("plan-1-550e8400-e29b-41d4-a716-446655440000.jsonl");
  let original = session_row("original", 1);
  let pending = format!("{original}{}", " ".repeat(2048));
  std::fs::write(&path, &pending).unwrap();
  let (before, activity) = read(&svc, None).await;
  assert!(has_iteration(&before, 1) && activity == 1);
  // Truncate in place. The new EOF is after the old complete row but before
  // the end of the partial row already inspected by both session readers.
  let replacement = session_row("replaced", 2) + &session_row("next", 3);
  assert!(original.len() < replacement.len() && replacement.len() < pending.len());
  std::fs::write(path, replacement).unwrap();
  let (after, activity) = read(&svc, Some(&before)).await;
  assert_eq!(
    (after.reset && after.epoch != before.epoch, has_iteration(&after, 2), has_iteration(&after, 3), activity),
    (true, true, true, 2)
  );
  assert!(!has_iteration(&after, 1));
}

#[test]
fn decoded_body_batch_fits_the_working_budget_before_projection() {
  let (harness, files) = fixture();
  let row = b"{\"type\":\"step_start\",\"step\":\"plan\"}\n";
  // The entire input fits a single batch. Count only initialized Values and map
  // entries that are simultaneously live; exclude all strings' backing buffers,
  // allocator overhead, file names, spare capacity, and the line/chunk buffers.
  std::fs::write(files.body_log(SLUG), row.repeat(MIB / row.len())).unwrap();
  let mut reader = RunLogReader::with_initial_read(
    harness.project_dir().into(),
    harness.project_dir().join("worktrees"),
    takt_dash_backend::run_log::InitialRead::Tail(MIB as u64),
  );
  let batch = reader.read_body_log(&files.run_dir(SLUG));
  assert!(!batch.missing && batch.bytes_read > 0, "valid local input must be inspected");
  let entries: usize = batch.records.iter().filter_map(Value::as_object).map(|m| m.len()).sum();
  let lower_bound = batch.records.len() * std::mem::size_of::<Value>()
    + entries * (std::mem::size_of::<String>() + std::mem::size_of::<Value>());
  assert!(lower_bound <= 2 * MIB, "decoded records alone occupy at least {lower_bound} bytes");
}

// Invoke the handler directly so a client-side or tonic transport timer cannot
// hide the amount of deadline that the handler actually applies to its work.
fn local_deadline_with_queued_worker(client_timeout: Option<&'static str>, elapsed: std::time::Duration) {
  tokio::runtime::Builder::new_current_thread().enable_all().max_blocking_threads(1).build().unwrap().block_on(async {
    let (harness, _) = fixture();
    let service = service(&harness);
    let (started, ready) = tokio::sync::oneshot::channel();
    let (release, held) = std::sync::mpsc::channel();
    let worker = tokio::task::spawn_blocking(move || {
      let _ = started.send(());
      let _ = held.recv();
    });
    ready.await.unwrap();

    let mut request = request(None);
    if let Some(value) = client_timeout {
      request.metadata_mut().insert("grpc-timeout", value.parse().unwrap());
    }
    tokio::time::pause();
    let mut pending = service.get_run_updates(request);
    tokio::select! { biased;
      _ = &mut pending => panic!("local updates completed despite the occupied worker"),
      _ = std::future::ready(()) => {}
    }
    tokio::time::advance(elapsed).await;
    let expired = tokio::select! { biased;
      result = &mut pending => Some(result),
      _ = std::future::ready(()) => None,
    };
    drop(pending);
    tokio::time::resume();
    release.send(()).unwrap();
    worker.await.unwrap();

    let status = expired.expect("the received deadline elapsed while the local worker was queued").unwrap_err();
    assert_eq!(status.code(), tonic::Code::DeadlineExceeded);
    assert!(status.metadata().get("x-takt-dash-failure").is_none(), "local expiry has no upstream classification");
    assert!(harness.recorded_calls().is_empty(), "no upstream call for a local deadline");
  });
}

#[test]
fn queued_local_work_counts_against_the_received_client_deadline() {
  local_deadline_with_queued_worker(Some("5000m"), std::time::Duration::from_secs(6));
}

#[test]
fn queued_local_work_counts_against_the_backend_deadline_without_a_client_limit() {
  local_deadline_with_queued_worker(None, std::time::Duration::from_secs(46));
}

#[tokio::test]
async fn adding_a_body_file_does_not_reset_the_confirmed_generation() {
  let (harness, files) = fixture();
  let service = service(&harness);
  files.append_records(SLUG, &[step_complete_record("confirmed", "coder", 1, "2026-11-30T09:01:00Z")]);
  let (confirmed, _) = read(&service, None).await;
  assert!(confirmed.reset && has_iteration(&confirmed, 1));

  let added = files.run_dir(SLUG).join("logs/another-body.jsonl");
  let line = step_complete_record("from-new-file", "coder", 2, "2026-11-30T09:02:00Z");
  std::fs::write(added, format!("{line}\n")).unwrap();

  let (next, _) = read(&service, Some(&confirmed)).await;
  assert_eq!(
    (next.reset, next.epoch, next.next),
    (false, confirmed.epoch, confirmed.next + 1),
    "discovering a new file is an append in the existing generation"
  );
  assert_eq!(next.records.len(), 1);
  assert!(has_iteration(&next, 2));

  let (snapshot, _) = read(&service, None).await;
  assert_eq!(snapshot.epoch, confirmed.epoch);
  assert!(has_iteration(&snapshot, 1) && has_iteration(&snapshot, 2));
}

#[test]
fn a_previous_directory_walk_does_not_drop_new_sidecar_cursors() {
  let (harness, files) = fixture();
  let run = files.run_dir(SLUG);
  let logs = run.join("logs");
  let mut reader = RunLogReader::new(harness.project_dir().into(), harness.home().into());
  let mut read_page = || {
    reader.begin_input_batch(None);
    let batch = reader.read_session_records(&run);
    reader.end_input_batch();
    batch.records
  };
  let baseline = json!({"type":"step_start","step":"baseline"});
  std::fs::write(logs.join("baseline-provider-events.jsonl"), format!("{baseline}\n")).unwrap();
  assert_eq!(read_page().len(), 1, "establish the old complete directory walk");

  // More than two pages, so there is an intermediate page before the new walk completes.
  let new_files = 130;
  for index in 0..new_files {
    let row = json!({"type":"step_start", "step":format!("fixture-{index}")});
    std::fs::write(logs.join(format!("fixture-{index:03}-provider-events.jsonl")), format!("{row}\n")).unwrap();
  }
  let mut seen = std::collections::BTreeSet::new();
  let mut duplicates = 0;
  for _ in 0..6 {
    for row in read_page() {
      let step = row.record["step"].as_str().unwrap();
      if !seen.insert(step.to_owned()) {
        duplicates += 1;
      }
    }
  }
  assert_eq!(seen.len(), new_files, "all new sidecars advance");
  assert_eq!(duplicates, 0, "a previously complete walk cannot invalidate an already-read live file");
}

#[test]
fn an_older_file_of_the_same_step_can_advance_after_both_files_were_read() {
  use std::{
    fs::FileTimes,
    time::{Duration, UNIX_EPOCH},
  };

  let (harness, files) = fixture();
  let run = files.run_dir(SLUG);
  let phase = run.join("logs/phase1-execution");
  std::fs::create_dir(&phase).unwrap();
  let older = phase.join("plan-1-550e8400-e29b-41d4-a716-446655440001.jsonl");
  let newer = phase.join("plan-2-550e8400-e29b-41d4-a716-446655440002.jsonl");
  let time = UNIX_EPOCH + Duration::from_secs(1_800_000_000);
  for (path, step, modified) in [(&older, "first-older", time), (&newer, "first-newer", time + Duration::from_secs(60))]
  {
    let mut file = std::fs::File::create(path).unwrap();
    let row = json!({"type":"step_start","step":step});
    writeln!(file, "{row}").unwrap();
    file.set_times(FileTimes::new().set_modified(modified)).unwrap();
  }
  let mut reader = RunLogReader::new(harness.project_dir().into(), harness.home().into());
  let mut read_page = || {
    reader.begin_input_batch(None);
    let batch = reader.read_session_records(&run);
    reader.end_input_batch();
    batch.records
  };
  let initial: Vec<_> = (0..2).flat_map(|_| read_page()).map(|row| row.record["step"].clone()).collect();
  assert_eq!(initial, [json!("first-newer"), json!("first-older")], "both files have been selected");

  let mut file = std::fs::OpenOptions::new().append(true).open(&older).unwrap();
  writeln!(file, "{}", json!({"type":"step_complete","step":"older-append"})).unwrap();
  file.set_times(FileTimes::new().set_modified(time + Duration::from_secs(1))).unwrap();
  let observed = (0..6).flat_map(|_| read_page()).filter(|row| row.record["step"] == "older-append").count();
  assert_eq!(observed, 1, "the other file cannot permanently monopolize this step");
}

#[tokio::test]
async fn sustained_session_and_activity_reads_allow_the_body_to_advance() {
  let (harness, files) = fixture();
  let service = service(&harness);
  let phase = files.run_dir(SLUG).join("logs/phase1-execution");
  std::fs::create_dir(&phase).unwrap();
  let mut session = std::fs::File::create(phase.join("plan-1-550e8400-e29b-41d4-a716-446655440000.jsonl")).unwrap();
  session.write_all(session_row("first-session", 1).as_bytes()).unwrap();
  let (mut cursor, initial_activity) = read(&service, None).await;
  assert_eq!(initial_activity, 1, "establish both session cursors before appending");

  files.append_records(SLUG, &[step_complete_record("body-append", "coder", 4, "2026-11-30T09:01:00Z")]);
  let line = session_row("busy-session", 2);
  let stride = 64 * 1024;
  let padded = format!("{}{line}", " ".repeat(stride - line.len()));
  let batch = padded.repeat(MIB / stride);
  let mut body_seen = false;
  let mut last_activity = initial_activity;
  for _ in 0..6 {
    session.write_all(batch.as_bytes()).unwrap();
    let (next, activity) = read(&service, Some(&cursor)).await;
    body_seen |= has_iteration(&next, 4);
    last_activity = activity;
    cursor = next;
  }
  assert!(last_activity > initial_activity, "session activity itself made progress");
  assert!(body_seen, "the body must advance while session and activity reads can each fill a batch");
}

#[tokio::test]
async fn a_single_legacy_detail_reaches_body_records_on_later_directory_pages() {
  use takt_dash_backend::takt_dash::v1::GetRunDetailRequest;

  let (harness, files) = fixture();
  let service = service(&harness);
  let detail = || service.get_run_detail(tonic::Request::new(GetRunDetailRequest { run_slug: SLUG.into() }));
  let initial = detail().await.unwrap().into_inner();
  assert!(initial.step_logs.is_empty(), "the initial workflow start has no completion");

  let logs = files.run_dir(SLUG).join("logs");
  let count: i32 = 65;
  for index in 0..count {
    let completion =
      step_complete_record(&format!("fixture-step-{index}"), "coder", i64::from(index + 1), "2026-11-30T09:01:00Z");
    std::fs::write(logs.join(format!("fixture-{index:02}.jsonl")), format!("{completion}\n")).unwrap();
  }
  let reply = detail().await.unwrap().into_inner();
  assert_eq!(reply.step_logs.len(), count as usize);
  let iterations: std::collections::BTreeSet<_> = reply
    .step_logs
    .iter()
    .map(|step| {
      assert!(step.step_name.is_empty() && step.status.is_empty());
      step.iteration
    })
    .collect();
  assert_eq!(iterations, (1..=count).collect(), "one detail read reaches every file without a second client poll");
}

#[test]
fn a_first_legacy_detail_shares_the_body_budget_across_files() {
  use takt_dash_backend::{domain::RunSlug, run_log::InitialRead, run_progress::ProjectRunLogs};

  let (harness, files) = fixture();
  let run = RunSlug::try_from(SLUG).unwrap();
  let row = format!("{}\n", step_complete_record("plan", "coder", 1, "2026-11-30T09:01:00Z"));
  let stride = 64 * 1024;
  // Valid JSON with whitespace keeps the working set small enough to measure
  // the input limit. Each file can individually fill the initial tail budget.
  let padded = format!("{}{row}", " ".repeat(stride - row.len()));
  let content = padded.repeat(2 * MIB / stride);
  let initial_detail_bytes = || {
    // Same fresh aggregation and tail size as GetRunDetail. The returned
    // measurement excludes the one-byte line boundary check.
    let mut logs = ProjectRunLogs::with_initial_read(harness.project_dir().into(), InitialRead::Tail(MIB as u64 - 1));
    logs.read(&run).unwrap().body_log_bytes_read
  };
  std::fs::write(files.body_log(SLUG), &content).unwrap();
  let single_file_bytes = initial_detail_bytes();
  assert!((MIB as u64 / 2..=MIB as u64).contains(&single_file_bytes), "single-file control");

  std::fs::write(files.run_dir(SLUG).join("logs").join("second-body.jsonl"), &content).unwrap();
  let two_file_bytes = initial_detail_bytes();
  assert!(two_file_bytes <= MIB as u64, "first detail read {two_file_bytes} body bytes across the two files");
}

#[tokio::test]
async fn a_broken_line_after_workflow_start_marks_the_adopted_epoch_as_incomplete() {
  let (harness, files) = fixture();
  let service = service(&harness);
  let mut body = std::fs::OpenOptions::new().append(true).open(files.body_log(SLUG)).unwrap();
  writeln!(body, "ordinary invalid fixture line").unwrap();
  files.append_records(SLUG, &[step_complete_record("after-gap", "coder", 1, "2026-11-30T09:01:00Z")]);

  let (window, _) = read(&service, None).await;
  assert!(window.reset && has_iteration(&window, 1));
  assert!(window.omitted, "a gap after workflow_start belongs to the adopted epoch");
}

#[test]
fn directory_page_replay_obeys_the_input_commit_decision() {
  use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
  };

  let (harness, files) = fixture();
  let run = files.run_dir(SLUG);
  let logs = run.join("logs");
  for index in 0..130 {
    let row = json!({"type":"step_start", "step":format!("fixture-{index}")});
    std::fs::write(logs.join(format!("fixture-{index:03}-provider-events.jsonl")), format!("{row}\n")).unwrap();
  }
  let mut reader = RunLogReader::new(harness.project_dir().into(), harness.home().into());
  let read_page = |reader: &mut RunLogReader| {
    reader.read_session_records(&run).records.into_iter().map(|row| row.record["step"].clone()).collect::<Vec<_>>()
  };

  reader.begin_input_batch(None);
  assert!(!read_page(&mut reader).is_empty());
  assert!(reader.end_input_batch());

  let alive = Arc::new(AtomicBool::new(true));
  let mut proposed = reader.clone();
  proposed.begin_input_batch(Some(alive.clone()));
  let pending_page = read_page(&mut proposed);
  assert!(!pending_page.is_empty());
  alive.store(false, Ordering::SeqCst);
  assert!(!proposed.end_input_batch(), "cancel before the commit decision");
  drop(proposed);

  alive.store(true, Ordering::SeqCst);
  reader.begin_input_batch(Some(alive.clone()));
  assert_eq!(read_page(&mut reader), pending_page);
  assert!(reader.end_input_batch(), "the replay is adopted");
  alive.store(false, Ordering::SeqCst);

  reader.begin_input_batch(None);
  let next_page = read_page(&mut reader);
  assert!(!next_page.is_empty());
  assert!(next_page.iter().all(|step| !pending_page.contains(step)));
  assert!(reader.end_input_batch());
}

#[path = "fixtures/trial2_sessions.rs"]
mod trial2_sessions;
