//! Admission and data retention must agree throughout the 60-second successful-poll lease.
use std::sync::{
  atomic::{AtomicI64, Ordering},
  Arc,
};

use super::{a1_updates_wire::poll_run, *};

fn local_runs(harness: &GrpcHarness, project: &str, slugs: &[String]) -> RunFixture {
  let files = RunFixture::new(harness.project_cwd(project));
  let at = time("2026-11-30T09:00:00Z");
  let tasks: Vec<_> = slugs.iter().map(|slug| RunTaskLine { run_slug: Some(slug), source_run_slug: None }).collect();
  files.write_tasks(&tasks);
  for slug in slugs {
    files.write_meta(slug, &running_meta("implement", 1, WORKFLOW, "2026-11-30T09:00:00Z"));
    files.append_records(slug, &[workflow_start_record(WORKFLOW)]);
  }
  let runs = slugs.iter().map(|slug| run(slug, "implement", at)).collect();
  harness.store.record_success(project, ProjectSnapshot { runs, ..ProjectSnapshot::empty() }, at);
  files
}

#[tokio::test]
async fn full_v1_project_preserves_admitted_cursors_and_legacy_reads() {
  let harness =
    GrpcHarness::builder().project(project("first", project_dir())).project(project("other", project_dir())).build();
  let slugs: Vec<_> = (1..=33).map(|n| format!("first-{n}")).collect();
  let files = local_runs(&harness, "first", &slugs);
  local_runs(&harness, "other", &["other-1".into()]);
  let tick = Arc::new(AtomicI64::new(time("2026-11-30T09:00:00Z").timestamp()));
  let clock = tick.clone();
  let server = grpc_harness::start_server_at(
    &harness,
    Arc::new(move || DateTime::from_timestamp(clock.load(Ordering::SeqCst), 0).unwrap()),
  )
  .await;
  let address = server.address;
  let mut cursors = Vec::new();
  for slug in &slugs[..32] {
    let first = poll_run(address, slug, None).await.expect("admit v1");
    assert!(first.version == 1 && first.reset && first.records.len() == 1);
    cursors.push((first.epoch, first.next));
  }

  let overflow = &slugs[32];
  let mut legacy = client(address).await;
  let v0 = updates(&mut legacy, overflow, None).await;
  assert!(v0.reset && v0.lines.len() == 1);
  assert!(!v0.lines[0].text.is_empty());
  let detail = legacy
    .get_run_detail(GetRunDetailRequest { run_slug: overflow.clone() })
    .await
    .expect("legacy detail")
    .into_inner();
  assert_eq!(detail.log_tail, v0.lines[0].text);
  let append = step_complete_record("plan", "architect", 1, "2026-11-30T09:01:00Z");
  files.append_records(overflow, std::slice::from_ref(&append));
  let delta = updates(&mut legacy, overflow, Some(next_cursor(&v0, None))).await;
  assert!(!delta.reset && delta.epoch == v0.epoch && delta.lines.len() == 1);
  assert_eq!(delta.lines[0].sequence, v0.lines[0].sequence + 1);
  assert!(poll_run(address, overflow, None).await.is_err_and(|s| s.code() == tonic::Code::ResourceExhausted));
  let separate = poll_run(address, "other-1", None).await.expect("other project has its own slots");
  assert!(separate.version == 1 && separate.reset && separate.records.len() == 1);

  // Touching a 33rd run via a legacy RPC (or a rejected admission) must leave the
  // previously admitted readers able to continue, whether or not a row arrived.
  files.append_records(&slugs[0], &[append]);
  let mut changed = Vec::new();
  for (index, (epoch, after)) in cursors.into_iter().enumerate() {
    let window = poll_run(address, &slugs[index], Some((epoch, after))).await.expect("protected v1 cursor");
    let appended = usize::from(index == 0);
    if (window.reset, window.epoch, window.next, window.records.len())
      != (false, epoch, after + appended as i64, appended)
    {
      changed.push(index + 1);
    }
  }
  tick.fetch_add(61, Ordering::SeqCst);
  let expired = poll_run(address, overflow, None).await.expect("admission after lease expiry");
  server.stop().await;
  assert!(expired.reset && expired.version == 1 && expired.records.len() == 2);
  assert!(changed.is_empty(), "protected v1 runs that lost their cursor after legacy reads: {changed:?}");
}

