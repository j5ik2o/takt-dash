//! #80 A1. Exercise GetRunUpdates v1 against the paginated stdio fixture.
use std::{
  net::SocketAddr,
  sync::{
    atomic::{AtomicI64, Ordering},
    Arc,
  },
  time::Duration,
};

use super::{
  a1_updates_wire::{poll_run, Window},
  *,
};

const RUN: &str = "run-1";

fn rows(count: usize, long: bool) -> Value {
  let base = time("2026-01-01T00:00:00Z");
  Value::Array(
    (0..count)
      .map(|i| {
        json!({
          "index": i,
          "step": if long && i >= 50 { format!("plan{}", "x".repeat(480)) } else { "plan".into() },
          "status": "done",
          "timestamp": (base + chrono::Duration::seconds(i as i64)).to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
          "iteration": i + 1,
        })
      })
      .collect(),
  )
}

fn page_state(count: usize, long: bool) -> Value {
  let mut state = remote_run_state();
  state["runs"][RUN]["stepLogs"] = rows(count, long);
  state["boundedStepLogs"] = json!({});
  state
}

fn terminal_preview_state(count: usize) -> Value {
  let mut state = page_state(count, false);
  state["runs"][RUN]["stepLogs"][count - 1]["step"] = json!("s".repeat(4096));
  state
}

fn mark_terminal_preview_compacted(state: &mut Value, offset: usize) {
  // TAKT 0.77.0 groups the actual shortened fields by path at the root.
  // The fixture carries the already-shortened row and leaves the page metadata intact.
  state["boundedStepLogs"]["atOffset"][offset.to_string()] = json!({
    "omissions": [{ "path": "stepLogs[].step", "totalBytes": 80_001, "returnedBytes": 4096 }],
  });
}

async fn mock_page(client: &mut takt_dash_backend::mcp::McpClient, offset: usize, limit: usize) -> Value {
  let text = client
    .call_tool(
      "takt_get_run",
      json!({
        "cwd": "/synthetic/project", "runSlug": RUN, "view": "summary", "offset": offset, "limit": limit,
      }),
    )
    .await
    .unwrap_or_else(|_| panic!("mock summary RPC"));
  serde_json::from_str(&text).expect("mock summary JSON")
}

#[tokio::test]
async fn mock_matches_count_and_byte_limited_pages() {
  let dir = tempfile::tempdir().unwrap();
  let path = dir.path().join("state.json");
  let mut upstream = mock_client(mock_config(dir.path(), &path, None));
  for (long, at_seventy) in [(false, 50), (true, 21)] {
    std::fs::write(&path, page_state(120, long).to_string()).unwrap();
    for (offset, limit, n) in [(0, 50, 50), (70, 50, at_seventy), (119, 1, 1)] {
      let response = mock_page(&mut upstream, offset, limit).await;
      let page = &response["stepLogPage"];
      let logs = response["stepLogs"].as_array().unwrap();
      assert_eq!(page["totalCount"], 120);
      assert_eq!(page["offset"], offset);
      assert_eq!(page["returnedCount"], n);
      assert_eq!(logs.len(), n);
      assert_eq!(logs.last().unwrap()["index"], offset + n - 1);
      assert_eq!(page["nextOffset"], if offset + n == 120 { Value::Null } else { json!(offset + n) });
      assert_eq!(page["truncated"], true);
      assert!(response.get("truncated").is_none(), "ordinary pagination has no root compaction");
    }
  }
  let mut compact = terminal_preview_state(1);
  mark_terminal_preview_compacted(&mut compact, 0);
  std::fs::write(&path, compact.to_string()).unwrap();
  let response = mock_page(&mut upstream, 0, 50).await;
  assert!(response["stepLogPage"]["truncated"] == false && response["stepLogPage"]["nextOffset"].is_null());
  assert_eq!(response["stepLogs"][0]["step"].as_str().unwrap().len(), 4096);
  assert_eq!(response["truncated"], true);
  assert_eq!(response["omittedDetails"], 0);
  assert_eq!(
    response["omissions"],
    json!([{ "path": "stepLogs[].step", "totalBytes": 80_001, "returnedBytes": 4096 }])
  );
  upstream.shutdown().await;
}

async fn poll(address: SocketAddr) -> Result<Window, tonic::Status> {
  poll_run(address, RUN, None).await
}

fn positions(harness: &GrpcHarness) -> Vec<(u64, u64)> {
  harness
    .recorded_calls()
    .into_iter()
    .filter(|c| c.name == "takt_get_run")
    .map(|c| {
      assert!(c.arguments["runSlug"] == RUN && c.arguments["view"].as_str().unwrap_or("summary") == "summary");
      (c.arguments["offset"].as_u64().unwrap_or(0), c.arguments["limit"].as_u64().unwrap_or(50))
    })
    .collect()
}

// Decode the actual record using the repository proto when v1 becomes available.
// Its iteration identifies the upstream row even when its step name is redacted.
pub(super) fn assert_tail(window: &Window, index: usize, omitted: bool) {
  use std::{
    io::Write,
    process::{Command, Stdio},
  };
  assert_eq!(window.version, 1, "GetRunUpdates must negotiate v1 before the window can be checked");
  assert!(window.reset && window.omitted == omitted && window.next == window.oldest && window.next > 0);
  assert_eq!(window.records.len(), 1, "only the confirmed terminal page belongs in the reset");
  let proto = Path::new(env!("CARGO_MANIFEST_DIR")).join("../proto");
  let mut decoder = Command::new("protoc")
    .current_dir(proto)
    .args(["-I.", "--decode=takt_dash.v1.RunLogRecord", "taktdash.proto"])
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .spawn()
    .expect("protoc");
  decoder.stdin.take().unwrap().write_all(&window.records[0]).unwrap();
  let output = decoder.wait_with_output().unwrap();
  assert!(output.status.success(), "decode RunLogRecord with the application schema");
  let record = std::str::from_utf8(&output.stdout).unwrap();
  let expected = format!("iteration: {}", index + 1);
  assert!(record.lines().any(|field| field == expected), "public record identifies upstream index {index}");
}

