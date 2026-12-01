//! #80 A1. Learn names from the same list that legacy clients render. Do not assume an alias format.
use prost::Message;
use takt_dash_backend::{
  model::ReportEntry,
  takt_dash::v1::{
    takt_dash_service_client::TaktDashServiceClient, GetOverviewRequest, GetRunDetailRequest, GetRunDetailResponse,
    GetRunUpdatesRequest,
  },
};
use tonic::{transport::Channel, Code};

use super::*;

type Client = TaktDashServiceClient<Channel>;

fn name_mark() -> String {
  ["Private", "Report", "Name", "578"].concat()
}
fn source_name() -> String {
  format!("review-{}/plan.md", name_mark())
}
fn body() -> String {
  format!("Bearer {}", body_mark())
}
fn body_mark() -> String {
  ["Explicit", "Report", "Payload"].concat()
}

pub(super) async fn detail(client: &mut Client, slug: &str) -> GetRunDetailResponse {
  let response =
    client.get_run_detail(GetRunDetailRequest { run_slug: slug.into() }).await.unwrap_or_else(|_| panic!("detail RPC"));
  assert!(public_metadata(response.metadata()), "detail metadata");
  response.into_inner()
}

pub(super) fn listed_name(detail: &GetRunDetailResponse, size: usize) -> &str {
  let mut reports = detail.reports.iter().filter(|r| r.size_bytes == size as i64);
  let first = reports.next().expect("report of fixture size");
  assert!(reports.next().is_none() && !first.filename.is_empty(), "single report with usable name");
  &first.filename
}

async fn reads(client: &mut Client, slug: &str, name: &str, expected: &str) -> bool {
  client.get_run_content(report_request(slug, name)).await.is_ok_and(|r| {
    let r = r.into_inner();
    r.run_slug == slug && r.content == expected && r.size_bytes == expected.len() as i64 && !r.truncated
  })
}

async fn fixed_absence(client: &mut Client, slug: &str, stale: &str) -> bool {
  let Err(status) = client.get_run_content(report_request(slug, stale)).await else { return false };
  status.code() == Code::NotFound
    && !status.message().is_empty()
    && public_metadata(status.metadata())
    && [stale, &name_mark(), &body_mark()]
      .iter()
      .all(|m| !status.message().contains(m) && !status.details().windows(m.len()).any(|w| w == m.as_bytes()))
}

fn public(bytes: &[u8]) -> bool {
  [name_mark(), body_mark()].iter().all(|m| !bytes.windows(m.len()).any(|w| w == m.as_bytes()))
}

fn public_metadata(headers: &tonic::metadata::MetadataMap) -> bool {
  use tonic::metadata::KeyAndValueRef;
  headers.iter().all(|h| match h {
    | KeyAndValueRef::Ascii(k, v) => public(k.as_str().as_bytes()) && public(v.as_bytes()),
    | KeyAndValueRef::Binary(k, v) => public(k.as_str().as_bytes()) && v.to_bytes().is_ok_and(|b| public(&b)),
  })
}

#[tokio::test]
async fn a1_v0_backend_attaches_projection_guarantees() {
  // Inspect the assigned wire numbers without binding this test to unimplemented generated fields.
  fn has_field(message: &impl Message, number: u32) -> bool {
    let bytes = message.encode_to_vec();
    let mut buf = bytes.as_slice();
    while !buf.is_empty() {
      let (tag, wire_type) = prost::encoding::decode_key(&mut buf).expect("encoded protobuf key");
      if tag == number {
        return true;
      }
      prost::encoding::skip_field(wire_type, tag, &mut buf, Default::default()).expect("encoded protobuf field");
    }
    false
  }
  let (harness, _fixture) = seeded_harness();
  let server = start_server(&harness).await;
  let mut c = client(server.address).await;
  let ordinary_detail = detail(&mut c, "run-1").await;
  let updates = c
    .get_run_updates(GetRunUpdatesRequest { run_slug: "run-1".into(), ..Default::default() })
    .await
    .unwrap_or_else(|_| panic!("updates RPC"))
    .into_inner();
  server.stop().await;
  assert_eq!([has_field(&ordinary_detail, 32), has_field(&updates, 12)], [true, true], "v0 detail and updates");
}