#[tokio::test]
async fn remote_and_local_readers_use_the_same_project_admission_limit() {
  let mut state = remote_run_state();
  state["boundedStepLogs"] = json!({});
  state["runs"]["run-1"]["stepLogs"] = json!([{"index":0,"step":"plan","iteration":1,"status":"done"}]);
  let harness =
    GrpcHarness::builder().single_project(project("first", project_dir()), server_meta(), state).http_read().build();
  let locals: Vec<_> = (1..=32).map(|n| format!("local-{n}")).collect();
  local_runs(&harness, "first", &locals);
  let at = time("2026-11-30T09:00:00Z");
  let runs = locals.iter().map(String::as_str).chain(["run-1"]).map(|slug| run(slug, "plan", at)).collect();
  harness.store.record_success("first", ProjectSnapshot { runs, ..ProjectSnapshot::empty() }, at);
  let tick = Arc::new(AtomicI64::new(at.timestamp()));
  let clock = tick.clone();
  let server = grpc_harness::start_server_at(
    &harness,
    Arc::new(move || DateTime::from_timestamp(clock.load(Ordering::SeqCst), 0).unwrap()),
  )
  .await;
  for slug in &locals[..31] {
    assert_eq!(poll_run(server.address, slug, None).await.unwrap().records.len(), 1);
  }
  let remote = poll_run(server.address, "run-1", None).await.unwrap();
  assert_eq!(remote.records.len(), 1);
  let overflow = poll_run(server.address, &locals[31], None).await.unwrap_err();
  assert_eq!(overflow.code(), tonic::Code::ResourceExhausted);

  // Renew the remote lease alone. After the earlier local leases expire a
  // local run can enter, and the remote viewer can continue on its old epoch.
  tick.fetch_add(50, Ordering::SeqCst);
  let cursor = Some((remote.epoch, remote.next));
  let renewed = poll_run(server.address, "run-1", cursor).await.unwrap();
  assert!(!renewed.reset && renewed.records.is_empty());
  tick.fetch_add(11, Ordering::SeqCst);
  assert_eq!(poll_run(server.address, &locals[31], None).await.unwrap().records.len(), 1);
  let protected = poll_run(server.address, "run-1", cursor).await.unwrap();
  assert!(!protected.reset && protected.records.is_empty());
  assert_eq!((protected.epoch, protected.next), (remote.epoch, remote.next));
  server.stop().await;
}

fn healthy_remote_runs(slugs: &[String]) -> Value {
  let mut state = json!({"runs": {}});
  for slug in slugs {
    state["runs"][slug] = json!({"runSlug":slug,"stepLogs":[{"index":0,"step":"plan","iteration":1}]});
  }
  state
}

async fn mixed_project(count: usize) -> (GrpcHarness, grpc_harness::RunningServer, Arc<AtomicI64>, Vec<String>) {
  mixed_project_with_locals(count, &["local-1".into()]).await
}

async fn mixed_project_with_locals(
  count: usize,
  locals: &[String],
) -> (GrpcHarness, grpc_harness::RunningServer, Arc<AtomicI64>, Vec<String>) {
  let slugs: Vec<_> = (0..count).map(|n| format!("remote-{n}")).collect();
  let at = time("2026-11-30T09:00:00Z");
  let harness = mixed_project_harness(&slugs, locals, at);
  let tick = Arc::new(AtomicI64::new(at.timestamp()));
  let clock = tick.clone();
  let server = grpc_harness::start_server_at(
    &harness,
    Arc::new(move || DateTime::from_timestamp(clock.load(Ordering::SeqCst), 0).unwrap()),
  )
  .await;
  (harness, server, tick, slugs)
}

fn mixed_project_harness(remotes: &[String], locals: &[String], at: DateTime<Utc>) -> GrpcHarness {
  let state = healthy_remote_runs(remotes);
  let harness =
    GrpcHarness::builder().single_project(project("first", project_dir()), server_meta(), state).http_read().build();
  local_runs(&harness, "first", locals);
  let runs = remotes.iter().chain(locals).map(|slug| run(slug, "plan", at)).collect();
  harness.store.record_success("first", ProjectSnapshot { runs, ..ProjectSnapshot::empty() }, at);
  harness
}