async fn stable_tail(long: bool) {
  let harness = seeded_remote_harness();
  harness.rewrite_state(page_state(120, long));
  let server = start_server(&harness).await;
  let reply = poll(server.address).await.expect("remote updates");
  server.stop().await;
  assert_eq!(positions(&harness), [(0, 50), (119, 1)], "summary calls (offset, limit)");
  assert_tail(&reply, 119, true);
}

#[tokio::test]
async fn short_120_confirms_index_119_in_two_calls() {
  stable_tail(false).await;
}

#[tokio::test]
async fn byte_limited_120_confirms_index_119_in_two_calls() {
  stable_tail(true).await;
}

#[derive(Clone, Copy)]
enum Change {
  Offset,
  ReturnedCount,
  Index,
  Grow,
  Shrink,
}

impl Change {
  fn at_second_page(self) -> Value {
    match self {
      | Self::Offset => json!({"page": {"offset": 118, "totalCount": 121, "nextOffset": 120}}),
      | Self::ReturnedCount => json!({"page": {"returnedCount": 2, "totalCount": 121, "nextOffset": 120}}),
      | Self::Index => {
        let mut records = rows(121, true);
        records[119]["index"] = json!(118);
        json!({"stepLogs": records})
      },
      | Self::Grow | Self::Shrink => json!({"stepLogs": rows(self.final_count(), true)}),
    }
  }

  fn final_count(self) -> usize {
    match self {
      | Self::Grow => 122,
      | Self::Shrink => 117,
      | _ => 120,
    }
  }
}

#[tokio::test]
async fn mock_supplies_inconsistent_and_out_of_range_terminal_pages() {
  let dir = tempfile::tempdir().unwrap();
  let path = dir.path().join("state.json");
  let mut upstream = mock_client(mock_config(dir.path(), &path, None));
  for change in [Change::Offset, Change::ReturnedCount, Change::Index, Change::Grow, Change::Shrink] {
    let mut state = page_state(120, true);
    state["boundedStepLogs"]["atOffset"]["119"] = change.at_second_page();
    std::fs::write(&path, state.to_string()).unwrap();
    assert_eq!(mock_page(&mut upstream, 0, 50).await["stepLogPage"]["totalCount"], 120);
    let second = mock_page(&mut upstream, 119, 1).await;
    let page = &second["stepLogPage"];
    let rows = second["stepLogs"].as_array().unwrap();
    match change {
      | Change::Offset => assert!(page["offset"] == 118 && rows[0]["index"] == 119 && page["totalCount"] == 121),
      | Change::ReturnedCount => assert!(page["returnedCount"] == 2 && rows.len() == 1 && page["totalCount"] == 121),
      | Change::Index => assert!(page["totalCount"] == 121 && rows[0]["index"] == 118),
      | Change::Grow => assert!(page["totalCount"] == 122 && page["nextOffset"] == 120 && rows[0]["index"] == 119),
      | Change::Shrink => assert!(page["totalCount"] == 117 && page["nextOffset"].is_null() && rows.is_empty()),
    }
  }
  upstream.shutdown().await;
}

// Advance both the injected wall clock and Tokio's monotonic clock between completed
// requests. Do not auto-advance time while an actual stdio mock is handling an RPC.
async fn next_cycle(clock: &AtomicI64) {
  clock.fetch_add(11, Ordering::SeqCst);
  tokio::time::pause();
  tokio::time::advance(Duration::from_secs(11)).await;
  tokio::time::resume();
}

async fn preserve_then_recover(change: Change) {
  let harness = seeded_remote_harness();
  harness.rewrite_state(page_state(1, false));
  let clock = Arc::new(AtomicI64::new(time("2026-11-30T00:00:00Z").timestamp()));
  let now = clock.clone();
  let server = grpc_harness::start_server_at(
    &harness,
    Arc::new(move || DateTime::from_timestamp(now.load(Ordering::SeqCst), 0).unwrap()),
  )
  .await;
  let confirmed = poll(server.address).await.expect("first confirmed poll");
  assert_tail(&confirmed, 0, false);
  let mut changing = page_state(120, true);
  changing["boundedStepLogs"]["atOffset"]["119"] = change.at_second_page();
  harness.rewrite_state(changing);
  next_cycle(&clock).await;
  let before = positions(&harness).len();
  let held = poll(server.address).await;
  assert_eq!(&positions(&harness)[before..], [(0, 50), (119, 1)]);
  let held = held.expect("a mismatched page returns the previously confirmed window");
  assert!(held.reset && held.tail_unconfirmed && held.records == confirmed.records);
  assert_eq!(held.last_success_at, confirmed.last_success_at);
  assert_eq!(
    (held.version, held.epoch, held.oldest, held.next, held.omitted),
    (confirmed.version, confirmed.epoch, confirmed.oldest, confirmed.next, confirmed.omitted)
  );
  let final_count = change.final_count();
  harness.rewrite_state(page_state(final_count, true));
  next_cycle(&clock).await;
  let before = positions(&harness).len();
  let (first, second) = tokio::join!(poll(server.address), poll(server.address));
  let recovered = first.expect("stable next cycle");
  let other_viewer = second.expect("second viewer on the same cycle");
  assert!(other_viewer == recovered, "both viewers receive the same confirmed window");
  server.stop().await;
  assert_eq!(
    &positions(&harness)[before..],
    [((final_count - 1) as u64, 1)],
    "both viewers share one hint revalidation"
  );
  assert_tail(&recovered, final_count - 1, true);
  assert_ne!(confirmed.epoch, recovered.epoch, "unconfirmed history requires a fresh epoch");
}

#[tokio::test]
async fn offset_mismatch_holds_the_window_until_recovery() {
  preserve_then_recover(Change::Offset).await;
}