#[tokio::test]
async fn a1_explicit_report_and_instruction_keep_their_body() {
  let (harness, fixture) = seeded_harness();
  fixture.write_report("run-1", "plan.md", &body());
  let instruction_mark = ["Explicit", "Instruction", "Payload"].concat();
  let instruction = format!("Bearer {instruction_mark}");
  fixture.write_interventions("run-1", &[issued_event(7, "2026-11-13T09:05:00Z", &instruction)]);
  let server = start_server(&harness).await;
  let mut c = client(server.address).await;
  let automatic = detail(&mut c, "run-1").await;
  let name = listed_name(&automatic, body().len());
  assert!(automatic.instructions.iter().any(|i| i.instruction_id == 7));
  let wire = automatic.encode_to_vec();
  assert!(public(&wire) && !wire.windows(instruction_mark.len()).any(|w| w == instruction_mark.as_bytes()));
  assert!(reads(&mut c, "run-1", name, &body()).await, "explicit report");
  let reply =
    c.get_run_content(instruction_request("run-1", 7)).await.unwrap_or_else(|_| panic!("instruction RPC")).into_inner();
  assert!(reply.content == instruction && reply.size_bytes == instruction.len() as i64 && !reply.truncated);
  server.stop().await;
}

#[tokio::test]
async fn a1_same_basename_resolves_each_verified_relative_name() {
  let (harness, files) = seeded_harness();
  let second = format!("other-{}/plan.md", name_mark());
  let rows =
    [("plan.md".to_string(), "root"), (source_name(), "inside first directory"), (second, "inside second directory")];
  for (source, text) in &rows {
    files.write_report("run-1", source, text);
  }
  let server = start_server(&harness).await;
  let mut c = client(server.address).await;
  let list = detail(&mut c, "run-1").await;
  assert_eq!(list.reports.len(), rows.len());
  for (_, text) in &rows {
    let published = listed_name(&list, text.len());
    assert!(published.ends_with(".md") && reads(&mut c, "run-1", published, text).await, "distinct report round trip");
  }
  // Existing clients know the public root name. An allowlisted basename in a private directory
  // cannot reuse that name: the three successful reads above returned three different bodies.
  assert!(listed_name(&list, 4) == "plan.md", "ordinary root report");
  assert!(public(&list.encode_to_vec()), "private parent in report list");
  server.stop().await;
}

#[tokio::test]
async fn a1_listed_report_respects_the_existing_explicit_content_limit() {
  let (harness, files) = seeded_harness();
  let text = body() + &"x".repeat(CONTENT_LIMIT_BYTES);
  files.write_report("run-1", &source_name(), &text);
  let server = start_server(&harness).await;
  let mut c = client(server.address).await;
  let list = detail(&mut c, "run-1").await;
  let reply = c
    .get_run_content(report_request("run-1", listed_name(&list, text.len())))
    .await
    .unwrap_or_else(|_| panic!("bounded explicit read"))
    .into_inner();
  assert!(reply.truncated && reply.size_bytes == text.len() as i64);
  assert!(
    reply.content.starts_with(&body())
      && text.starts_with(&reply.content)
      && reply.content.len() <= CONTENT_LIMIT_BYTES
  );
  server.stop().await;
}