#[tokio::test]
async fn admitting_a_local_window_replaces_the_oldest_unprotected_remote_window() {
  let (_harness, server, tick, slugs) = mixed_project(32).await;
  let oldest = poll_run(server.address, &slugs[0], None).await.unwrap();
  assert_eq!(oldest.records.len(), 1);
  tick.fetch_add(10, Ordering::SeqCst);
  for slug in &slugs[1..] {
    assert_eq!(poll_run(server.address, slug, None).await.unwrap().records.len(), 1);
  }

  // Exactly one lease has expired. The local window must occupy that slot.
  tick.fetch_add(51, Ordering::SeqCst);
  assert_eq!(poll_run(server.address, "local-1", None).await.unwrap().records.len(), 1);
  tick.fetch_add(61, Ordering::SeqCst);
  let reread = poll_run(server.address, &slugs[0], Some((oldest.epoch, oldest.next))).await.unwrap();
  server.stop().await;
  assert_ne!(reread.epoch, oldest.epoch, "the local admission must retire the sole eligible remote generation");
  assert!(reread.reset && reread.records.len() == 1);
}

async fn assert_remote_reentry_after_local_admissions(local_count: usize) {
  let locals: Vec<_> = (1..=local_count).map(|n| format!("local-{n}")).collect();
  let (_harness, server, tick, remotes) = mixed_project_with_locals(1, &locals).await;
  let remote = &remotes[0];
  let initial = poll_run(server.address, remote, None).await.unwrap();
  assert!(!initial.tail_unconfirmed);
  super::a1_remote_tail::assert_tail(&initial, 0, false);

  // Fill the other 31 slots ten seconds later. At t=61 the remote is the only
  // expired lease, so the next successful local admission must evict it.
  tick.fetch_add(10, Ordering::SeqCst);
  for slug in &locals[..31] {
    let window = poll_run(server.address, slug, None).await.unwrap();
    assert!(window.reset && window.records.len() == 1);
  }
  tick.fetch_add(51, Ordering::SeqCst);
  for slug in &locals[31..] {
    let window = poll_run(server.address, slug, None).await.unwrap();
    assert!(window.reset && window.records.len() == 1);
    tick.fetch_add(61, Ordering::SeqCst);
  }

  let reopened = poll_run(server.address, remote, Some((initial.epoch, initial.next))).await.unwrap();
  server.stop().await;
  assert_eq!(
    (reopened.epoch != initial.epoch, reopened.reset, !reopened.tail_unconfirmed, reopened.records.len()),
    (true, true, true, 1),
    "reopening the evicted remote after {local_count} local admissions must reset to the confirmed row"
  );
  super::a1_remote_tail::assert_tail(&reopened, 0, false);
}

#[tokio::test]
async fn remote_reentry_after_32_local_admissions_resets_to_the_confirmed_row() {
  assert_remote_reentry_after_local_admissions(32).await;
}

#[tokio::test]
async fn remote_reentry_after_96_local_admissions_resets_to_the_confirmed_row() {
  assert_remote_reentry_after_local_admissions(96).await;
}

enum AdmissionAction {
  Cancel,
  FinishAfterReentryStarts,
}

#[tokio::test]
async fn cancelling_an_admission_cannot_restore_a_retired_remote_epoch() {
  tokio::spawn(check_retirement(AdmissionAction::Cancel)).await.unwrap();
}

#[tokio::test]
async fn completing_an_admission_preserves_the_reentering_readers_new_epoch() {
  tokio::spawn(check_retirement(AdmissionAction::FinishAfterReentryStarts)).await.unwrap();
}