#[tokio::test]
async fn count_mismatch_holds_the_window_until_recovery() {
  preserve_then_recover(Change::ReturnedCount).await;
}

#[tokio::test]
async fn index_mismatch_does_not_replace_the_valid_total_hint() {
  preserve_then_recover(Change::Index).await;
}

#[tokio::test]
async fn growth_between_pages_holds_the_window_until_recovery() {
  preserve_then_recover(Change::Grow).await;
}

#[tokio::test]
async fn shrink_between_pages_holds_the_window_until_recovery() {
  preserve_then_recover(Change::Shrink).await;
}

// Observe the existing HTTP mock's page lifecycle. Its end/cancel event is the
// release barrier; elapsed time never grants permission to advance the test.
pub(super) async fn wait_for_page(trace: &Path, offset: u64, phases: &[&str]) {
  tokio::time::timeout(Duration::from_secs(4), async {
    loop {
      let log = std::fs::read_to_string(trace).unwrap_or_default();
      if log
        .split_terminator('\n')
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .any(|e| e["name"] == "takt_get_run" && e["offset"] == offset && phases.iter().any(|p| e["phase"] == *p))
      {
        return;
      }
      tokio::time::sleep(Duration::from_millis(5)).await;
    }
  })
  .await
  .expect("HTTP mock page lifecycle event");
}

async fn cancel_last_reader(held_offset: u64) {
  use prost::Message;
  use takt_dash_backend::takt_dash::v1::takt_dash_service_server::TaktDashService;

  let trace_dir = tempfile::tempdir().unwrap();
  let trace = trace_dir.path().join("pages.jsonl");
  let mut state = page_state(120, false);
  state["timeline"] = json!(trace);
  state["holdPage"] = json!({"name":"takt_get_run","offset":held_offset});
  let harness = GrpcHarness::builder()
    .single_project(project("takt-dash", project_dir()), server_meta(), state.clone())
    .http_read()
    .build();
  let now = time("2026-11-30T09:00:00Z");
  harness.store.record_success(
    "takt-dash",
    ProjectSnapshot { runs: vec![run(RUN, "plan", now)], ..ProjectSnapshot::empty() },
    now,
  );
  let (_stop, shutdown) = tokio::sync::watch::channel(false);
  let service = grpc_harness::service_with_clock(&harness, Arc::new(move || now), shutdown);
  let poll = || service.get_run_updates(tonic::Request::new(super::a1_updates_wire::v1_request(RUN)));
  let mut abandoned = poll();
  tokio::select! {
    _ = &mut abandoned => panic!("poll finished before the held page was released"),
    _ = wait_for_page(&trace, held_offset, &["start"]) => {}
  }
  drop(abandoned);
  state.as_object_mut().unwrap().remove("holdPage");
  harness.rewrite_state(state);
  wait_for_page(&trace, held_offset, &["end", "cancel"]).await;

  // Same clock and run, different upstream tail. A cached late result or
  // failure from the abandoned request would suppress this fresh acquisition.
  harness.rewrite_state(page_state(1, false));
  let reply = poll().await.expect("fresh poll after departure").into_inner();
  let fresh = Window::decode(reply.encode_to_vec().as_slice()).unwrap();
  assert_tail(&fresh, 0, false);
  let reused = poll().await.expect("reuse the new success").into_inner();
  assert!(Window::decode(reused.encode_to_vec().as_slice()).unwrap() == fresh);
  let offsets: Vec<_> = harness
    .http_recorded_calls()
    .iter()
    .filter(|call| call["name"] == "takt_get_run")
    .map(|call| call["arguments"]["offset"].as_u64().unwrap_or(0))
    .collect();
  let expected = if held_offset == 0 { vec![0, 0] } else { vec![0, held_offset, 0] };
  assert_eq!(offsets, expected, "only the interrupted pages and one fresh acquisition");
}

#[tokio::test]
async fn last_reader_leaving_on_the_first_page_does_not_start_the_next_page() {
  cancel_last_reader(0).await;
}

#[tokio::test]
async fn last_reader_leaving_on_the_terminal_page_does_not_publish_its_window() {
  cancel_last_reader(119).await;
}

#[tokio::test]
async fn transport_failure_is_shared_for_ten_seconds_without_replacing_the_last_success() {
  let valid = page_state(1, false);
  let harness = GrpcHarness::builder()
    .single_project(project("takt-dash", project_dir()), server_meta(), valid.clone())
    .http_read()
    .build();
  let at = time("2026-11-30T09:00:00Z");
  harness.store.record_success(
    "takt-dash",
    ProjectSnapshot { runs: vec![run(RUN, "plan", at)], ..ProjectSnapshot::empty() },
    at,
  );
  let tick = Arc::new(AtomicI64::new(at.timestamp()));
  let clock = tick.clone();
  let server = grpc_harness::start_server_at(
    &harness,
    Arc::new(move || DateTime::from_timestamp(clock.load(Ordering::SeqCst), 0).unwrap()),
  )
  .await;
  let calls = || harness.http_recorded_calls().iter().filter(|call| call["name"] == "takt_get_run").count();
  let success = poll(server.address).await.unwrap();
  assert!(!success.tail_unconfirmed && success.records.len() == 1);
  assert_eq!(success.last_success_at, Some(proto_timestamp(at)));
  tick.fetch_add(11, Ordering::SeqCst);
  let mut fault = valid.clone();
  fault["httpStatus"] = json!({"takt_get_run": 503});
  harness.rewrite_state(fault);
  let first = poll(server.address).await.unwrap_err();
  assert_eq!(first.code(), tonic::Code::Unavailable);
  assert_eq!(first.metadata().get("x-takt-dash-failure").unwrap(), "upstream-failed");
  assert_eq!(calls(), 2);

  // The next real page cannot confirm the tail. Seeing the transport error
  // while this page is installed distinguishes reuse from another upstream call.
  let mut invalid = valid;
  invalid["runs"][RUN]["stepLogs"][0]["index"] = json!(7);
  harness.rewrite_state(invalid);
  tick.fetch_add(9, Ordering::SeqCst);
  let shared = poll(server.address).await.unwrap_err();
  assert_eq!((shared.code(), shared.message()), (first.code(), first.message()));
  assert_eq!(shared.metadata().get("x-takt-dash-failure"), first.metadata().get("x-takt-dash-failure"));
  assert_eq!(calls(), 2);

  tick.fetch_add(1, Ordering::SeqCst);
  let held = poll(server.address).await.unwrap();
  assert_eq!(calls(), 3);
  assert!(held.tail_unconfirmed);
  assert_eq!((held.epoch, held.next), (success.epoch, success.next));
  assert_eq!(held.records, success.records);
  assert_eq!(held.last_success_at, success.last_success_at);
  server.stop().await;
}