#[tokio::test]
async fn a1_automatic_run_state_and_detail_project_report_names() {
  let (harness, fixture) = seeded_harness();
  fixture.write_report("run-1", &source_name(), &body());
  fixture.write_report("run-1", "plan.md", "plan");
  let mut stored = run("run-1", "implement", time("2026-11-13T09:06:00Z"));
  stored.reports.push(ReportEntry { filename: source_name(), size_bytes: body().len() as i64 });
  stored.reports.push(ReportEntry { filename: "plan.md".into(), size_bytes: 4 });
  harness.store.record_success(
    "takt-dash",
    ProjectSnapshot { runs: vec![stored], ..ProjectSnapshot::empty() },
    time("2026-11-13T12:00:00Z"),
  );
  let (logs, _guard) = capture_logs();
  let server = start_server(&harness).await;
  let mut c = client(server.address).await;
  let overview = c.get_overview(GetOverviewRequest {}).await.unwrap_or_else(|_| panic!("overview RPC")).into_inner();
  let state_run = overview.runs.iter().find(|r| r.run_slug == "run-1").expect("stored run");
  let candidate = state_run.reports.iter().find(|r| r.size_bytes == body().len() as i64).expect("state report");
  // 概要が表示候補を返しても、同じファイルの本文は詳細一覧の検証が終わってから解決する。
  let before_verification = candidate.filename.is_empty() || fixed_absence(&mut c, "run-1", &candidate.filename).await;
  let root_before_verification = fixed_absence(&mut c, "run-1", "plan.md").await;
  let first = detail(&mut c, "run-1").await;
  let second = detail(&mut c, "run-1").await;
  let updates = c
    .get_run_updates(GetRunUpdatesRequest { run_slug: "run-1".into(), ..Default::default() })
    .await
    .unwrap_or_else(|_| panic!("updates RPC"))
    .into_inner();
  let alias = listed_name(&first, body().len());
  assert!(alias == listed_name(&second, body().len()), "stable while listed");
  assert!(reads(&mut c, "run-1", alias, &body()).await, "listed alias opens the requested file");
  assert_eq!(listed_name(&first, 4), "plan.md");
  assert!(reads(&mut c, "run-1", listed_name(&first, 4), "plan").await);
  server.stop().await;
  let failed: Vec<_> = [
    ("overview", overview.encode_to_vec()),
    ("detail", first.encode_to_vec()),
    ("cached detail", second.encode_to_vec()),
    ("updates", updates.encode_to_vec()),
    ("tracing", logs.contents().into_bytes()),
  ]
  .into_iter()
  .filter_map(|(label, bytes)| (!public(&bytes)).then_some(label))
  .collect();
  assert_eq!((before_verification, root_before_verification), (true, true), "状態だけでは別名も許可名も解決できない");
  assert!(failed.is_empty(), "public outputs {failed:?}");
}

fn store_both_runs(harness: &GrpcHarness) {
  let at = time("2026-11-13T09:06:00Z");
  let runs = ["run-1", "run-2"].iter().map(|s| run(s, "implement", at)).collect();
  harness.store.record_success("takt-dash", ProjectSnapshot { runs, ..ProjectSnapshot::empty() }, at);
}

#[tokio::test]
async fn a1_report_alias_is_scoped_to_the_listed_run() {
  let (harness, fixture) = seeded_harness();
  store_both_runs(&harness);
  fixture.write_tasks(&["run-1", "run-2"].map(|s| RunTaskLine { run_slug: Some(s), source_run_slug: None }));
  let other = ["Other", "Run", "Payload"].concat();
  for (slug, text) in [("run-1", body()), ("run-2", other.clone())] {
    fixture.write_meta(slug, &running_meta("implement", 1, WORKFLOW, "2026-11-13T09:00:00Z"));
    fixture.write_report(slug, &source_name(), &text);
  }
  let server = start_server(&harness).await;
  let mut c = client(server.address).await;
  let first = detail(&mut c, "run-1").await;
  let second = detail(&mut c, "run-2").await;
  let a = listed_name(&first, body().len());
  let b = listed_name(&second, other.len());
  assert!(reads(&mut c, "run-1", a, &body()).await && reads(&mut c, "run-2", b, &other).await, "both own files open");
  let refused_a = fixed_absence(&mut c, "run-2", a).await;
  let refused_b = fixed_absence(&mut c, "run-1", b).await;
  server.stop().await;
  assert!(refused_a && refused_b, "foreign aliases");
}