async fn check_retirement(action: AdmissionAction) {
  use std::{future::poll_fn, task::Poll};

  use prost::Message;
  use takt_dash_backend::takt_dash::v1::takt_dash_service_server::TaktDashService;

  use super::a1_updates_wire::{v1_request, Window};

  let remote = "remote-0".to_owned();
  let locals: Vec<_> = (1..=64).map(|n| format!("local-{n}")).collect();
  let at = time("2026-11-30T09:00:00Z");
  let harness = mixed_project_harness(std::slice::from_ref(&remote), &locals, at);
  let tick = Arc::new(AtomicI64::new(at.timestamp()));
  let clock = tick.clone();
  let (_stop, shutdown) = tokio::sync::watch::channel(false);
  let service = grpc_harness::service_with_clock(
    &harness,
    Arc::new(move || DateTime::from_timestamp(clock.load(Ordering::SeqCst), 0).unwrap()),
    shutdown,
  );

  let read = |slug: &str| service.get_run_updates(tonic::Request::new(v1_request(slug)));
  let initial = read(&remote).await.unwrap().into_inner();
  let initial = Window::decode(initial.encode_to_vec().as_slice()).unwrap();
  super::a1_remote_tail::assert_tail(&initial, 0, false);

  // The 32nd local admission retires the remote. All 63 completed admissions
  // below must stand even if the next caller cancels.
  tick.fetch_add(10, Ordering::SeqCst);
  for (index, slug) in locals[..63].iter().enumerate() {
    if index == 31 {
      tick.fetch_add(51, Ordering::SeqCst);
    }
    let window = read(slug).await.unwrap().into_inner();
    assert!(window.reset);
    if index >= 31 {
      tick.fetch_add(61, Ordering::SeqCst);
    }
  }

  // A spawned task has a finite cooperative budget. At zero budget the first
  // cooperative lock in this RPC yields even when uncontended. We own the
  // future, so scheduling the task again cannot resume the RPC on its own.
  let mut admission = read(&locals[63]);
  while tokio::task::coop::has_budget_remaining() {
    tokio::task::consume_budget().await;
  }
  assert!(poll_fn(|cx| Poll::Ready(admission.as_mut().poll(cx))).await.is_pending());
  tokio::task::yield_now().await;

  let mut request = v1_request(&remote);
  request.epoch = Some(initial.epoch);
  request.after_sequence = Some(initial.next);
  let mut following = service.get_run_updates(tonic::Request::new(request));
  let reopened = match action {
    | AdmissionAction::Cancel => {
      drop(admission);
      following.await
    },
    | AdmissionAction::FinishAfterReentryStarts => {
      // Start the follower while the first RPC is suspended. A correct
      // implementation may serialize both requests or let the reader finish.
      let reply = poll_once(&mut following).await;
      let (admitted, follower) = tokio::join!(admission, async {
        match reply {
          | Some(result) => result,
          | None => following.await,
        }
      });
      assert!(admitted.unwrap().into_inner().reset);
      follower
    },
  }
  .unwrap()
  .into_inner();
  let reopened = Window::decode(reopened.encode_to_vec().as_slice()).unwrap();
  assert_ne!(reopened.epoch, initial.epoch, "the remote was already retired by a completed admission");
  assert!(!reopened.tail_unconfirmed);
  super::a1_remote_tail::assert_tail(&reopened, 0, false);

  let mut continuation = v1_request(&remote);
  continuation.epoch = Some(reopened.epoch);
  continuation.after_sequence = Some(reopened.next);
  let next = service.get_run_updates(tonic::Request::new(continuation)).await.unwrap().into_inner();
  let next = Window::decode(next.encode_to_vec().as_slice()).unwrap();
  assert!(!next.reset && !next.tail_unconfirmed && next.records.is_empty());
  assert_eq!((next.epoch, next.next), (reopened.epoch, reopened.next));
}

#[tokio::test]
async fn admitting_a_remote_window_replaces_the_only_expired_local_window() {
  let (_harness, server, tick, slugs) = mixed_project(32).await;
  let oldest = poll_run(server.address, "local-1", None).await.unwrap();
  assert!(oldest.reset && oldest.records.len() == 1);
  tick.fetch_add(10, Ordering::SeqCst);
  for slug in &slugs[..31] {
    let window = poll_run(server.address, slug, None).await.unwrap();
    assert!(!window.tail_unconfirmed && window.records.len() == 1);
  }
  tick.fetch_add(51, Ordering::SeqCst);
  let newcomer = poll_run(server.address, &slugs[31], None).await.unwrap();
  assert!(newcomer.reset && !newcomer.tail_unconfirmed && newcomer.records.len() == 1);
  tick.fetch_add(61, Ordering::SeqCst);
  let retired = poll_run(server.address, "local-1", Some((oldest.epoch, oldest.next))).await.unwrap();
  server.stop().await;
  assert!(retired.reset && retired.records.len() == 1 && retired.epoch != oldest.epoch);
}

#[tokio::test]
async fn one_new_window_only_evicts_the_oldest_of_two_expired_windows() {
  let (_harness, server, tick, slugs) = mixed_project(32).await;
  let oldest = poll_run(server.address, &slugs[0], None).await.unwrap();
  tick.fetch_add(2, Ordering::SeqCst);
  let second = poll_run(server.address, &slugs[1], None).await.unwrap();
  tick.fetch_add(8, Ordering::SeqCst);
  for slug in &slugs[2..] {
    assert_eq!(poll_run(server.address, slug, None).await.unwrap().records.len(), 1);
  }
  tick.fetch_add(53, Ordering::SeqCst);
  assert_eq!(poll_run(server.address, "local-1", None).await.unwrap().records.len(), 1);
  let kept = poll_run(server.address, &slugs[1], Some((second.epoch, second.next))).await.unwrap();
  assert_eq!((kept.reset, kept.epoch, kept.next, kept.records.len()), (false, second.epoch, second.next, 0));
  tick.fetch_add(61, Ordering::SeqCst);
  let retired = poll_run(server.address, &slugs[0], Some((oldest.epoch, oldest.next))).await.unwrap();
  server.stop().await;
  assert!(retired.reset && retired.epoch != oldest.epoch);
}