#[tokio::test]
async fn remote_eviction_skips_the_oldest_page_in_flight() {
  use takt_dash_backend::takt_dash::v1::takt_dash_service_server::TaktDashService;

  let trace_dir = tempfile::tempdir().unwrap();
  let trace = trace_dir.path().join("pages.jsonl");
  let slugs: Vec<_> = (0..32).map(|n| format!("remote-{n}")).collect();
  let mut state = page_state(120, false);
  state["timeline"] = json!(trace);
  state["holdPage"] = json!({"name":"takt_get_run","offset":119});
  for slug in &slugs {
    state["runs"][slug] = json!({"runSlug":slug,"stepLogs":rows(1, false)});
  }
  let harness = GrpcHarness::builder()
    .single_project(project("first", project_dir()), server_meta(), state.clone())
    .http_read()
    .build();
  let at = time("2026-11-30T09:00:00Z");
  let runs = slugs.iter().map(String::as_str).chain([RUN]).map(|slug| run(slug, "plan", at)).collect();
  harness.store.record_success("first", ProjectSnapshot { runs, ..ProjectSnapshot::empty() }, at);
  let tick = Arc::new(AtomicI64::new(at.timestamp()));
  let clock = tick.clone();
  let (_stop, shutdown) = tokio::sync::watch::channel(false);
  let service = grpc_harness::service_with_clock(
    &harness,
    Arc::new(move || DateTime::from_timestamp(clock.load(Ordering::SeqCst), 0).unwrap()),
    shutdown,
  );
  let read = |slug: &str| service.get_run_updates(tonic::Request::new(super::a1_updates_wire::v1_request(slug)));
  let mut pending = read(RUN);
  tokio::select! {
    _ = &mut pending => panic!("terminal page completed before release"),
    _ = wait_for_page(&trace, 119, &["start"]) => {}
  }
  tick.fetch_add(1, Ordering::SeqCst);
  let victim_epoch = read(&slugs[0]).await.unwrap().into_inner().epoch;
  tick.fetch_add(1, Ordering::SeqCst);
  for slug in &slugs[1..31] {
    assert!(read(slug).await.unwrap().into_inner().epoch > 0);
  }
  assert_eq!(read(&slugs[31]).await.unwrap_err().code(), tonic::Code::ResourceExhausted);
  tick.fetch_add(61, Ordering::SeqCst);
  assert!(read(&slugs[31]).await.unwrap().into_inner().epoch > 0);
  state.as_object_mut().unwrap().remove("holdPage");
  harness.rewrite_state(state);

  let confirmed = pending.await.unwrap().into_inner();
  let again = read(RUN).await.unwrap().into_inner();
  assert!(confirmed.epoch > 0);
  assert_eq!(again, confirmed);
  let fetched = harness.http_recorded_calls();
  assert_eq!(fetched.iter().filter(|call| call["arguments"]["runSlug"] == RUN).count(), 2);
  assert_ne!(read(&slugs[0]).await.unwrap().into_inner().epoch, victim_epoch);
}

#[tokio::test]
async fn empty_terminal_page_requires_an_explicit_null_next_offset() {
  let page = json!({"runSlug": RUN, "stepLogs": [], "stepLogPage": {
    "collection":"stepLogs", "offset":0, "totalCount":0, "returnedCount":0
  }});
  let state = |page: &Value| {
    json!({"rpcReplies":{"takt_get_run":{"result":{
      "content":[{"type":"text","text":page.to_string()}]
    }}}})
  };
  let harness = GrpcHarness::builder()
    .single_project(project("first", project_dir()), server_meta(), state(&page))
    .http_read()
    .build();
  let at = time("2026-11-30T09:00:00Z");
  harness.store.record_success(
    "first",
    ProjectSnapshot { runs: vec![run(RUN, "plan", at)], ..ProjectSnapshot::empty() },
    at,
  );
  let tick = Arc::new(AtomicI64::new(at.timestamp()));
  let clock = tick.clone();
  let server = grpc_harness::start_server_at(
    &harness,
    Arc::new(move || DateTime::from_timestamp(clock.load(Ordering::SeqCst), 0).unwrap()),
  )
  .await;
  let missing = poll(server.address).await.unwrap();
  assert!(missing.tail_unconfirmed && missing.last_success_at.is_none());
  let mut explicit = page;
  explicit["stepLogPage"]["nextOffset"] = Value::Null;
  harness.rewrite_state(state(&explicit));
  next_cycle(&tick).await;
  let empty = poll(server.address).await.unwrap();
  assert!(!empty.tail_unconfirmed && empty.reset && empty.records.is_empty() && empty.last_success_at.is_some());
  assert_eq!((empty.oldest, empty.next), (1, 0));
  let limits: Vec<_> = harness
    .http_recorded_calls()
    .into_iter()
    .filter(|c| c["name"] == "takt_get_run")
    .map(|c| c["arguments"]["limit"].as_u64().unwrap())
    .collect();
  assert_eq!(limits, [50, 50], "a malformed empty page supplies no total for a one-row retry");
  server.stop().await;
}

