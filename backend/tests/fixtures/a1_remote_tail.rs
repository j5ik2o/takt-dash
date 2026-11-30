//! #80 A1. Exercise GetRunUpdates v1 against the paginated stdio fixture.
use std::{
  net::SocketAddr,
  sync::{
    atomic::{AtomicI64, Ordering},
    Arc,
  },
  time::Duration,
};

use prost::Message;

use super::*;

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
    }
  }
  upstream.shutdown().await;
}

// Only fields with assigned tags in the adopted design. Keep records as bytes so
// the test compiles with the old generated client without assigning record field numbers.
#[derive(Clone, PartialEq, Message)]
struct UpdatesV1 {
  #[prost(string, tag = "1")]
  slug:    String,
  #[prost(uint32, tag = "4")]
  version: u32,
}

#[derive(Clone, PartialEq, Message)]
struct Window {
  #[prost(int64, tag = "2")]
  epoch:   i64,
  #[prost(bool, tag = "3")]
  reset:   bool,
  #[prost(bytes = "vec", repeated, tag = "7")]
  records: Vec<Vec<u8>>,
  #[prost(uint32, tag = "8")]
  version: u32,
  #[prost(int64, tag = "9")]
  oldest:  i64,
  #[prost(int64, tag = "10")]
  next:    i64,
  #[prost(bool, tag = "11")]
  omitted: bool,
}

async fn poll(address: SocketAddr) -> Result<Window, tonic::Status> {
  let channel = Channel::from_shared(format!("http://{address}")).unwrap().connect().await.unwrap();
  let mut rpc = tonic::client::Grpc::new(channel);
  rpc.ready().await.expect("GetRunUpdates ready");
  let path = tonic::codegen::http::uri::PathAndQuery::from_static("/takt_dash.v1.TaktDashService/GetRunUpdates");
  let request = tonic::Request::new(UpdatesV1 { slug: RUN.into(), version: 1 });
  rpc.unary(request, path, tonic_prost::ProstCodec::default()).await.map(tonic::Response::into_inner)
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
fn assert_tail(window: &Window, index: usize, omitted: bool) {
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
  Grow,
  Shrink,
}

impl Change {
  fn at_second_page(self) -> Value {
    match self {
      | Self::Offset => json!({"page": {"offset": 118}}),
      | Self::ReturnedCount => json!({"page": {"returnedCount": 2}}),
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
  for change in [Change::Offset, Change::ReturnedCount, Change::Grow, Change::Shrink] {
    let mut state = page_state(120, true);
    state["boundedStepLogs"]["atOffset"]["119"] = change.at_second_page();
    std::fs::write(&path, state.to_string()).unwrap();
    assert_eq!(mock_page(&mut upstream, 0, 50).await["stepLogPage"]["totalCount"], 120);
    let second = mock_page(&mut upstream, 119, 1).await;
    let page = &second["stepLogPage"];
    let rows = second["stepLogs"].as_array().unwrap();
    match change {
      | Change::Offset => assert!(page["offset"] == 118 && rows[0]["index"] == 119),
      | Change::ReturnedCount => assert!(page["returnedCount"] == 2 && rows.len() == 1),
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
  // A positionless reader receives the last confirmed window, including its times.
  // With a failed RPC, the client retains its previous window. The E2E test
  // checks the visible records, failure notice and acquisition time in that case too.
  match held {
    | Ok(held) => {
      assert_eq!(held.version, 1);
      assert!(held.reset && held.records == confirmed.records, "confirmed records and their timestamps are retained");
      assert_eq!(
        (held.epoch, held.oldest, held.next, held.omitted),
        (confirmed.epoch, confirmed.oldest, confirmed.next, confirmed.omitted)
      );
    },
    | Err(status) => assert_eq!(status.code(), tonic::Code::Unavailable),
  }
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
async fn growth_between_pages_holds_the_window_until_recovery() {
  preserve_then_recover(Change::Grow).await;
}

#[tokio::test]
async fn shrink_between_pages_holds_the_window_until_recovery() {
  preserve_then_recover(Change::Shrink).await;
}