async fn existing_window_survives_admission(remote_count: usize, admit_new: bool) {
  let (_harness, server, tick, slugs) = mixed_project(remote_count).await;
  let oldest = poll_run(server.address, &slugs[0], None).await.unwrap();
  tick.fetch_add(10, Ordering::SeqCst);
  let mut saved = None;
  for slug in &slugs[1..] {
    let reply = poll_run(server.address, slug, None).await.unwrap();
    assert_eq!(reply.records.len(), 1);
    saved = Some((reply.epoch, reply.next));
  }
  tick.fetch_add(51, Ordering::SeqCst);
  if admit_new {
    assert_eq!(poll_run(server.address, "local-1", None).await.unwrap().records.len(), 1);
  } else {
    let continuing = poll_run(server.address, slugs.last().unwrap(), saved).await.unwrap();
    assert!(!continuing.reset && saved == Some((continuing.epoch, continuing.next)));
  }
  let kept = poll_run(server.address, &slugs[0], Some((oldest.epoch, oldest.next))).await.unwrap();
  server.stop().await;
  assert_eq!((kept.reset, kept.epoch, kept.next, kept.records.len()), (false, oldest.epoch, oldest.next, 0));
}

#[tokio::test]
async fn reentering_an_existing_window_at_capacity_does_not_evict_any_window() {
  existing_window_survives_admission(32, false).await;
}

#[tokio::test]
async fn using_the_free_slot_does_not_evict_an_expired_window() {
  existing_window_survives_admission(31, true).await;
}

#[tokio::test]
async fn eight_full_remote_projects_admit_a_ninth_without_evicting_a_protected_window() {
  let at = time("2026-11-30T09:00:00Z");
  let mut builder = GrpcHarness::builder();
  let mut state = json!({"boundedStepLogs":{}, "runs":{}});
  let mut projects = Vec::new();
  for index in 0..9 {
    let name = format!("project-{index}");
    builder = builder.project(project(&name, project_dir()));
    let count = if index == 8 { 1 } else { 32 };
    let slugs: Vec<_> = (0..count).map(|n| format!("remote-{index}-{n}")).collect();
    for slug in &slugs {
      state["runs"][slug] = json!({"runSlug":slug, "stepLogs":[{"index":0,"step":"plan","iteration":1}]});
    }
    projects.push((name, slugs));
  }
  let harness = builder.http_read().build();
  harness.rewrite_state(state);
  for (name, slugs) in &projects {
    let runs = slugs.iter().map(|slug| run(slug, "plan", at)).collect();
    harness.store.record_success(name, ProjectSnapshot { runs, ..ProjectSnapshot::empty() }, at);
  }
  let server = grpc_harness::start_server_at(&harness, Arc::new(move || at)).await;
  let mut protected = Vec::new();
  for (_, slugs) in &projects[..8] {
    for slug in slugs {
      let first = poll_run(server.address, slug, None).await.unwrap();
      assert!(first.reset && !first.tail_unconfirmed && first.records.len() == 1);
      protected.push((slug, (first.epoch, first.next)));
    }
  }
  assert_eq!(protected.len(), 256);
  let admitted = poll_run(server.address, &projects[8].1[0], None).await.unwrap();
  assert!(admitted.reset && !admitted.tail_unconfirmed && admitted.records.len() == 1);
  assert_eq!(admitted.last_success_at, Some(proto_timestamp(at)));
  for (slug, cursor) in protected {
    let kept = poll_run(server.address, slug, Some(cursor)).await.unwrap();
    assert!(!kept.reset && !kept.tail_unconfirmed && kept.records.is_empty());
    assert_eq!((kept.epoch, kept.next), cursor);
  }
  server.stop().await;
}