async fn clocked_tail_server(harness: &GrpcHarness, tick: &Arc<AtomicI64>) -> grpc_harness::RunningServer {
  let clock = tick.clone();
  grpc_harness::start_server_at(
    harness,
    Arc::new(move || DateTime::from_timestamp(clock.load(Ordering::SeqCst), 0).unwrap()),
  )
  .await
}

#[tokio::test]
async fn confirmed_tail_rechecks_the_previous_terminal_index_first() {
  let harness = seeded_remote_harness();
  harness.rewrite_state(page_state(3, false));
  let tick = Arc::new(AtomicI64::new(time("2026-11-30T09:00:00Z").timestamp()));
  let server = clocked_tail_server(&harness, &tick).await;
  let first = poll(server.address).await.unwrap();
  assert!(first.reset && !first.tail_unconfirmed && first.records.len() == 3);
  assert_eq!(positions(&harness), [(0, 50)]);
  next_cycle(&tick).await;
  let next = poll_run(server.address, RUN, Some((first.epoch, first.next))).await.unwrap();
  server.stop().await;
  assert!(!next.reset && !next.tail_unconfirmed && next.records.is_empty());
  assert_eq!((next.epoch, next.next), (first.epoch, first.next));
  assert_eq!(positions(&harness), [(0, 50), (2, 50)]);
}

#[tokio::test]
async fn compacted_terminal_row_does_not_reconfirm_the_existing_remote_window() {
  let harness = seeded_remote_harness();
  let mut state = terminal_preview_state(3);
  harness.rewrite_state(state.clone());
  let tick = Arc::new(AtomicI64::new(time("2026-11-30T09:00:00Z").timestamp()));
  let server = clocked_tail_server(&harness, &tick).await;
  let first = poll(server.address).await.unwrap();
  assert!(first.version == 1 && first.reset && first.records.len() == 3 && !first.tail_unconfirmed);

  // At offset 2 the normal response has stepLogPage.truncated=true because it
  // contains one of three records. That does not prevent a same-tail confirmation.
  next_cycle(&tick).await;
  let confirmed = poll(server.address).await.unwrap();
  assert!(!confirmed.tail_unconfirmed && confirmed.records == first.records);
  assert_eq!((confirmed.epoch, confirmed.oldest, confirmed.next), (first.epoch, first.oldest, first.next));
  assert!(confirmed.last_success_at.as_ref().unwrap().seconds > first.last_success_at.as_ref().unwrap().seconds);

  // The wire row now represents only a preview, though it looks exactly like
  // the previously confirmed row. Only the root compaction metadata changes.
  mark_terminal_preview_compacted(&mut state, 2);
  harness.rewrite_state(state);
  next_cycle(&tick).await;
  let held = poll_run(server.address, RUN, Some((confirmed.epoch, confirmed.next))).await.unwrap();
  server.stop().await;
  assert_eq!(positions(&harness), [(0, 50), (2, 50), (2, 50)]);
  assert_eq!(
    (
      held.tail_unconfirmed,
      held.records == confirmed.records,
      (held.epoch, held.oldest, held.next, held.omitted)
        == (confirmed.epoch, confirmed.oldest, confirmed.next, confirmed.omitted),
      held.last_success_at == confirmed.last_success_at,
    ),
    (true, true, true, true),
    "compacted recheck indicates unconfirmed, retains records and position, and preserves freshness"
  );
}

#[tokio::test]
async fn a_shorter_preview_alone_does_not_replace_the_existing_remote_window() {
  let harness = seeded_remote_harness();
  let mut original = terminal_preview_state(1);
  mark_terminal_preview_compacted(&mut original, 0);
  harness.rewrite_state(original);
  let tick = Arc::new(AtomicI64::new(time("2026-11-30T09:00:00Z").timestamp()));
  let server = clocked_tail_server(&harness, &tick).await;
  let confirmed = poll(server.address).await.unwrap();
  assert!(confirmed.reset && !confirmed.tail_unconfirmed && confirmed.records.len() == 1);

  // The same source row can have a shorter preview when other parts of
  // the response grow. Its returned prefix is not a new row identity.
  let mut shorter = terminal_preview_state(1);
  shorter["runs"][RUN]["stepLogs"][0]["step"] = json!("s".repeat(2048));
  shorter["boundedStepLogs"]["atOffset"]["0"] = json!({
    "omissions": [{ "path": "stepLogs[].step", "totalBytes": 80_001, "returnedBytes": 2048 }],
  });
  harness.rewrite_state(shorter);
  next_cycle(&tick).await;
  let held = poll_run(server.address, RUN, Some((confirmed.epoch, confirmed.next))).await.unwrap();
  server.stop().await;
  assert_eq!(positions(&harness), [(0, 50), (0, 50)]);
  assert_eq!(
    (
      held.tail_unconfirmed,
      held.records == confirmed.records,
      (held.epoch, held.oldest, held.next) == (confirmed.epoch, confirmed.oldest, confirmed.next),
      held.last_success_at == confirmed.last_success_at,
    ),
    (true, true, true, true),
    "preview length alone is not a confirmed change of the terminal row"
  );
}

#[tokio::test]
async fn compacted_remote_terminal_row_with_valid_position_is_usable_on_first_read() {
  let harness = seeded_remote_harness();
  let mut state = terminal_preview_state(1);
  mark_terminal_preview_compacted(&mut state, 0);
  harness.rewrite_state(state);
  let tick = Arc::new(AtomicI64::new(time("2026-11-30T09:00:00Z").timestamp()));
  let server = clocked_tail_server(&harness, &tick).await;
  let reply = poll(server.address).await.unwrap();
  server.stop().await;

  assert_eq!(positions(&harness), [(0, 50)]);
  assert!(reply.version == 1 && reply.reset && !reply.tail_unconfirmed && reply.epoch > 0);
  assert_eq!((reply.oldest, reply.next, reply.records.len()), (1, 1, 1));
  assert!(reply.records[0].len() <= 16 * 1024, "publish only a bounded record");
  assert!(reply.last_success_at.is_some());
}