#[tokio::test]
async fn a1_foreign_remote_alias_is_never_forwarded_as_a_report_name() {
  let mut state = remote_report_state(&source_name(), &body());
  state["runs"]["run-2"] = state["runs"]["run-1"].clone();
  state["runs"]["run-2"]["runSlug"] = json!("run-2");
  let harness = remote_harness(state);
  store_both_runs(&harness);
  let server = start_server(&harness).await;
  let mut c = client(server.address).await;
  let first = detail(&mut c, "run-1").await;
  let alias = listed_name(&first, body().len());
  let rejected = fixed_absence(&mut c, "run-2", alias).await;
  let forwarded = takt_get_run_calls(&harness).iter().any(|call| call["view"] == "report");
  let second = detail(&mut c, "run-2").await;
  assert!(reads(&mut c, "run-2", listed_name(&second, body().len()), &body()).await, "second run has the file");
  server.stop().await;
  assert!(rejected && !forwarded, "foreign remote request");
}

#[tokio::test]
async fn a1_expired_report_alias_cannot_be_reused_as_a_filename() {
  let (harness, fixture) = seeded_harness();
  fixture.write_report("run-1", &source_name(), &body());
  let first = start_server(&harness).await;
  let mut c = client(first.address).await;
  let list = detail(&mut c, "run-1").await;
  let stale = listed_name(&list, body().len());
  assert!(reads(&mut c, "run-1", stale, &body()).await);
  first.stop().await;
  // A fresh service and store, same run and source filename. A real file can now also have the
  // spelling of an expired alias. It must only be reachable by its newly listed name.
  let (fresh, files) = seeded_harness();
  files.write_report("run-1", &source_name(), &body());
  let collision = ["Distinct", "Collision", "Body"].concat();
  if stale != source_name() {
    assert!(Path::new(stale).components().all(|c| matches!(c, std::path::Component::Normal(_))), "relative name");
    files.write_report("run-1", stale, &collision);
  }
  let restarted = start_server(&fresh).await;
  let mut c = client(restarted.address).await;
  let before_list = fixed_absence(&mut c, "run-1", stale).await;
  let list = detail(&mut c, "run-1").await;
  let current = listed_name(&list, body().len());
  assert!(reads(&mut c, "run-1", current, &body()).await, "relisting restores explicit access");
  if stale != source_name() {
    let new_name = listed_name(&list, collision.len());
    assert!(new_name != stale && reads(&mut c, "run-1", new_name, &collision).await, "reserved filename");
  }
  let after_list = fixed_absence(&mut c, "run-1", stale).await;
  restarted.stop().await;
  assert!(before_list && after_list && current != stale, "expired alias");
}

#[tokio::test]
async fn a1_live_report_filename_collision_retires_the_issued_alias() {
  let (harness, files) = seeded_harness();
  files.write_report("run-1", &source_name(), &body());
  let server = start_server(&harness).await;
  let mut c = client(server.address).await;
  let original = detail(&mut c, "run-1").await;
  let issued = listed_name(&original, body().len());
  assert!(reads(&mut c, "run-1", issued, &body()).await);
  assert!(is_reserved_report_alias(issued), "衝突を作る前に公開一覧から平坦な予約別名を取得できる");

  let collision_body = "later physical report";
  files.write_report("run-1", issued, collision_body);
  let refreshed = detail(&mut c, "run-1").await;
  assert_eq!(refreshed.reports.len(), 2);
  assert!(fixed_absence(&mut c, "run-1", issued).await, "衝突を検出した旧別名は固定不在");
  let replacement = listed_name(&refreshed, body().len());
  let added = listed_name(&refreshed, collision_body.len());
  assert!(is_reserved_report_alias(replacement) && is_reserved_report_alias(added));
  assert!(replacement != issued && added != issued && replacement != added && public(&refreshed.encode_to_vec()));
  assert!(reads(&mut c, "run-1", replacement, &body()).await);
  assert!(reads(&mut c, "run-1", added, collision_body).await);
  server.stop().await;
}