#[tokio::test]
async fn a_cold_failure_shares_its_error_then_yields_the_only_unleased_slot() {
  let (harness, server, tick, slugs) = mixed_project(32).await;
  let mut confirmed = Vec::new();
  for slug in &slugs[..31] {
    let window = poll_run(server.address, slug, None).await.unwrap();
    assert!(window.reset && window.records.len() == 1);
    confirmed.push((window.epoch, window.next));
  }
  let cold = &slugs[31];
  let calls = || {
    harness
      .http_recorded_calls()
      .iter()
      .filter(|call| call["name"] == "takt_get_run" && call["arguments"]["runSlug"] == *cold)
      .count()
  };
  harness.rewrite_state(json!({"httpStatus":{"takt_get_run":503}}));
  let failure = poll_run(server.address, cold, None).await.unwrap_err();
  assert_eq!(failure.code(), tonic::Code::Unavailable);
  assert_eq!(failure.metadata().get("x-takt-dash-failure").unwrap(), "upstream-failed");
  assert_eq!(calls(), 1);
  tick.fetch_add(9, Ordering::SeqCst);
  harness.rewrite_state(healthy_remote_runs(&slugs));
  let shared = poll_run(server.address, cold, None).await.unwrap_err();
  assert_eq!((shared.code(), shared.message()), (failure.code(), failure.message()));
  assert_eq!(shared.metadata().get("x-takt-dash-failure"), failure.metadata().get("x-takt-dash-failure"));
  assert_eq!(calls(), 1);
  tick.fetch_add(2, Ordering::SeqCst);
  let admission = poll_run(server.address, "local-1", None).await;
  for (slug, cursor) in slugs.iter().zip(confirmed) {
    let kept = poll_run(server.address, slug, Some(cursor)).await.unwrap();
    assert_eq!((kept.reset, kept.epoch, kept.next, kept.records.len()), (false, cursor.0, cursor.1, 0));
  }
  server.stop().await;
  let newcomer = admission.expect("the first failure has no successful lease and its 10-second share has expired");
  assert!(newcomer.reset && newcomer.records.len() == 1);
}

async fn poll_once<F: std::future::Future + Unpin>(request: &mut F) -> Option<F::Output> {
  tokio::select! {
    biased;
    reply = request => Some(reply),
    _ = std::future::ready(()) => None,
  }
}

#[test]
fn concurrent_reentry_after_eviction_resets_both_readers_to_one_new_epoch() {
  use takt_dash_backend::takt_dash::v1::takt_dash_service_server::TaktDashService;

  // Each executor has one blocking worker. Hold the first reader's worker and
  // fence the second worker's queued file operations before releasing the first.
  let executor = || tokio::runtime::Builder::new_current_thread().enable_all().max_blocking_threads(1).build().unwrap();
  let first_executor = executor();
  let other_executor = executor();
  let harness = GrpcHarness::builder().project(project("first", project_dir())).build();
  let slugs: Vec<_> = (0..33).map(|i| format!("local-{i}")).collect();
  local_runs(&harness, "first", &slugs);
  let tick = Arc::new(AtomicI64::new(time("2026-11-30T09:00:00Z").timestamp()));
  let clock = tick.clone();
  let (_stop, shutdown) = tokio::sync::watch::channel(false);
  let service = grpc_harness::service_with_clock(
    &harness,
    Arc::new(move || DateTime::from_timestamp(clock.load(Ordering::SeqCst), 0).unwrap()),
    shutdown,
  );
  let read = |slug: &str, cursor: Option<(i64, i64)>| {
    let mut req = super::a1_updates_wire::v1_request(slug);
    (req.epoch, req.after_sequence) = cursor.unzip();
    service.get_run_updates(tonic::Request::new(req))
  };
  let retired = other_executor.block_on(async {
    use prost::Message;
    let local = read(&slugs[0], None).await.unwrap().into_inner();
    let original = super::a1_updates_wire::Window::decode(local.encode_to_vec().as_slice()).unwrap();
    assert!(original.reset && original.records.len() == 1);
    tick.fetch_add(10, Ordering::SeqCst);
    for slug in &slugs[1..32] {
      assert!(read(slug, None).await.unwrap().into_inner().reset);
    }
    tick.fetch_add(51, Ordering::SeqCst);
    // Only the first run is eligible when this replacement completes.
    assert!(read(&slugs[32], None).await.unwrap().into_inner().reset);
    tick.fetch_add(61, Ordering::SeqCst);
    (original.epoch, original.next)
  });
  let (release, hold) = std::sync::mpsc::channel();
  let (started, ready) = tokio::sync::oneshot::channel();
  let blocker = first_executor.spawn_blocking(move || {
    started.send(()).unwrap();
    let _ = hold.recv();
  });
  first_executor.block_on(ready).unwrap();
  let mut first = read(&slugs[0], Some(retired));
  let first_reply = first_executor.block_on(poll_once(&mut first));
  let mut second = read(&slugs[0], Some(retired));
  let early = other_executor.block_on(async {
    let early = poll_once(&mut second).await;
    tokio::task::spawn_blocking(|| ()).await.unwrap();
    early
  });
  release.send(()).unwrap();
  let (first, second) = std::thread::scope(|scope| {
    let first = scope.spawn(|| first_reply.unwrap_or_else(|| first_executor.block_on(first)).unwrap().into_inner());
    let second = early.unwrap_or_else(|| other_executor.block_on(second)).unwrap().into_inner();
    (first.join().unwrap(), second)
  });
  first_executor.block_on(blocker).unwrap();
  assert!(first.reset && first.epoch != retired.0, "first tab resumed the retired generation");
  assert!(second.reset && second.epoch != retired.0, "second tab resumed the retired generation");
  assert_eq!(first.epoch, second.epoch, "both tabs read the same unchanged run after its single eviction");
}