#[tokio::test]
async fn a_confirmed_empty_tail_changes_epoch_only_when_the_history_changes() {
  let harness = seeded_remote_harness();
  harness.rewrite_state(page_state(1, false));
  let tick = Arc::new(AtomicI64::new(time("2026-11-30T09:00:00Z").timestamp()));
  let server = clocked_tail_server(&harness, &tick).await;
  let original = poll(server.address).await.unwrap();
  assert_tail(&original, 0, false);
  next_cycle(&tick).await;
  harness.rewrite_state(page_state(0, false));
  let empty = poll_run(server.address, RUN, Some((original.epoch, original.next))).await.unwrap();
  assert!(empty.reset && !empty.tail_unconfirmed && empty.records.is_empty() && empty.epoch != original.epoch);
  assert_eq!((empty.oldest, empty.next), (1, 0));
  next_cycle(&tick).await;
  let again = poll_run(server.address, RUN, Some((empty.epoch, empty.next))).await.unwrap();
  server.stop().await;
  assert!(!again.tail_unconfirmed && again.records.is_empty() && again.next == 0);
  assert!(again.last_success_at.unwrap().seconds > empty.last_success_at.unwrap().seconds);
  assert_eq!((again.reset, again.epoch), (false, empty.epoch));
}

#[tokio::test]
async fn revalidated_hint_preserves_the_confirmed_window_and_starts_sharing_at_completion() {
  let mut state = page_state(3, false);
  let harness = GrpcHarness::builder()
    .single_project(project("first", project_dir()), server_meta(), state.clone())
    .http_read()
    .build();
  let at = time("2026-11-30T09:00:00Z");
  harness.store.record_success(
    "first",
    ProjectSnapshot { runs: vec![run(RUN, "plan", at)], ..ProjectSnapshot::empty() },
    at,
  );
  let tick = Arc::new(AtomicI64::new(at.timestamp()));
  let server = clocked_tail_server(&harness, &tick).await;
  let confirmed = poll(server.address).await.unwrap();
  assert_eq!(confirmed.records.len(), 3);
  assert_eq!(confirmed.last_success_at, Some(proto_timestamp(at)));
  next_cycle(&tick).await;
  let mut inconsistent = state.clone();
  inconsistent["runs"][RUN]["stepLogs"][2]["index"] = json!(9);
  harness.rewrite_state(inconsistent);
  let held = poll(server.address).await.unwrap();
  assert!(
    held.tail_unconfirmed && held.records == confirmed.records && held.last_success_at == confirmed.last_success_at
  );

  next_cycle(&tick).await;
  let dir = tempfile::tempdir().unwrap();
  let trace = dir.path().join("pages.jsonl");
  // The one-row hint sees the original terminal row, never the changed prefix.
  state["runs"][RUN]["stepLogs"][0]["step"] = json!("unseen");
  state["timeline"] = json!(trace);
  state["holdPage"] = json!({"name":"takt_get_run","offset":2});
  harness.rewrite_state(state.clone());
  let pending = poll(server.address);
  tokio::pin!(pending);
  tokio::select! {
    _ = &mut pending => panic!("the one-row hint returned before release"),
    _ = wait_for_page(&trace, 2, &["start"]) => {}
  }
  tick.fetch_add(7, Ordering::SeqCst);
  let completed = tick.load(Ordering::SeqCst);
  state.as_object_mut().unwrap().remove("holdPage");
  harness.rewrite_state(state);
  let renewed = pending.await.unwrap();
  assert!(!renewed.tail_unconfirmed && renewed.records == confirmed.records);
  assert_eq!(
    (renewed.epoch, renewed.oldest, renewed.next, renewed.omitted),
    (confirmed.epoch, confirmed.oldest, confirmed.next, confirmed.omitted)
  );
  let calls = || harness.http_recorded_calls().iter().filter(|call| call["name"] == "takt_get_run").count();
  let before = calls();
  tick.fetch_add(9, Ordering::SeqCst);
  let shared = poll(server.address).await.unwrap();
  server.stop().await;
  assert_eq!((renewed.last_success_at.unwrap().seconds, calls() - before), (completed, 0));
  assert_eq!(shared, renewed);
}

#[tokio::test]
async fn confirmed_long_tail_rechecks_its_terminal_index_and_keeps_the_same_window() {
  let harness = seeded_remote_harness();
  harness.rewrite_state(page_state(120, true));
  let tick = Arc::new(AtomicI64::new(time("2026-11-30T09:00:00Z").timestamp()));
  let server = clocked_tail_server(&harness, &tick).await;
  let confirmed = poll(server.address).await.unwrap();
  assert_tail(&confirmed, 119, true);
  assert_eq!(positions(&harness), [(0, 50), (119, 1)]);

  next_cycle(&tick).await;
  let before = positions(&harness).len();
  let renewed = poll(server.address).await.unwrap();
  server.stop().await;
  assert!(!renewed.tail_unconfirmed && renewed.records == confirmed.records);
  assert_eq!(
    (renewed.epoch, renewed.oldest, renewed.next, renewed.omitted),
    (confirmed.epoch, confirmed.oldest, confirmed.next, confirmed.omitted)
  );
  assert!(renewed.last_success_at.unwrap().seconds > confirmed.last_success_at.unwrap().seconds);
  assert_eq!(&positions(&harness)[before..], [(119, 50)], "begin at the confirmed terminal index");
}

