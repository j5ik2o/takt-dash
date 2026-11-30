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