#[tokio::test]
async fn a1_cleaned_run_expires_the_verified_report_list() {
  let (harness, files) = seeded_harness();
  files.write_report("run-1", &source_name(), &body());
  let server = start_server(&harness).await;
  let mut c = client(server.address).await;
  let first = detail(&mut c, "run-1").await;
  let old = listed_name(&first, body().len());
  assert!(reads(&mut c, "run-1", old, &body()).await);
  std::fs::remove_dir_all(files.run_dir("run-1")).expect("remove synthetic run");
  let cleaned = detail(&mut c, "run-1").await;
  assert!(cleaned.logs_removed && cleaned.reports.is_empty(), "list has been retired");
  let while_missing = fixed_absence(&mut c, "run-1", old).await;
  files.write_meta("run-1", &running_meta("implement", 1, WORKFLOW, "2026-11-13T10:00:00Z"));
  let replacement = ["Second", "Incarnation", "Report"].concat();
  files.write_report("run-1", &source_name(), &replacement);
  let fresh = detail(&mut c, "run-1").await;
  let current = listed_name(&fresh, replacement.len());
  assert!(reads(&mut c, "run-1", current, &replacement).await, "current list opens new file");
  let after_restore = fixed_absence(&mut c, "run-1", old).await;
  server.stop().await;
  assert!(while_missing && after_restore, "retired list");
}

#[tokio::test]
async fn a1_remote_report_alias_hides_the_upstream_name_and_error() {
  use std::{
    io::{Read, Seek},
    sync::Mutex,
  };

  use tracing_subscriber::prelude::*;
  let mut state = remote_report_state(&source_name(), &body());
  let second = format!("later-{}", source_name());
  state["runs"]["run-1"]["reports"]
    .as_array_mut()
    .expect("fixture reports")
    .push(json!({"filename":second,"sizeBytes":4,"content":"late"}));
  let harness = remote_harness(state.clone());
  // This current-thread runtime drives both tonic and the mock MCP transport. Capture DEBUG and
  // TRACE as well as warnings without printing any request, response or diagnostic text.
  let mut logs = tempfile::tempfile().expect("synthetic tracing output");
  let writer = Mutex::new(logs.try_clone().expect("tracing writer"));
  let targets = tracing_subscriber::filter::Targets::new().with_target("takt_dash_backend", tracing::Level::TRACE);
  let subscriber =
    tracing_subscriber::registry().with(tracing_subscriber::fmt::layer().with_writer(writer).with_filter(targets));
  let _guard = tracing::subscriber::set_default(subscriber);
  tracing::trace!(target:"takt_dash_backend::mcp", "report-alias-trace-control");
  let server = start_server(&harness).await;
  let mut c = client(server.address).await;
  let list = detail(&mut c, "run-1").await;
  assert!(
    takt_get_run_calls(&harness).iter().all(|call| call["view"] != "report" && call.get("instructionId").is_none()),
    "no automatic report or instruction body request"
  );
  let alias = listed_name(&list, body().len());
  assert!(reads(&mut c, "run-1", alias, &body()).await, "remote explicit report");
  let calls = takt_get_run_calls(&harness);
  let report_calls: Vec<_> = calls.iter().filter(|call| call["view"] == "report").collect();
  assert!(report_calls.len() == 1 && report_calls[0]["report"] == source_name(), "only requested report");
  state["toolErrors"] = json!({"takt_get_run":format!("{} {}", source_name(), body())});
  harness.rewrite_state(state);
  let unread = listed_name(&list, 4);
  let Err(failure) = c.get_run_content(report_request("run-1", unread)).await else {
    panic!("upstream read failure expected");
  };
  server.stop().await;
  logs.rewind().expect("rewind tracing output");
  let mut captured = String::new();
  logs.read_to_string(&mut captured).expect("read synthetic tracing output");
  assert!(captured.contains("report-alias-trace-control"), "TRACE capture active");
  let checks = [
    ("remote list", public(&list.encode_to_vec())),
    ("status", public(failure.message().as_bytes())),
    ("details", public(failure.details())),
    ("metadata", public_metadata(failure.metadata())),
    ("lower diagnostics", public(captured.as_bytes())),
  ];
  let failed: Vec<_> = checks.into_iter().filter_map(|(label, ok)| (!ok).then_some(label)).collect();
  assert!(failed.is_empty(), "public outputs {failed:?}");
}