enum ColdPoll {
  Removed,
  Unconfirmed,
  Cancelled,
}

async fn check_unleased_admission(cold: ColdPoll) {
  use takt_dash_backend::takt_dash::v1::takt_dash_service_server::TaktDashService;

  let at = time("2026-11-30T09:00:00Z");
  let locals: Vec<_> = (0..33).map(|i| format!("local-{i}")).collect();
  let remote = "cold-remote".to_owned();
  let harness = mixed_project_harness(std::slice::from_ref(&remote), &locals, at);
  let tick = Arc::new(AtomicI64::new(at.timestamp()));
  let clock = tick.clone();
  let (_stop, shutdown) = tokio::sync::watch::channel(false);
  let service = grpc_harness::service_with_clock(
    &harness,
    Arc::new(move || DateTime::from_timestamp(clock.load(Ordering::SeqCst), 0).unwrap()),
    shutdown,
  );
  let read = |slug: &str| service.get_run_updates(tonic::Request::new(super::a1_updates_wire::v1_request(slug)));
  let mut cursors = Vec::new();
  for slug in &locals[..31] {
    let confirmed = read(slug).await.unwrap().into_inner();
    assert!(confirmed.reset && confirmed.records.len() == 1);
    cursors.push((confirmed.epoch, confirmed.next_sequence));
  }
  match cold {
    | ColdPoll::Removed => {
      let files = RunFixture::new(harness.project_cwd("first"));
      std::fs::remove_dir_all(files.run_dir(&locals[31])).unwrap();
      let removed = read(&locals[31]).await.unwrap().into_inner();
      assert!(removed.logs_removed && removed.last_success_at.is_none());
    },
    | ColdPoll::Unconfirmed => {
      let malformed = json!({"runSlug":remote,"stepLogs":[],"stepLogPage":{
        "collection":"stepLogs","offset":0,"totalCount":1,"returnedCount":1,"nextOffset":null
      }});
      harness.rewrite_state(json!({"rpcReplies":{"takt_get_run":{"result":{
        "content":[{"type":"text","text":malformed.to_string()}]
      }}}}));
      let held = read(&remote).await.unwrap().into_inner();
      assert!(held.tail_unconfirmed && held.last_success_at.is_none());
    },
    | ColdPoll::Cancelled => {
      let dir = tempfile::tempdir().unwrap();
      let trace = dir.path().join("pages.jsonl");
      let mut state = healthy_remote_runs(std::slice::from_ref(&remote));
      state["timeline"] = json!(trace);
      state["holdPage"] = json!({"name":"takt_get_run","offset":0});
      harness.rewrite_state(state.clone());
      let mut in_flight = read(&remote);
      tokio::select! {
        _ = &mut in_flight => panic!("the cold acquisition completed before its page was released"),
        _ = super::a1_remote_tail::wait_for_page(&trace, 0, &["start"]) => {}
      }
      assert_eq!(read(&locals[32]).await.unwrap_err().code(), tonic::Code::ResourceExhausted);
      drop(in_flight);
      state.as_object_mut().unwrap().remove("holdPage");
      harness.rewrite_state(state);
      super::a1_remote_tail::wait_for_page(&trace, 0, &["end", "cancel"]).await;
    },
  }
  // Past a cold retry interval but still inside every confirmed viewer's lease.
  tick.fetch_add(11, Ordering::SeqCst);
  let admission = read(&locals[32]).await;
  for (slug, (epoch, after)) in locals.iter().zip(cursors) {
    let mut req = super::a1_updates_wire::v1_request(slug);
    req.epoch = Some(epoch);
    req.after_sequence = Some(after);
    let kept = service.get_run_updates(tonic::Request::new(req)).await.unwrap().into_inner();
    assert!(!kept.reset && kept.records.is_empty());
    assert_eq!((kept.epoch, kept.next_sequence), (epoch, after));
  }
  let newcomer = admission.expect("the unreferenced slot without a successful poll is reusable").into_inner();
  assert!(newcomer.reset && !newcomer.tail_unconfirmed && newcomer.records.len() == 1);
}