#[tokio::test]
async fn a_confirmed_short_tail_that_grew_uses_at_most_two_calls_in_the_next_group() {
  let harness = seeded_remote_harness();
  harness.rewrite_state(page_state(3, false));
  let tick = Arc::new(AtomicI64::new(time("2026-11-30T09:00:00Z").timestamp()));
  let server = clocked_tail_server(&harness, &tick).await;
  let confirmed = poll(server.address).await.unwrap();
  assert!(confirmed.reset && !confirmed.tail_unconfirmed && confirmed.records.len() == 3);
  assert_eq!(positions(&harness), [(0, 50)]);

  harness.rewrite_state(page_state(120, true));
  next_cycle(&tick).await;
  let before = positions(&harness).len();
  let reset = poll_run(server.address, RUN, Some((confirmed.epoch, confirmed.next))).await.unwrap();
  server.stop().await;
  assert!(!reset.tail_unconfirmed);
  assert_ne!(reset.epoch, confirmed.epoch);
  assert_tail(&reset, 119, true);
  assert_eq!(
    &positions(&harness)[before..],
    [(2, 50), (119, 1)],
    "the previous terminal probe and the verified total determine the two calls"
  );
}

#[tokio::test]
async fn regenerated_long_tail_adopts_its_valid_terminal_page_without_a_third_call() {
  let harness = seeded_remote_harness();
  let mut fixture = page_state(120, true);
  harness.rewrite_state(fixture.clone());
  let tick = Arc::new(AtomicI64::new(time("2026-11-30T09:00:00Z").timestamp()));
  let server = clocked_tail_server(&harness, &tick).await;
  let confirmed = poll(server.address).await.unwrap();
  assert_tail(&confirmed, 119, true);

  fixture["runs"][RUN]["stepLogs"][119]["step"] = json!("changed-terminal-step");
  fixture["runs"][RUN]["stepLogs"][119]["timestamp"] = json!("2026-12-01T09:30:00Z");
  harness.rewrite_state(fixture);
  next_cycle(&tick).await;
  let before = positions(&harness).len();
  let changed = poll_run(server.address, RUN, Some((confirmed.epoch, confirmed.next))).await.unwrap();
  server.stop().await;
  assert!(!changed.tail_unconfirmed);
  assert_ne!(changed.epoch, confirmed.epoch);
  assert_ne!(changed.records, confirmed.records);
  assert_tail(&changed, 119, true);
  assert_eq!(
    &positions(&harness)[before..],
    [(119, 50)],
    "the first validated terminal page is enough for a reset from the new history"
  );
}

#[tokio::test]
async fn a_confirmed_tail_that_shrunk_uses_its_verified_total_for_the_second_call() {
  let harness = seeded_remote_harness();
  harness.rewrite_state(page_state(120, true));
  let tick = Arc::new(AtomicI64::new(time("2026-11-30T09:00:00Z").timestamp()));
  let server = clocked_tail_server(&harness, &tick).await;
  let confirmed = poll(server.address).await.unwrap();
  assert_tail(&confirmed, 119, true);

  harness.rewrite_state(page_state(117, true));
  next_cycle(&tick).await;
  let before = positions(&harness).len();
  let reset = poll_run(server.address, RUN, Some((confirmed.epoch, confirmed.next))).await.unwrap();
  server.stop().await;
  assert!(!reset.tail_unconfirmed && reset.epoch != confirmed.epoch);
  assert_tail(&reset, 116, true);
  assert_eq!(&positions(&harness)[before..], [(119, 50), (116, 1)]);
}

#[tokio::test]
async fn an_invalid_probe_cannot_spend_a_third_call_or_replace_the_confirmed_window() {
  let harness = seeded_remote_harness();
  harness.rewrite_state(page_state(120, true));
  let tick = Arc::new(AtomicI64::new(time("2026-11-30T09:00:00Z").timestamp()));
  let server = clocked_tail_server(&harness, &tick).await;
  let confirmed = poll(server.address).await.unwrap();
  assert_tail(&confirmed, 119, true);

  let mut invalid = page_state(120, true);
  invalid["boundedStepLogs"]["atOffset"]["119"] = json!({"page":{"offset":118}});
  harness.rewrite_state(invalid);
  next_cycle(&tick).await;
  let before = positions(&harness).len();
  let held = poll(server.address).await.unwrap();
  server.stop().await;
  assert!(held.tail_unconfirmed && held.records == confirmed.records);
  assert_eq!(
    (held.epoch, held.oldest, held.next, held.omitted, held.last_success_at),
    (confirmed.epoch, confirmed.oldest, confirmed.next, confirmed.omitted, confirmed.last_success_at)
  );
  let calls = positions(&harness);
  let group = &calls[before..];
  assert_eq!(group.first(), Some(&(119, 50)));
  assert!(group.len() <= 2, "an invalid probe still counts toward the two-call budget; observed {}", group.len());
}

async fn advance_deadline_clock(by: Duration) {
  tokio::time::pause();
  tokio::time::advance(by).await;
  tokio::time::resume();
}

async fn park_remote_waiter<T>(request: &mut (impl std::future::Future<Output = T> + Unpin)) {
  tokio::select! { biased;
    _ = &mut *request => panic!("the remote request completed before local dispatch"),
    _ = std::future::ready(()) => {}
  }
  // The runtime has one blocking worker. This marker comes after the local
  // lookup; polling again moves the handler to its remote wait.
  tokio::task::spawn_blocking(|| ()).await.unwrap();
  tokio::select! { biased;
    _ = &mut *request => panic!("the remote request completed before its deadline"),
    _ = std::future::ready(()) => {}
  }
  tokio::task::yield_now().await;
}

fn assert_upstream_deadline<T>(reply: Result<T, tonic::Status>) {
  let Err(status) = reply else {
    panic!("remote deadline returned an unconfirmed success without the fixed failure classification");
  };
  assert_eq!(status.code(), tonic::Code::DeadlineExceeded);
  assert_eq!(status.metadata().get("x-takt-dash-failure").and_then(|value| value.to_str().ok()), Some("upstream-slow"));
}

