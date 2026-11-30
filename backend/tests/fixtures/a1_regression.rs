//! Exercise the legacy client over tonic, including a second read of the same run.
mod a1_cases;

use std::{collections::BTreeMap, io::Write};

use a1_cases::{cases, key_mark, key_value_mark, record, Case, ROUNDS};
use prost::Message;
use takt_dash_backend::run_log::RunLogReader;
use tonic::metadata::{KeyAndValueRef, MetadataMap};

use super::*;

#[derive(Default)]
struct Findings(BTreeMap<&'static str, usize>);

impl Findings {
  fn check(&mut self, label: &'static str, ok: bool) {
    if !ok {
      *self.0.entry(label).or_default() += 1;
    }
  }

  fn scan(&mut self, label: &'static str, bytes: &[u8], marks: &[String]) {
    self.check(label, !marks.iter().any(|m| bytes.windows(m.len()).any(|w| w == m.as_bytes())));
  }

  fn metadata(&mut self, headers: &MetadataMap, marks: &[String]) {
    for header in headers.iter() {
      match header {
        | KeyAndValueRef::Ascii(key, value) => {
          self.scan("metadata key", key.as_str().as_bytes(), marks);
          self.scan("metadata value", value.as_bytes(), marks);
        },
        | KeyAndValueRef::Binary(key, value) => {
          self.scan("metadata key", key.as_str().as_bytes(), marks);
          self.scan("metadata binary", &value.to_bytes().expect("binary metadata"), marks);
        },
      }
    }
  }

  fn finish(self) {
    assert!(self.0.is_empty(), "分類別の不合格件数 {:?}", self.0);
  }
}

fn markers(batch: &[Case], round: usize) -> Vec<String> {
  let mut marks: Vec<_> = batch.iter().flat_map(|case| case.marks.iter().cloned()).collect();
  marks.extend([key_mark(round), key_value_mark(round)]);
  marks
}

fn benign_step() -> Value {
  step_complete_record("fixture-control", "architect", 1, "2026-11-13T09:11:00Z")
}

fn hint_mark(round: usize) -> String {
  format!("FixtureHint{:08X}", round)
}

fn append_broken_records(path: &Path, marker: &str) {
  let mut file = std::fs::OpenOptions::new().create(true).append(true).open(path).expect("fixture file");
  writeln!(file, "{{\"message\":\"{marker}").expect("broken JSON");
  file.write_all(&[0xff]).expect("non-UTF-8");
  writeln!(file, "{marker}").expect("non-UTF-8 suffix");
}

fn append_error_events(path: &Path, sidecar: bool, round: usize) -> Vec<String> {
  let mut marks = vec![];
  for kind in ["error", "assistant_error", "tool_result"] {
    let marker = format!("Opaque{kind}Fixture{round}");
    let field = format!("PrivateField{kind}{round}");
    let data = json!({"isError":true, "message":marker, "error":{(field.clone()):marker}, "content":marker});
    let record = if sidecar {
      json!({"event_type":kind, "data":data})
    } else {
      json!({"kind":"provider_event", "event":{"type":kind, "data":data}})
    };
    append_text(path, &format!("{record}\n"));
    marks.extend([marker, field]);
  }
  marks
}

async fn read_legacy(client: &mut TaktDashServiceClient<Channel>, marks: &[String], findings: &mut Findings) {
  for _ in 0..2 {
    let response = client.get_run_updates(request("run-1", None)).await.unwrap_or_else(|_| panic!("updates failed"));
    findings.metadata(response.metadata(), marks);
    let updates = response.into_inner();
    findings.scan("updates wire", &updates.encode_to_vec(), marks);
    findings.check("legacy reset", updates.reset && !updates.logs_removed && !updates.lines.is_empty());
    let lines = texts(&updates);
    for line in &lines {
      findings.scan("lines", line.as_bytes(), marks);
    }
    findings.check("control line", lines.iter().any(|line| line == "2026-11-13T09:11:00Z step_complete"));

    let response = client
      .get_run_detail(GetRunDetailRequest { run_slug: "run-1".into() })
      .await
      .unwrap_or_else(|_| panic!("detail failed"));
    findings.metadata(response.metadata(), marks);
    let detail = response.into_inner();
    findings.scan("detail wire", &detail.encode_to_vec(), marks);
    for text in [detail.summary.as_str(), &detail.task_text, detail.current_step.as_deref().unwrap_or_default()] {
      findings.scan("detail hints", text.as_bytes(), marks);
    }
    findings.scan("log_tail", detail.log_tail.as_bytes(), marks);
    findings.check("legacy tail", detail.log_tail == lines.join("\n"));
    findings.check(
      "control step",
      detail.step_logs.iter().any(|s| {
        s.timestamp == Some(proto_timestamp(time("2026-11-13T09:11:00Z")))
          && s.iteration == 1
          && s.step_name.is_empty()
          && s.status.is_empty()
      }),
    );
    for step in &detail.step_logs {
      findings.scan("stepLogs", &step.encode_to_vec(), marks);
    }
  }
}

#[tokio::test]
async fn a1_body_and_provider_sidecar() {
  let mut findings = Findings::default();
  for round in 0..ROUNDS {
    let harness = seeded_harness();
    let fixture = running_run_files(&harness);
    let hint = format!("Bearer {}", hint_mark(round));
    let mut meta = running_meta(&hint, 1, WORKFLOW, "2026-11-13T09:00:00Z");
    meta["task"] = json!(hint);
    fixture.write_meta("run-1", &meta);
    let run_dir = fixture.run_dir("run-1");
    let mut reader = RunLogReader::new(harness.project_dir().to_owned(), harness.home().join("worktrees"));
    let server = start_server(&harness).await;
    let mut client = client(server.address).await;
    let (logs, _guard) = capture_logs();
    let sidecar = fixture.run_dir("run-1").join("logs/session-provider-events.jsonl");
    // Each fresh batch fits in the legacy 20-line reset window.
    for batch in cases(round).chunks(16) {
      let mut marks = markers(batch, round);
      marks.push(hint_mark(round));
      let broken = format!("BrokenRecord{:08X}", round);
      marks.push(broken.clone());
      for path in [&fixture.body_log("run-1"), &sidecar] {
        append_broken_records(path, &broken);
      }
      let mut records = Vec::new();
      let task_mark = format!("WorkflowTaskFixture{round}");
      records.push(json!({"type":"workflow_start","task":task_mark,"workflow":WORKFLOW}));
      marks.push(task_mark);
      for case in batch {
        let row = record(case, round);
        append_text(&sidecar, &format!("{}\n", json!({"event_type":"tool_use","step":case.text,"data":row["data"]})));
        records.push(row);
      }
      records.push(benign_step());
      marks.extend(append_error_events(&sidecar, true, round));
      fixture.append_records("run-1", &records);
      let body = reader.read_body_log(&run_dir);
      findings.check("broken body lines", body.skipped >= 2);
      findings.check("body control", body.records.iter().any(|row| row["step"] == "fixture-control"));
      findings.scan("body JSON before projection", &serde_json::to_vec(&body.records).expect("record JSON"), &marks);
      read_legacy(&mut client, &marks, &mut findings).await;
      findings.scan("body diagnostics", logs.contents().as_bytes(), &marks);
    }
    server.stop().await;
  }
  findings.finish();
}

#[tokio::test]
async fn a1_session_activity_and_cached_tool_names() {
  let mut findings = Findings::default();
  for round in 0..ROUNDS {
    let harness = seeded_harness();
    let fixture = running_run_files(&harness);
    let session = phase1_dir(&fixture, "run-1")
      .join(format!("sk-{}-1-550e8400-e29b-41d4-a716-446655440000.jsonl", key_mark(round)));
    let (logs, _guard) = capture_logs();
    let server = start_server(&harness).await;
    let mut client = client(server.address).await;
    append_text(&session, &tool_use_line("Read"));
    let mut error_marks = append_error_events(&session, false, round);
    let broken = format!("BrokenSession{round}");
    append_broken_records(&session, &broken);
    error_marks.push(broken);
    let control = updates(&mut client, "run-1", None).await;
    findings.check("benign tool", control.activity.as_ref().and_then(|a| a.latest_tool.as_deref()) == Some("Read"));
    for (index, case) in cases(round).iter().enumerate() {
      let row = record(case, round);
      let event =
        json!({"kind":"provider_event","event":{"type":"tool_use","data":{"tool":case.text,"input":row["data"]}}});
      append_text(&session, &format!("{event}\n"));
      let mut marks = markers(std::slice::from_ref(case), round);
      marks.extend_from_slice(&error_marks);
      for _ in 0..2 {
        let reply = client.get_run_updates(request("run-1", None)).await.unwrap_or_else(|_| panic!("session RPC"));
        findings.metadata(reply.metadata(), &marks);
        let response = reply.into_inner();
        findings.scan("session wire", &response.encode_to_vec(), &marks);
        let activity = response.activity.expect("session activity");
        findings.check("tool count", activity.tool_use_count == index as i64 + 2);
        let tool = activity.latest_tool.unwrap_or_default();
        findings.scan(case.label, tool.as_bytes(), &marks);
      }
      findings.scan("session diagnostics", logs.contents().as_bytes(), &marks);
    }
    server.stop().await;
  }
  findings.finish();
}

#[tokio::test]
async fn a1_remote_step_logs_and_legacy_tail() {
  let mut findings = Findings::default();
  for round in 0..ROUNDS {
    for batch in cases(round).chunks(16) {
      let harness = seeded_remote_harness();
      let mut state = remote_run_state();
      let mut records: Vec<_> = batch.iter().map(|case| record(case, round)).collect();
      records.push(benign_step());
      state["runs"]["run-1"]["stepLogs"] = json!(records);
      state["runs"]["run-1"]["currentStep"] = json!(format!("Bearer {}", hint_mark(round)));
      harness.rewrite_state(state);
      let (logs, _guard) = capture_logs();
      let server = start_server(&harness).await;
      let mut client = client(server.address).await;
      let mut marks = markers(batch, round);
      marks.push(hint_mark(round));
      read_legacy(&mut client, &marks, &mut findings).await;
      findings.scan("remote diagnostics", logs.contents().as_bytes(), &marks);
      server.stop().await;
    }
  }
  findings.finish();
}

#[tokio::test]
async fn a1_upstream_failure_classification_and_safe_diagnostics() {
  let mut findings = Findings::default();
  for failure in ["parse", "tool", "transport"] {
    let harness = seeded_remote_harness();
    let mut state = remote_run_state();
    let marks = [key_mark(80), key_value_mark(80), harness.project_dir().display().to_string()];
    let raw = format!("/fixture/{}/opaque-{}", marks[0], marks[1]);
    match failure {
      | "parse" => state["runs"]["run-1"]["status"] = json!(raw),
      | "tool" => state["toolErrors"] = json!({"takt_get_run":raw}),
      | _ => state["transportErrors"] = json!(["takt_get_run"]),
    }
    harness.rewrite_state(state);
    let (logs, _guard) = capture_logs();
    let server = start_server(&harness).await;
    let mut client = client(server.address).await;
    let detail = client.get_run_detail(GetRunDetailRequest { run_slug: "run-1".into() }).await.err();
    let updates = client.get_run_updates(request("run-1", None)).await.err();
    for status in [detail, updates] {
      let status = status.expect("expected classified error");
      findings.check("upstream code", status.code() == tonic::Code::Unavailable);
      findings.check("safe summary", !status.message().trim().is_empty());
      findings.check(
        "upstream class",
        status
          .metadata()
          .iter()
          .any(|h| matches!(h, KeyAndValueRef::Ascii(_, value) if value.as_bytes() == b"upstream-failed")),
      );
      findings.scan("status message", status.message().as_bytes(), &marks);
      findings.scan("status details", status.details(), &marks);
      findings.metadata(status.metadata(), &marks);
    }
    server.stop().await;
    findings.scan("failure diagnostics", logs.contents().as_bytes(), &marks);
  }
  findings.finish();
}

#[tokio::test]
async fn a1_local_rejection_preserves_failure_code_and_hides_path() {
  let harness = seeded_harness();
  let _fixture = running_run_files(&harness);
  let marker = key_mark(578);
  let outside = harness.home().join(&marker);
  let tasks = format!("tasks:\n  - run_slug: run-1\n    worktree_path: {}\n", outside.display());
  std::fs::write(harness.project_dir().join(".takt/tasks.yaml"), tasks).expect("rejection fixture");
  let (logs, _guard) = capture_logs();
  let server = start_server(&harness).await;
  let mut client = client(server.address).await;
  let marks = [marker, outside.display().to_string()];
  let mut findings = Findings::default();
  let detail = client.get_run_detail(GetRunDetailRequest { run_slug: "run-1".into() }).await.err();
  let updates = client.get_run_updates(request("run-1", None)).await.err();
  for error in [detail, updates] {
    let status = error.expect("expected local rejection");
    findings.check("rejection", status.code() == tonic::Code::Unavailable && !status.message().is_empty());
    findings.scan("rejected message", status.message().as_bytes(), &marks);
    findings.scan("rejected details", status.details(), &marks);
    findings.metadata(status.metadata(), &marks);
  }
  server.stop().await;
  findings.scan("rejection diagnostics", logs.contents().as_bytes(), &marks);
  findings.finish();
}

#[tokio::test]
async fn a1_local_legacy_detail_keeps_completion_body_empty() {
  let harness = seeded_harness();
  let fixture = running_run_files(&harness);
  let mut row = benign_step();
  let marker = key_value_mark(578);
  row["content"] = json!(marker);
  fixture.append_records("run-1", &[row]);
  let server = start_server(&harness).await;
  let mut client = client(server.address).await;
  for _ in 0..2 {
    let response = client
      .get_run_detail(GetRunDetailRequest { run_slug: "run-1".into() })
      .await
      .unwrap_or_else(|_| panic!("detail failed"))
      .into_inner();
    let step = response
      .step_logs
      .iter()
      .find(|s| s.timestamp == Some(proto_timestamp(time("2026-11-13T09:11:00Z"))))
      .expect("completed step");
    assert!(step.content.is_empty(), "legacy local content");
    assert!(!response.encode_to_vec().windows(marker.len()).any(|w| w == marker.as_bytes()), "legacy local wire");
  }
  server.stop().await;
}

// Read only the public fields under test, including on the test branch before
// its generated client acquires the v1 record type.
#[derive(Clone, PartialEq, Message)]
struct ProjectedRow {
  #[prost(string, tag = "3")]
  kind:      String,
  #[prost(message, optional, tag = "4")]
  at:        Option<prost_types::Timestamp>,
  #[prost(string, tag = "6")]
  step:      String,
  #[prost(int32, optional, tag = "7")]
  iteration: Option<i32>,
  #[prost(string, tag = "9")]
  json:      String,
}

async fn projected_rows(harness: &GrpcHarness, marks: &[String], findings: &mut Findings) -> Vec<ProjectedRow> {
  let server = start_server(harness).await;
  let window = a1_updates_wire::poll_run(server.address, "run-1", None).await.expect("v1 projection");
  server.stop().await;
  assert!(window.version == 1 && window.reset);
  window
    .records
    .iter()
    .map(|bytes| {
      findings.scan("public v1 wire", bytes, marks);
      ProjectedRow::decode(bytes.as_slice()).expect("RunLogRecord")
    })
    .collect()
}

#[tokio::test]
async fn a1_local_v1_projects_only_known_fields_and_retains_usage() {
  let harness = seeded_harness();
  let files = running_run_files(&harness);
  let logs = files.run_dir("run-1").join("logs");
  let key = ["fixture", "Annotation"].concat();
  let value = ["local", "Annotation"].concat();
  let body_at = "2026-11-13T09:11:00Z";
  let provider_at = "2026-11-13T09:12:00Z";
  let usage_at = "2026-11-13T09:13:00Z";
  let session_at = "2026-11-13T09:14:00Z";
  let mut body = step_complete_record("plan", "architect", 3, body_at);
  body["content"] = json!("plan complete");
  body[&key] = json!(value);
  files.append_records("run-1", &[body]);
  let usage = json!({"input_tokens":12,"output_tokens":3,"total_tokens":15,"cached_input_tokens":0,
    "cache_creation_input_tokens":2,"cache_read_input_tokens":1});
  let mut with_extra = usage.clone();
  with_extra[&key] = json!(value);
  let usage_row = json!({"step":"plan","timestamp":usage_at,"success":true,"usage_missing":false,"usage":with_extra});
  append_text(&logs.join("session-usage-events.jsonl"), &format!("{usage_row}\n"));
  let data = json!({"tool":"Read",(key.clone()):value});
  let provider = json!({"event_type":"tool_use","step":"plan","timestamp":provider_at,"data":data});
  append_text(&logs.join("session-provider-events.jsonl"), &format!("{provider}\n"));
  let session = json!({"kind":"provider_event","timestamp":session_at,"event":{"type":"tool_use","timestamp":session_at,"data":data}});
  append_text(
    &phase1_dir(&files, "run-1").join("plan-1-550e8400-e29b-41d4-a716-446655440000.jsonl"),
    &format!("{session}\n"),
  );

  let mut findings = Findings::default();
  let rows = projected_rows(&harness, &[key, value], &mut findings).await;
  let at = |stamp: &str| rows.iter().find(|r| r.at == Some(proto_timestamp(time(stamp))));
  let json_of = |r: &ProjectedRow| serde_json::from_str::<Value>(&r.json).expect("public JSON");
  findings.check(
    "body completion",
    at(body_at).is_some_and(|r| {
      r.kind == "step_complete"
        && r.step.is_empty()
        && json_of(r).get("step").is_none()
        && json_of(r)["content"] == "plan complete"
    }),
  );
  for (stamp, missing) in [(provider_at, "missing provider record"), (session_at, "missing session record")] {
    match at(stamp) {
      | Some(row) => findings.check("known tool", row.kind == "tool_use" && row.json.contains(r#""Read""#)),
      | None => findings.check(missing, false),
    }
  }
  match at(usage_at) {
    | Some(row) => findings.check("six usage counters including zero", json_of(row)["usage"] == usage),
    | None => findings.check("missing usage record", false),
  }
  findings.finish();
}

#[tokio::test]
async fn a1_remote_v1_omits_unverified_names_and_preserves_completion_time_and_iteration() {
  let harness = seeded_remote_harness();
  let mut state = remote_run_state();
  let key = ["fixture", "Annotation"].concat();
  let value = ["remote", "Annotation"].concat();
  let persona = ["Unlisted", "Reviewer"].concat();
  let at = "2026-11-13T09:11:00Z";
  state["runs"]["run-1"]["stepLogs"] = json!([{"index":0,"step":"plan","status":"done","iteration":3,
    "persona":persona,"timestamp":at,(key.clone()):value}]);
  state["boundedStepLogs"] = json!({});
  harness.rewrite_state(state);
  let mut findings = Findings::default();
  let rows = projected_rows(&harness, &[key, value], &mut findings).await;
  assert_eq!(rows.len(), 1);
  let row = &rows[0];
  findings.check(
    "remote completion",
    row.kind == "step_complete" && row.step.is_empty() && row.at == Some(proto_timestamp(time(at))),
  );
  let public: Value = serde_json::from_str(&row.json).expect("public remote JSON");
  findings.check(
    "remote status and iteration",
    public.get("status").is_none() && public.get("step").is_none() && public["iteration"] == 3,
  );
  findings.scan("unlisted remote persona", row.json.as_bytes(), &[persona]);
  findings.finish();
}

#[tokio::test]
async fn first_session_batch_prioritizes_one_file_for_each_of_the_three_newest_steps() {
  let harness = seeded_harness();
  let files = running_run_files(&harness);
  let dir = phase1_dir(&files, "run-1");
  let at = time("2026-11-30T09:00:00Z");
  for (i, step) in ["review", "test", "plan", "implement", "plan"].into_iter().enumerate() {
    let file = dir.join(format!("{step}-1-550e8400-e29b-41d4-a716-44665544000{i}.jsonl"));
    let row = json!({"step":step, "iteration":i + 1, "kind":"provider_event", "event":{"type":"tool_use", "data":{"tool":"Read"}}});
    append_text(&file, &format!("{row}\n"));
    set_modified(&file, at + chrono::Duration::seconds(i as i64));
  }
  let mut findings = Findings::default();
  let rows = projected_rows(&harness, &[], &mut findings).await;
  let mut iterations: Vec<_> =
    rows.iter().filter(|row| row.kind == "tool_use").map(|row| row.iteration.unwrap()).collect();
  iterations.sort();
  assert_eq!(iterations, [2, 4, 5], "test, implement, and the newest plan file");
}

#[test]
fn a_local_read_queued_before_last_reader_departure_does_not_commit() {
  use takt_dash_backend::takt_dash::v1::takt_dash_service_server::TaktDashService;

  tokio::runtime::Builder::new_current_thread().enable_all().max_blocking_threads(1).build().unwrap().block_on(async {
    let harness = seeded_harness();
    let files = running_run_files(&harness);
    let now = time("2026-11-30T09:00:00Z");
    let (_stop, shutdown) = tokio::sync::watch::channel(false);
    let service = grpc_harness::service_with_clock(&harness, std::sync::Arc::new(move || now), shutdown);
    let read = |req| service.get_run_updates(tonic::Request::new(req));
    let initial = read(a1_updates_wire::v1_request("run-1")).await.unwrap().into_inner();
    let window = a1_updates_wire::Window::decode(initial.encode_to_vec().as_slice()).unwrap();
    let mut req = a1_updates_wire::v1_request("run-1");
    req.epoch = Some(window.epoch);
    req.after_sequence = Some(window.next);
    files.append_records("run-1", &[step_complete_record("pending", "coder", 2, "2026-11-30T09:01:00Z")]);

    // Occupy the sole blocking thread before polling the public handler. No file
    // read can start until after its only waiter has been dropped.
    let (started, ready) = tokio::sync::oneshot::channel();
    let (release, held) = std::sync::mpsc::channel();
    let block = tokio::task::spawn_blocking(move || {
      started.send(()).unwrap();
      held.recv().unwrap();
    });
    ready.await.unwrap();
    let mut abandoned = read(req.clone());
    tokio::select! { biased;
      _ = &mut abandoned => panic!("read completed while the blocking thread was occupied"),
      _ = std::future::ready(()) => {}
    }
    drop(abandoned);
    release.send(()).unwrap();
    block.await.unwrap();
    tokio::task::spawn_blocking(|| ()).await.unwrap();

    // An adopted abandoned read would retain iteration 2 after this equal-length rewrite.
    files.overwrite_body_log_in_place("run-1", r#""iteration":2"#, r#""iteration":3"#);
    let reply = read(req).await.unwrap().into_inner();
    let fresh = a1_updates_wire::Window::decode(reply.encode_to_vec().as_slice()).unwrap();
    assert!(!fresh.reset && fresh.epoch == window.epoch);
    assert_eq!(fresh.records.len(), 1);
    assert_eq!(ProjectedRow::decode(fresh.records[0].as_slice()).unwrap().iteration, Some(3));
  });
}

#[tokio::test]
async fn a_cold_batch_cannot_discover_more_than_64_body_and_sidecar_files() {
  let harness = seeded_harness();
  let files = running_run_files(&harness);
  std::fs::write(files.body_log("run-1"), []).unwrap();
  let logs = files.run_dir("run-1").join("logs");
  for i in 0..40 {
    // One complete record per new file; no previous poll has discovered a name.
    append_text(&logs.join(format!("body-{i:02}.jsonl")), "{\"type\":\"step_start\",\"step\":\"plan\"}\n");
    append_text(
      &logs.join(format!("aux-{i:02}-provider-events.jsonl")),
      "{\"event_type\":\"tool_use\",\"step\":\"plan\"}\n",
    );
  }
  let server = start_server(&harness).await;
  let first = a1_updates_wire::poll_run(server.address, "run-1", None).await.unwrap();
  server.stop().await;
  assert!(first.reset && first.version == 1);
  assert!(first.records.len() <= 64, "first batch returned records from {} separate files", first.records.len());
}

#[tokio::test]
async fn an_oversized_body_line_does_not_hide_the_record_after_its_newline() {
  let harness = seeded_harness();
  let files = running_run_files(&harness);
  let server = start_server(&harness).await;
  let first = a1_updates_wire::poll_run(server.address, "run-1", None).await.unwrap();
  assert!(first.version == 1 && first.next > 0);
  let cursor = Some((first.epoch, first.next));
  append_text(&files.body_log("run-1"), &"x".repeat(2 * 1024 * 1024 + 37));
  let partial = a1_updates_wire::poll_run(server.address, "run-1", cursor).await.unwrap();
  assert!(partial.records.is_empty() && partial.epoch == first.epoch && partial.next == first.next);

  append_text(&files.body_log("run-1"), "\n");
  files.append_records("run-1", &[step_complete_record("review", "coder", 2, "2026-11-30T09:01:00Z")]);
  // Only one input file remains. Allow many polls so the test does not prescribe
  // a particular share of the per-batch budget for the pending line.
  for _ in 0..128 {
    let next = a1_updates_wire::poll_run(server.address, "run-1", cursor).await.unwrap();
    let rows = next.records.iter().map(|r| ProjectedRow::decode(r.as_slice()).unwrap());
    if rows.into_iter().any(|r| {
      r.kind == "step_complete" && r.iteration == Some(2) && r.at == Some(proto_timestamp(time("2026-11-30T09:01:00Z")))
    }) {
      assert!(next.omitted);
      server.stop().await;
      return;
    }
  }
  server.stop().await;
  panic!("no record after the terminated oversized line despite 128 polls of an unchanged body");
}

#[tokio::test]
async fn v1_local_record_envelopes_omit_unclassified_filenames() {
  let harness = seeded_harness();
  let fixture = running_run_files(&harness);
  fixture.append_records("run-1", &[benign_step()]);
  let body = fixture.run_dir("run-1").join("logs/unclassified-fixture-body.jsonl");
  std::fs::rename(fixture.body_log("run-1"), body).unwrap();
  let session = phase1_dir(&fixture, "run-1").join("unclassified-fixture-session.jsonl");
  append_text(&session, "{\"type\":\"tool_use\",\"step\":\"session-control\"}\n");

  let server = start_server(&harness).await;
  let window = a1_updates_wire::poll_run(server.address, "run-1", None).await.unwrap();
  server.stop().await;
  let records: Vec<_> = window
    .records
    .iter()
    .map(|wire| takt_dash_backend::takt_dash::v1::RunLogRecord::decode(wire.as_slice()).unwrap())
    .collect();
  let body = records
    .iter()
    .find(|row| row.recorded_at == Some(proto_timestamp(time("2026-11-13T09:11:00Z"))))
    .expect("body control record");
  let session = records.iter().find(|row| row.kind == "tool_use").expect("session control record");
  assert_eq!(body.source, "body");
  assert_eq!(session.source, "session");
  assert_eq!(
    [body, session].map(|row| row.filename.contains("unclassified-fixture-")),
    [false, false],
    "only classified envelope names can be public",
  );
}

#[tokio::test]
async fn v1_truncation_note_uses_only_a_typed_timestamp() {
  let harness = seeded_harness();
  let fixture = running_run_files(&harness);
  let body = fixture.body_log("run-1");
  let long_items = vec!["x".repeat(480); 40];
  append_text(
    &body,
    &format!(
      "{}\n",
      json!({
        "type": "step_complete", "step": "fixture-overflow", "iteration": 17, "items": long_items, "timestamp": { "unlisted": "fixture" },
      })
    ),
  );
  let server = start_server(&harness).await;
  let window = super::a1_updates_wire::poll_run(server.address, "run-1", None).await.unwrap();
  server.stop().await;
  let records: Vec<_> = window
    .records
    .iter()
    .map(|wire| takt_dash_backend::takt_dash::v1::RunLogRecord::decode(wire.as_slice()).unwrap())
    .collect();
  let record = records.iter().find(|r| r.iteration == Some(17)).expect("overflow record");
  let public: Value = serde_json::from_str(&record.redacted_json).unwrap();
  assert!(record.truncated && record.wire_size <= 16 * 1024);
  assert!(record.recorded_at.is_none() && public.get("timestamp").is_none(), "an untyped timestamp is absent");
}

#[tokio::test]
async fn v1_remote_record_omits_an_unparseable_timestamp() {
  let harness = seeded_remote_harness();
  let mut state = remote_run_state();
  state["runs"]["run-1"]["stepLogs"] = json!([
    {"index":0,"step":"plan","iteration":1,"status":"done","timestamp":"fixture invalid date"},
    {"index":1,"step":"review","iteration":2,"status":"done","timestamp":"2026-11-13T09:11:00Z"}
  ]);
  state["boundedStepLogs"] = json!({});
  harness.rewrite_state(state);
  let mut findings = Findings::default();
  let rows = projected_rows(&harness, &[], &mut findings).await;
  findings.finish();
  let invalid = rows.iter().find(|row| row.iteration == Some(1)).expect("step with the invalid timestamp");
  let valid = rows.iter().find(|row| row.iteration == Some(2)).expect("step with the valid timestamp");
  let invalid_json: Value = serde_json::from_str(&invalid.json).unwrap();
  let valid_json: Value = serde_json::from_str(&valid.json).unwrap();
  assert_eq!(valid.at, Some(proto_timestamp(time("2026-11-13T09:11:00Z"))));
  assert!(valid_json["timestamp"].is_string());
  assert!(invalid.at.is_none() && invalid_json.get("timestamp").is_none());
}

#[tokio::test]
async fn a_future_event_uses_the_same_fixed_class_as_an_unidentified_event() {
  let harness = seeded_harness();
  let fixture = running_run_files(&harness);
  let time_without_kind = "2026-11-13T09:30:00Z";
  let time_with_future_kind = "2026-11-13T09:31:00Z";
  fixture.append_records("run-1", &[
    json!({"timestamp": time_without_kind, "step": "fixture-step"}),
    json!({"timestamp": time_with_future_kind, "step": "fixture-step", "type": "fixture_future_event"}),
  ]);
  let mut findings = Findings::default();
  let rows = projected_rows(&harness, &[], &mut findings).await;
  findings.finish();
  let by_time = |stamp| {
    let at = proto_timestamp(time(stamp));
    rows.iter().find(|row| row.at.as_ref() == Some(&at)).expect("public record with a typed timestamp")
  };
  let default = by_time(time_without_kind);
  let unknown = by_time(time_with_future_kind);
  assert!(unknown.kind == default.kind && unknown.kind == "unknown", "the source cannot add a public event class");
  assert!(unknown.step.is_empty(), "an unidentified event does not publish a step");
  let public: Value = serde_json::from_str(&unknown.json).unwrap();
  assert_eq!(public["type"], "unknown");
  assert_eq!(public["kind"], "unknown");
  assert!(public
    .as_object()
    .unwrap()
    .keys()
    .all(|key| matches!(key.as_str(), "type" | "kind" | "timestamp" | "sequence")));
}

#[tokio::test]
async fn public_usage_keeps_zero_without_exposing_an_unsafe_integer() {
  let harness = seeded_harness();
  let fixture = running_run_files(&harness);
  fixture.append_records("run-1", &[json!({
    "type":"usage", "usage": { "input_tokens": 0, "output_tokens": 12, "total_tokens": (1_u64 << 53) }
  })]);
  let mut findings = Findings::default();
  let rows = projected_rows(&harness, &[], &mut findings).await;
  findings.finish();
  let usage = rows.iter().find(|row| row.kind == "usage").expect("known usage record");
  let public: Value = serde_json::from_str(&usage.json).unwrap();
  assert!(public["usage"]["input_tokens"] == 0 && public["usage"]["output_tokens"] == 12);
  assert!(public["usage"].get("total_tokens").is_none(), "a count outside the safe integer range is omitted");
}

#[tokio::test]
async fn public_known_record_keeps_an_object_event_and_omits_wrong_event_shapes() {
  let harness = seeded_harness();
  let fixture = running_run_files(&harness);
  let events = [json!({"type":"tool_use"}), json!("fixture"), json!(["fixture"]), Value::Null];
  for (i, event) in events.iter().enumerate() {
    fixture.append_records("run-1", &[json!({"type":"step_start","iteration":81+i,"event":event})]);
  }
  let mut findings = Findings::default();
  let rows = projected_rows(&harness, &[], &mut findings).await;
  findings.finish();
  let mut visible = Vec::new();
  for i in 0..events.len() {
    let row = rows.iter().find(|row| row.iteration == Some(81 + i as i32)).expect("known record");
    let public: Value = serde_json::from_str(&row.json).unwrap();
    assert_eq!(row.kind, "step_start");
    assert_eq!(public["iteration"], 81 + i);
    visible.push(public.get("event").cloned());
  }
  assert_eq!(visible, [Some(events[0].clone()), None, None, None]);
}

#[tokio::test]
async fn provider_event_envelopes_agree_with_the_nested_error_classification() {
  let harness = seeded_harness();
  let fixture = running_run_files(&harness);
  let keys = ["type", "event_type", "kind"];
  for (i, key) in keys.iter().enumerate() {
    fixture.append_records("run-1", &[json!({"kind":"provider_event","iteration":91+i,
      "timestamp":format!("2026-11-13T09:40:0{i}Z"), "event":{(*key):"error","data":{"isError":true}}})]);
  }
  let mut findings = Findings::default();
  let rows = projected_rows(&harness, &[], &mut findings).await;
  findings.finish();
  let mut observed = Vec::new();
  for (i, key) in keys.iter().enumerate() {
    let at = proto_timestamp(time(&format!("2026-11-13T09:40:0{i}Z")));
    let row = rows.iter().find(|row| row.at.as_ref() == Some(&at)).expect("known synthetic wrapper");
    let public: Value = serde_json::from_str(&row.json).unwrap();
    observed.push((row.kind.as_str(), public["event"][*key].clone(), public["event"]["data"]["isError"].clone()));
  }
  assert_eq!(observed, keys.map(|_| ("error", json!("error"), json!(true))));
}