#[tokio::test]
async fn unleased_admission_after_removed_logs() {
  check_unleased_admission(ColdPoll::Removed).await;
}

#[tokio::test]
async fn unleased_admission_after_unconfirmed_tail() {
  check_unleased_admission(ColdPoll::Unconfirmed).await;
}

#[tokio::test]
async fn unleased_admission_after_last_reader_cancels() {
  check_unleased_admission(ColdPoll::Cancelled).await;
}

#[tokio::test]
async fn published_failure_survives_waiter_departure_after_the_success_lease_expires() {
  use std::task::{Context, Wake, Waker};

  use takt_dash_backend::takt_dash::v1::takt_dash_service_server::TaktDashService;

  struct Published(tokio::sync::Notify);
  impl Wake for Published {
    fn wake(self: Arc<Self>) {
      self.0.notify_one();
    }
  }
  let remotes = vec!["remote".to_owned()];
  let locals: Vec<_> = (0..32).map(|n| format!("local-{n}")).collect();
  let at = time("2026-11-30T09:00:00Z");
  let harness = mixed_project_harness(&remotes, &locals, at);
  let tick = Arc::new(AtomicI64::new(at.timestamp()));
  let clock = tick.clone();
  let (_stop, shutdown) = tokio::sync::watch::channel(false);
  let svc = grpc_harness::service_with_clock(
    &harness,
    Arc::new(move || DateTime::from_timestamp(clock.load(Ordering::SeqCst), 0).unwrap()),
    shutdown,
  );
  let read = |slug: &str| svc.get_run_updates(tonic::Request::new(super::a1_updates_wire::v1_request(slug)));
  assert_eq!(read("remote").await.unwrap().get_ref().records.len(), 1);
  tick.fetch_add(61, Ordering::SeqCst);
  for slug in &locals[..31] {
    assert!(read(slug).await.unwrap().get_ref().reset);
  }

  let dir = tempfile::tempdir().unwrap();
  let trace = dir.path().join("pages.jsonl");
  let mut state = healthy_remote_runs(&remotes);
  state["timeline"] = json!(trace);
  state["holdPage"] = json!({"name":"takt_get_run","offset":0});
  harness.rewrite_state(state.clone());
  let mut pending = read("remote");
  tokio::select! {
    _ = &mut pending => panic!("the upstream page is held"),
    _ = super::a1_remote_tail::wait_for_page(&trace,0,&["start"]) => {}
  }
  // Replace the waiter's waker while the upstream reply is still held. Once the
  // job publishes its result, drop the waiter without polling it to completion.
  let published = Arc::new(Published(tokio::sync::Notify::new()));
  let waker = Waker::from(published.clone());
  assert!(pending.as_mut().poll(&mut Context::from_waker(&waker)).is_pending());
  state.as_object_mut().unwrap().remove("holdPage");
  state["isError"] = json!(["takt_get_run"]);
  harness.rewrite_state(state);
  tokio::time::timeout(std::time::Duration::from_secs(4), published.0.notified())
    .await
    .expect("published upstream result");
  drop(pending);

  let calls = || harness.http_recorded_calls().iter().filter(|c| c["name"] == "takt_get_run").count();
  assert_eq!(calls(), 2);
  harness.rewrite_state(healthy_remote_runs(&remotes));
  tick.fetch_add(9, Ordering::SeqCst);
  // A later reader must not have to collect the failure to protect this slot.
  let during = read(&locals[31]).await;
  assert!(
    during.is_err_and(|s| s.code() == tonic::Code::ResourceExhausted),
    "the only expired success lease is protected for ten seconds after failure"
  );

  let shared = read("remote").await.unwrap_err();
  assert_eq!(shared.metadata().get("x-takt-dash-failure").unwrap(), "upstream-failed");
  assert_eq!(calls(), 2, "the confirmed failure is still shared");
  tick.fetch_add(1, Ordering::SeqCst);
  let after = read(&locals[31]).await.unwrap();
  assert!(after.get_ref().reset);
}