#[test]
fn a_short_remote_waiter_expires_without_cancelling_a_later_waiter() {
  use takt_dash_backend::takt_dash::v1::takt_dash_service_server::TaktDashService;

  tokio::runtime::Builder::new_current_thread().enable_all().max_blocking_threads(1).build().unwrap().block_on(async {
    let dir = tempfile::tempdir().unwrap();
    let trace = dir.path().join("pages.jsonl");
    let mut fixture = page_state(1, false);
    fixture["timeline"] = json!(trace);
    fixture["holdPage"] = json!({"name":"takt_get_run","offset":0});
    let harness = GrpcHarness::builder()
      .single_project(project("first", project_dir()), server_meta(), fixture.clone())
      .http_read()
      .build();
    let at = time("2026-11-30T09:00:00Z");
    harness.store.record_success(
      "first",
      ProjectSnapshot { runs: vec![run(RUN, "plan", at)], ..ProjectSnapshot::empty() },
      at,
    );
    let (_stop, shutdown) = tokio::sync::watch::channel(false);
    let service = grpc_harness::service_with_clock(&harness, Arc::new(move || at), shutdown);

    let mut request = tonic::Request::new(super::a1_updates_wire::v1_request(RUN));
    request.metadata_mut().insert("grpc-timeout", "5000m".parse().unwrap());
    let mut short = service.get_run_updates(request);
    tokio::select! {
      _ = &mut short => panic!("the short waiter completed before the held upstream page began"),
      _ = wait_for_page(&trace, 0, &["start"]) => {}
    }
    advance_deadline_clock(Duration::from_secs(4)).await;

    let mut later = service.get_run_updates(tonic::Request::new(super::a1_updates_wire::v1_request(RUN)));
    park_remote_waiter(&mut later).await;
    advance_deadline_clock(Duration::from_secs(2)).await;
    let short_reply = tokio::time::timeout(Duration::from_secs(1), short).await.expect("only the short waiter expires");

    fixture.as_object_mut().unwrap().remove("holdPage");
    harness.rewrite_state(fixture);
    let reply = later.await.unwrap().into_inner();
    assert!(!reply.tail_unconfirmed && reply.records.len() == 1);
    assert_eq!(harness.http_recorded_calls().len(), 1, "the later waiter completed the same upstream request");
    assert_upstream_deadline(short_reply);
  });
}

#[test]
fn the_shared_remote_job_expires_before_the_later_waiters_own_deadline() {
  use takt_dash_backend::{
    config::McpConnection, mcp::HttpReadHandle, takt_dash::v1::takt_dash_service_server::TaktDashService,
  };

  tokio::runtime::Builder::new_current_thread().enable_all().max_blocking_threads(1).build().unwrap().block_on(async {
    let dir = tempfile::tempdir().unwrap();
    let release = dir.path().join("initialize-release");
    let mut fixture = page_state(1, false);
    fixture["initializeReleaseFile"] = json!(release);
    let project = project("first", project_dir());
    let server_id = project.server.clone();
    let harness = GrpcHarness::builder()
      .single_project(project, server_meta(), fixture)
      .http_read()
      .http_behavior("hold-initialize")
      .build();
    let at = time("2026-11-30T09:00:00Z");
    harness.store.record_success(
      "first",
      ProjectSnapshot { runs: vec![run(RUN, "plan", at)], ..ProjectSnapshot::empty() },
      at,
    );
    let (_stop, shutdown) = tokio::sync::watch::channel(false);
    let service = grpc_harness::service_with_clock(&harness, Arc::new(move || at), shutdown);
    let McpConnection::Http(endpoint) = harness.http_server().connection() else {
      panic!("the fixture uses a shared HTTP session");
    };
    let session = harness.registry.http_session(&server_id, &endpoint);
    let mut holder = HttpReadHandle::with_session(session, Duration::from_secs(120));
    let initializer = tokio::spawn(async move { holder.connect().await });
    harness.http_server().wait_for_live_sessions(1).await;

    let mut first = service.get_run_updates(tonic::Request::new(super::a1_updates_wire::v1_request(RUN)));
    park_remote_waiter(&mut first).await;
    advance_deadline_clock(Duration::from_secs(10)).await;
    let mut later = service.get_run_updates(tonic::Request::new(super::a1_updates_wire::v1_request(RUN)));
    park_remote_waiter(&mut later).await;
    // t=16: the job's single upstream call gave up waiting for the held
    // session establishment at its own 15-second deadline (#576), while the
    // later waiter is still well before its own limit at 55.
    advance_deadline_clock(Duration::from_secs(6)).await;
    let observed = tokio::time::timeout(Duration::from_secs(1), later).await;
    drop(first);
    std::fs::write(release, "").unwrap();
    initializer.await.unwrap().unwrap();

    assert_eq!(harness.http_server().created_session_count(), 1);
    assert!(harness.http_recorded_calls().is_empty(), "the job did not send a page before initialization");
    assert_upstream_deadline(observed.expect("the shared job expires before the late waiter's own limit"));
  });
}

#[tokio::test]
async fn complete_remote_tail_recovers_from_an_identical_compacted_preview() {
  let harness = seeded_remote_harness();
  let complete = terminal_preview_state(1);
  let mut reduced = complete.clone();
  mark_terminal_preview_compacted(&mut reduced, 0);
  harness.rewrite_state(reduced);
  let tick = Arc::new(AtomicI64::new(time("2026-11-30T09:00:00Z").timestamp()));
  let server = clocked_tail_server(&harness, &tick).await;
  let first = poll(server.address).await.unwrap();
  assert!(first.reset && !first.tail_unconfirmed && first.records.len() == 1);
  next_cycle(&tick).await;
  harness.rewrite_state(complete);
  let restored = poll_run(server.address, RUN, Some((first.epoch, first.next))).await.unwrap();
  server.stop().await;
  assert!(
    restored.reset && !restored.tail_unconfirmed && restored.epoch != first.epoch,
    "the complete terminal page starts a confirmed generation"
  );
  assert_eq!((restored.records.len(), restored.oldest, restored.next), (1, 1, 1));
  assert_eq!(
    restored.last_success_at,
    Some(proto_timestamp(DateTime::from_timestamp(tick.load(Ordering::SeqCst), 0).unwrap()))
  );
}
