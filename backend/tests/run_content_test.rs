//! gRPC の GetRunContent が、指定したレポートまたは指示書の本文だけを返し、run のディレクトリ
//! （レポートは `reports/` の下、指示書はプロジェクト側の
//! `interventions.jsonl`）の外を読まないことを 検証する。ローカルで読める run では、本文の取得でも
//! takt-mcp を起動も呼び出しもしない。
//!
//! ローカルで保存場所を解決できない run（tasks.yaml が無い、または対応表に載っていない）の
//! 本文は、レポートは takt_get_run の report 指定、指示書は instructions 指定（instructionId）
//! で返し、それでも読めなければ従来のステータスで返す。

#[path = "fixtures/a1_report_aliases.rs"]
mod a1_report_aliases;
mod common;
mod grpc_harness;

use std::path::Path;

use a1_report_aliases::{detail, listed_name};
use common::*;
use grpc_harness::{client, start_server, GrpcHarness};
use serde_json::json;
use takt_dash_backend::{
  model::{ExecutionStatus, GoalStatus, ProjectSnapshot},
  takt_dash::v1::{get_run_content_request::Target, GetRunContentRequest, GetRunContentResponse},
};

const WORKFLOW: &str = "development-core";
/// 計画が決めた本文の上限（1 MiB）。
const CONTENT_LIMIT_BYTES: usize = 1024 * 1024;
const SECRET: &str = "外の秘密の本文";

fn project_dir() -> &'static Path {
  Path::new("/abs/takt-dash")
}

/// 状態ストアに run-1 を持ち、プロジェクト側に run-1 の保存場所を持つ土台を作る。
fn seeded_harness() -> (GrpcHarness, RunFixture) {
  let harness =
    GrpcHarness::builder().single_project(project("takt-dash", project_dir()), server_meta(), json!({})).build();
  let snapshot = ProjectSnapshot {
    goals: vec![goal("g1", GoalStatus::Created, ExecutionStatus::Active)],
    tasks: vec![],
    inquiries: vec![],
    runs: vec![run("run-1", "implement", time("2026-11-13T09:06:00Z"))],
    notifications: vec![],
    proposals: vec![],
    ..ProjectSnapshot::empty()
  };
  harness.store.record_success("takt-dash", snapshot, time("2026-11-13T12:00:00Z"));
  let fixture = RunFixture::new(harness.project_dir());
  fixture.write_tasks(&[RunTaskLine { run_slug: Some("run-1"), source_run_slug: None }]);
  fixture.write_meta("run-1", &running_meta("implement", 1, WORKFLOW, "2026-11-13T09:00:00Z"));
  fixture.append_records("run-1", &[workflow_start_record(WORKFLOW)]);
  (harness, fixture)
}

fn report_request(run_slug: &str, filename: &str) -> GetRunContentRequest {
  GetRunContentRequest { run_slug: run_slug.to_owned(), target: Some(Target::ReportFilename(filename.to_owned())) }
}

fn instruction_request(run_slug: &str, instruction_id: i32) -> GetRunContentRequest {
  GetRunContentRequest { run_slug: run_slug.to_owned(), target: Some(Target::InstructionId(instruction_id)) }
}

async fn request_content(
  harness: &GrpcHarness,
  request: GetRunContentRequest,
) -> Result<GetRunContentResponse, tonic::Status> {
  let server = start_server(harness).await;
  let mut client = client(server.address).await;
  let result = client.get_run_content(request).await;
  server.stop().await;
  result.map(tonic::Response::into_inner)
}

/// 公開一覧と本文取得を同じサービスに送り、本文の取得が呼んだ MCP 操作だけを返す。
async fn request_listed_report(harness: &GrpcHarness, size: usize) -> (GetRunContentResponse, Vec<serde_json::Value>) {
  let server = start_server(harness).await;
  let mut c = client(server.address).await;
  let list = detail(&mut c, "run-1").await;
  let listing_calls = takt_get_run_calls(harness);
  assert!(listing_calls.iter().all(|call| call["view"] != "report"), "一覧取得でレポート本文を読まない");
  let before = listing_calls.len();
  let response = c
    .get_run_content(report_request("run-1", listed_name(&list, size)))
    .await
    .unwrap_or_else(|_| panic!("公開一覧から選んだ本文を取得できます"))
    .into_inner();
  let calls = takt_get_run_calls(harness).split_off(before);
  server.stop().await;
  (response, calls)
}

#[tokio::test]
async fn get_run_content_returns_only_the_requested_nested_report() {
  let (harness, fixture) = seeded_harness();
  fixture.write_report("run-1", "plan.md", "計画の本文");
  fixture.write_report("run-1", "sub/review.md", "レビュー本文");

  let (content, _) = request_listed_report(&harness, "レビュー本文".len()).await;

  assert_eq!(content.run_slug, "run-1");
  assert_eq!(content.content, "レビュー本文", "指定したレポートの本文だけを返します");
  assert_eq!(content.size_bytes, "レビュー本文".len() as i64);
  assert!(!content.truncated);
}

#[tokio::test]
async fn get_run_content_does_not_read_outside_the_reports_directory() {
  // run の外の secret.md、run の meta.json、reports/ の外を指すシンボリックリンク、.md 以外の名前、
  // 絶対パスのどれを指定しても、外の内容を返さず INVALID_ARGUMENT か NOT_FOUND を返す。
  let (harness, fixture) = seeded_harness();
  let run_dir = fixture.run_dir("run-1");
  let mut meta = running_meta("implement", 1, WORKFLOW, "2026-11-13T09:00:00Z");
  meta["task"] = json!(SECRET);
  fixture.write_meta("run-1", &meta);
  let outside = harness.project_dir().join("secret.md");
  std::fs::write(&outside, SECRET).expect("run の外にファイルを書けます");
  fixture.write_report("run-1", "plan.md", "計画の本文");
  fixture.write_report("run-1", "plan.txt", SECRET);
  std::os::unix::fs::symlink(&outside, run_dir.join("reports").join("link.md"))
    .expect("外を指すシンボリックリンクを作れます");
  let server = start_server(&harness).await;
  let mut client = client(server.address).await;

  for filename in [
    "link.md",
    "../meta.json",
    "../../../../secret.md",
    "/etc/hosts",
    outside.to_str().expect("一時ディレクトリのパスは UTF-8 です"),
    "plan.txt",
    "",
  ] {
    let result = client.get_run_content(report_request("run-1", filename)).await;

    match result {
      | Ok(response) => {
        let response = response.into_inner();
        panic!("report_filename={filename:?} は読みません。返った本文: {:?}", response.content);
      },
      | Err(status) => assert!(
        matches!(status.code(), tonic::Code::InvalidArgument | tonic::Code::NotFound),
        "report_filename={filename:?} は INVALID_ARGUMENT か NOT_FOUND です: {status:?}"
      ),
    }
  }
  let list = client
    .get_run_detail(takt_dash_backend::takt_dash::v1::GetRunDetailRequest {
      run_slug: "run-1".into(),
      ..Default::default()
    })
    .await
    .unwrap()
    .into_inner();
  assert_eq!(list.reports.iter().map(|report| report.filename.as_str()).collect::<Vec<_>>(), ["plan.md"]);
  server.stop().await;
}

#[tokio::test]
async fn get_run_content_rechecks_a_listed_nested_report_after_replacement() {
  let (harness, files) = seeded_harness();
  let relative = "private/review.md";
  let inside = "inside the listed report";
  files.write_report("run-1", relative, inside);
  let outside = harness.project_dir().join("outside.md");
  std::fs::write(&outside, "outside fixture").unwrap();
  let server = start_server(&harness).await;
  let mut c = client(server.address).await;
  let list = detail(&mut c, "run-1").await;
  let name = listed_name(&list, inside.len());
  let req = report_request("run-1", name);
  assert!(c.get_run_content(req.clone()).await.is_ok_and(|reply| reply.into_inner().content == inside));
  let original = files.run_dir("run-1").join("reports").join(relative);
  std::fs::remove_file(&original).unwrap();
  std::os::unix::fs::symlink(outside, original).unwrap();
  let result = c.get_run_content(req).await;
  server.stop().await;
  assert!(
    result.is_err_and(|status| matches!(status.code(), tonic::Code::InvalidArgument | tonic::Code::NotFound)),
    "公開済みの名前を解決した後も reports の外への読取を拒否する"
  );
}

#[tokio::test]
async fn get_run_content_returns_not_found_for_a_missing_report() {
  let (harness, fixture) = seeded_harness();
  fixture.write_report("run-1", "plan.md", "計画の本文");

  let status =
    request_content(&harness, report_request("run-1", "review.md")).await.expect_err("無いレポートは本文を返しません");

  assert_eq!(status.code(), tonic::Code::NotFound, "無いレポートは Not Found です: {status:?}");
}

#[tokio::test]
async fn get_run_content_truncates_a_report_larger_than_the_limit() {
  // 本文の上限を超えるレポートは上限までに切り詰め、truncated を立てて返す。
  let (harness, fixture) = seeded_harness();
  let large = "a".repeat(CONTENT_LIMIT_BYTES + 10);
  fixture.write_report("run-1", "large.md", &large);

  let (content, _) = request_listed_report(&harness, large.len()).await;

  assert!(content.truncated, "上限を超えた本文は truncated です");
  assert!(content.content.len() <= CONTENT_LIMIT_BYTES, "本文は上限以内です: {}", content.content.len());
  assert!(large.starts_with(&content.content), "切り詰めた本文はレポートの先頭部分です");
}

#[tokio::test]
async fn get_run_content_returns_only_the_requested_instruction() {
  let (harness, fixture) = seeded_harness();
  fixture.write_interventions("run-1", &[
    issued_event(1, "2026-11-13T08:50:00Z", "一つ目"),
    issued_event(2, "2026-11-13T08:55:00Z", "二つ目"),
  ]);

  let content = request_content(&harness, instruction_request("run-1", 2)).await.expect("指示書を取得できます");

  assert_eq!(content.run_slug, "run-1");
  assert_eq!(content.content, "二つ目", "指定した ID の指示書の本文だけを返します");
  assert!(!content.content.contains("一つ目"), "ほかの指示書の本文を含めません");
  assert!(!content.truncated);
}

#[tokio::test]
async fn get_run_content_rejects_unknown_and_non_positive_instruction_ids() {
  let (harness, fixture) = seeded_harness();
  fixture.write_interventions("run-1", &[issued_event(1, "2026-11-13T08:50:00Z", "一つ目")]);
  let server = start_server(&harness).await;
  let mut client = client(server.address).await;

  let missing = client.get_run_content(instruction_request("run-1", 3)).await.expect_err("無い ID は返しません");
  let zero = client.get_run_content(instruction_request("run-1", 0)).await.expect_err("0 の ID は拒否します");
  let negative = client.get_run_content(instruction_request("run-1", -1)).await.expect_err("負の ID は拒否します");
  server.stop().await;

  assert_eq!(missing.code(), tonic::Code::NotFound, "無い ID は Not Found です: {missing:?}");
  assert_eq!(zero.code(), tonic::Code::InvalidArgument, "0 は Invalid Argument です: {zero:?}");
  assert_eq!(negative.code(), tonic::Code::InvalidArgument, "負の ID は Invalid Argument です: {negative:?}");
}

#[tokio::test]
async fn get_run_content_returns_not_found_for_an_unknown_run_slug() {
  let (harness, fixture) = seeded_harness();
  fixture.write_report("run-1", "plan.md", "計画の本文");

  let status = request_content(&harness, report_request("does-not-exist", "plan.md"))
    .await
    .expect_err("状態ストアにない run は本文を返しません");

  assert_eq!(status.code(), tonic::Code::NotFound, "状態ストアにない run は Not Found です: {status:?}");
}

#[tokio::test]
async fn get_run_content_returns_not_found_for_a_report_of_a_cleaned_worktree() {
  // 掃除済みの worktree の run のレポートは、本文が残っていないため Not Found です。
  let (harness, fixture) = seeded_harness();
  std::fs::remove_dir_all(fixture.run_dir("run-1")).expect("プロジェクト側の run を消せます");
  let worktree =
    harness.project_dir().parent().expect("プロジェクトの cwd には親があります").join("takt-worktrees").join("wt-gone");
  fixture.write_worktree_tasks(&[WorktreeTaskLine {
    run_slug:        Some("run-1"),
    source_run_slug: None,
    worktree_path:   &worktree,
  }]);

  let status = request_content(&harness, report_request("run-1", "plan.md"))
    .await
    .expect_err("掃除済みの worktree のレポートは返しません");

  assert_eq!(status.code(), tonic::Code::NotFound, "掃除済みの run のレポートは Not Found です: {status:?}");
}

#[tokio::test]
async fn get_run_content_neither_starts_nor_calls_takt_mcp() {
  let (harness, fixture) = seeded_harness();
  fixture.write_report("run-1", "plan.md", "計画の本文");
  fixture.write_interventions("run-1", &[issued_event(1, "2026-11-13T08:50:00Z", "一つ目")]);
  let server = start_server(&harness).await;
  let mut client = client(server.address).await;

  let list = detail(&mut client, "run-1").await;
  let name = listed_name(&list, "計画の本文".len());
  client.get_run_content(report_request("run-1", name)).await.expect("レポートを取得できます");
  client.get_run_content(instruction_request("run-1", 1)).await.expect("指示書を取得できます");
  server.stop().await;

  let processes = harness.recorded_processes();
  let calls = harness.recorded_calls();
  assert!(processes.is_empty(), "GetRunContent は takt-mcp を起動しません");
  assert!(calls.is_empty(), "GetRunContent は takt-mcp の道具を呼びません: {calls:?}");
}

/// 状態ストアに run-1 だけを持ち、ローカルに run の保存場所を作らない土台。`state` は mock
/// の状態です。
fn remote_harness(state: serde_json::Value) -> GrpcHarness {
  seed_remote_run(
    GrpcHarness::builder().single_project(project("takt-dash", project_dir()), server_meta(), state).build(),
  )
}

fn seed_remote_run(harness: GrpcHarness) -> GrpcHarness {
  let snapshot = ProjectSnapshot {
    goals: vec![goal("g1", GoalStatus::Created, ExecutionStatus::Active)],
    tasks: vec![],
    inquiries: vec![],
    runs: vec![run("run-1", "implement", time("2026-11-13T09:06:00Z"))],
    notifications: vec![],
    proposals: vec![],
    ..ProjectSnapshot::empty()
  };
  harness.store.record_success("takt-dash", snapshot, time("2026-11-13T12:00:00Z"));
  harness
}

/// takt_get_run が run-1 のレポート `filename` の本文として `content` を返す mock の状態。
fn remote_report_state(filename: &str, content: &str) -> serde_json::Value {
  json!({
    "runs": {
      "run-1": {
        "runSlug": "run-1",
        "status": "running",
        "reports": [ { "filename": filename, "sizeBytes": content.len(), "content": content } ]
      }
    }
  })
}

/// 記録された takt_get_run の呼び出しの引数を返す。
fn takt_get_run_calls(harness: &GrpcHarness) -> Vec<serde_json::Value> {
  harness.recorded_calls().into_iter().filter(|call| call.name == "takt_get_run").map(|call| call.arguments).collect()
}

/// takt_get_run の report 指定でレポート本文を読んだことを確かめる。
fn assert_read_through_takt_get_run(calls: &[serde_json::Value], filename: &str) {
  assert!(!calls.is_empty(), "ローカルで読めない run のレポートは takt_get_run で読みます: {calls:?}");
  for call in calls {
    assert_eq!(call["runSlug"], json!("run-1"));
    assert_eq!(call["view"], json!("report"), "本文は view report で読みます: {call:?}");
    assert_eq!(call["report"], json!(filename), "対象のレポートを指定します: {call:?}");
  }
}

#[tokio::test]
async fn get_run_content_reads_a_report_of_a_run_without_a_local_task_table_from_takt_get_run() {
  // リモートのサーバーのプロジェクトは、ローカルに tasks.yaml が無く保存場所を読めない。その run の
  // レポート本文は takt_get_run の report 指定で返す。ローカルの読み取りだけに頼る実装は
  // Unavailable で落ちる。
  let harness = remote_harness(remote_report_state("remote-plan.md", "リモートの計画本文"));

  let (content, calls) = request_listed_report(&harness, "リモートの計画本文".len()).await;

  assert_eq!(content.run_slug, "run-1");
  assert_eq!(content.content, "リモートの計画本文", "本文は takt_get_run の値です");
  assert_eq!(content.size_bytes, "リモートの計画本文".len() as i64);
  assert!(!content.truncated);
  assert_read_through_takt_get_run(&calls, "remote-plan.md");
}

#[tokio::test]
async fn get_run_content_reads_a_report_of_a_run_missing_from_the_task_table_from_takt_get_run() {
  // ローカルの tasks.yaml に載っていない run のレポート本文も、takt_get_run の値で返す。
  // ローカルの読み取りだけに頼る実装は Not Found で落ちる。
  let harness = remote_harness(remote_report_state("remote-plan.md", "リモートの計画本文"));
  let fixture = RunFixture::new(harness.project_dir());
  fixture.write_tasks(&[RunTaskLine { run_slug: Some("other-run"), source_run_slug: None }]);

  let (content, calls) = request_listed_report(&harness, "リモートの計画本文".len()).await;

  assert_eq!(content.content, "リモートの計画本文", "本文は takt_get_run の値です");
  assert!(!content.truncated);
  assert_read_through_takt_get_run(&calls, "remote-plan.md");
}

#[tokio::test]
async fn get_run_content_reads_a_remote_report_larger_than_one_page_in_full() {
  // takt_get_run は1回の応答で最大 4096 バイトしか本文を返さない。それより大きいレポートも、
  // nextOffset をたどって全体を返す。最初のページだけで止める実装はここで落ちる。
  // 本文は3バイトの文字で作り、ページの境界が文字の途中に来ても本文を壊さないことも確かめる。
  let large = "あ".repeat(3000);
  let harness = remote_harness(remote_report_state("large.md", &large));

  let (content, calls) = request_listed_report(&harness, large.len()).await;

  assert_eq!(content.content.len(), large.len(), "本文の全体を返します");
  assert!(content.content == large, "本文をページの境界で壊さずにつなぎます");
  assert_eq!(content.size_bytes, large.len() as i64, "size_bytes はレポート全体の大きさです");
  assert!(!content.truncated, "全体を返した本文は truncated ではありません");
  assert!(calls.len() >= 3, "4096 バイトを超える本文はページをたどって読みます: {calls:?}");
  assert_read_through_takt_get_run(&calls, "large.md");
}

#[tokio::test]
async fn get_run_content_returns_fixed_not_found_without_calling_upstream_for_an_unlisted_name() {
  // 上流には実在する合成レポートでも、一覧で公開されていない元名からは解決しない。
  let harness = remote_harness(remote_report_state("remote-plan.md", "リモートの計画本文"));
  let status = request_content(&harness, report_request("run-1", "remote-plan.md")).await.expect_err("未登録名");

  assert_eq!(status.code(), tonic::Code::NotFound);
  assert_eq!(status.message(), "レポートが見つかりません。");
  assert!(harness.recorded_calls().is_empty(), "未登録名を上流で探さない");
}

#[tokio::test]
async fn get_run_content_classifies_transport_failure_for_a_listed_remote_report() {
  let filename = "remote-plan.md";
  let body = "リモートの計画本文";
  let mut state = remote_report_state(filename, body);
  let harness = remote_harness(state.clone());
  let server = start_server(&harness).await;
  let mut c = client(server.address).await;
  let list = detail(&mut c, "run-1").await;
  let published = listed_name(&list, body.len());
  assert!(is_reserved_report_alias(published));
  let before = takt_get_run_calls(&harness).len();

  state["transportErrors"] = json!(["takt_get_run"]);
  harness.rewrite_state(state);
  let status = c.get_run_content(report_request("run-1", published)).await.expect_err("一覧取得後の上流切断");
  server.stop().await;

  let calls = takt_get_run_calls(&harness);
  assert_read_through_takt_get_run(&calls[before..], filename);
  let kind = status.metadata().get("x-takt-dash-failure").and_then(|value| value.to_str().ok());
  let fixed_summary = status.message() == "takt-mcp から取得できませんでした。";
  assert_eq!(
    (status.code(), kind, fixed_summary),
    (tonic::Code::Unavailable, Some("upstream-failed"), true),
    "一覧から選んだ遠隔レポートの輸送失敗は固定の上流分類と要約を返す"
  );
}

// The run is known to the dashboard but absent from the local task table.
// Publish and read the remote report before changing only the upstream reply.
async fn listed_http_report_failure(setting: &str, reply: serde_json::Value) -> tonic::Status {
  let filename = "remote-plan.md";
  let body = "sample report";
  let mut state = remote_report_state(filename, body);
  let harness = seed_remote_run(
    GrpcHarness::builder()
      .single_project(project("takt-dash", project_dir()), server_meta(), state.clone())
      .http_read()
      .build(),
  );
  RunFixture::new(harness.project_dir())
    .write_tasks(&[RunTaskLine { run_slug: Some("other-run"), source_run_slug: None }]);
  let server = start_server(&harness).await;
  let mut c = client(server.address).await;
  let list = detail(&mut c, "run-1").await;
  let name = listed_name(&list, body.len());
  assert!(is_reserved_report_alias(name));
  let request = report_request("run-1", name);
  assert_eq!(c.get_run_content(request.clone()).await.unwrap().into_inner().content, body);
  let before = harness.http_recorded_calls().len();
  state[setting] = json!({ "takt_get_run": reply });
  harness.rewrite_state(state);
  let status = c.get_run_content(request).await.expect_err("上流が本文を返せない");
  server.stop().await;
  assert!(harness.http_recorded_calls()[before..].iter().any(|call| call["name"] == "takt_get_run"
    && call["arguments"]["view"] == "report"
    && call["arguments"]["report"] == filename));
  status
}

fn assert_content_failure(status: tonic::Status, code: tonic::Code, class: &str, summary: &str) {
  let kind = status.metadata().get("x-takt-dash-failure").and_then(|value| value.to_str().ok());
  assert_eq!((status.code(), kind, status.message() == summary), (code, Some(class), true));
}

#[tokio::test]
async fn explicit_http_504_on_listed_content_is_upstream_slow() {
  let status = listed_http_report_failure("httpStatus", json!(504)).await;
  assert_content_failure(
    status,
    tonic::Code::DeadlineExceeded,
    "upstream-slow",
    "takt-mcp からの取得に時間がかかっています。",
  );
}

async fn assert_unlisted_run_upstream_failure(setting: &str, reply: serde_json::Value) {
  let status = listed_http_report_failure(setting, reply).await;
  assert_content_failure(status, tonic::Code::Unavailable, "upstream-failed", "takt-mcp から取得できませんでした。");
}

#[tokio::test]
async fn malformed_report_for_a_locally_unlisted_run_is_upstream_failed() {
  let result = json!({"content": [{"type": "text", "text": json!({"runSlug": "run-1", "report": []}).to_string()}]});
  assert_unlisted_run_upstream_failure("rpcReplies", json!({ "result": result })).await;
}

#[tokio::test]
async fn tool_error_for_a_locally_unlisted_run_is_upstream_failed() {
  assert_unlisted_run_upstream_failure("toolErrors", json!("synthetic read failure")).await;
}

#[tokio::test]
async fn legacy_report_absence_text_after_listing_is_upstream_failed() {
  assert_unlisted_run_upstream_failure("toolErrors", json!("Run read failed: Selected report does not exist")).await;
}

#[tokio::test]
async fn rpc_error_for_a_locally_unlisted_run_is_upstream_failed() {
  let error = json!({"code": -32603, "message": "synthetic internal error"});
  assert_unlisted_run_upstream_failure("rpcReplies", json!({ "error": error })).await;
}

#[tokio::test]
async fn an_unpublished_report_name_is_not_found_even_when_the_local_task_table_omits_the_run() {
  let mut state = remote_report_state("remote-plan.md", "リモートの計画本文");
  state["isError"] = json!(["takt_get_run"]);
  let harness = remote_harness(state);
  let fixture = RunFixture::new(harness.project_dir());
  fixture.write_tasks(&[RunTaskLine { run_slug: Some("other-run"), source_run_slug: None }]);

  let status = request_content(&harness, report_request("run-1", "remote-plan.md"))
    .await
    .expect_err("未登録の元名を直接指定しても本文を返さない");

  assert_eq!(status.code(), tonic::Code::NotFound);
  assert_eq!(status.message(), "レポートが見つかりません。");
  assert!(harness.recorded_calls().is_empty(), "未登録名は上流への問い合わせ前に不在が確定する");
}

/// takt_get_run が run-1 の指示書として返す mock の状態。指示書は本文（content）まで含む。
fn remote_instruction_state(instructions: serde_json::Value) -> serde_json::Value {
  json!({
    "runs": {
      "run-1": {
        "runSlug": "run-1",
        "status": "running",
        "instructions": instructions
      }
    }
  })
}

/// takt_get_run の instructions 指定（instructionId）で指示書の本文を読んだことを確かめる。
fn assert_read_instruction_through_takt_get_run(harness: &GrpcHarness, instruction_id: i64) {
  let calls = takt_get_run_calls(harness);
  assert!(!calls.is_empty(), "ローカルで読めない run の指示書は takt_get_run で読みます: {calls:?}");
  for call in &calls {
    assert_eq!(call["runSlug"], json!("run-1"));
    assert_eq!(call["view"], json!("instructions"), "本文は view instructions で読みます: {call:?}");
    assert_eq!(call["instructionId"], json!(instruction_id), "対象の指示書を指定します: {call:?}");
  }
}

#[tokio::test]
async fn get_run_content_reads_an_instruction_of_a_run_without_a_local_task_table_from_takt_get_run() {
  // リモートのサーバーのプロジェクトは、ローカルに tasks.yaml が無く保存場所を読めない。その run の
  // 指示書の本文は takt_get_run の instructions 指定（instructionId）で返す。ローカルの
  // interventions.jsonl だけに頼る実装は Not Found で落ちて、詳細ページの指示書が開けない。
  let harness = remote_harness(remote_instruction_state(json!([
    { "instructionId": 1, "issuedAt": "2026-11-13T08:50:00Z", "state": "pending", "content": "一つ目" },
    { "instructionId": 2, "issuedAt": "2026-11-13T08:55:00Z", "state": "deliveredSameSession", "content": "二つ目" },
  ])));

  let content = request_content(&harness, instruction_request("run-1", 2))
    .await
    .expect("ローカルで読めない run の指示書も取得できます");

  assert_eq!(content.run_slug, "run-1");
  assert_eq!(content.content, "二つ目", "指定した ID の指示書の本文だけを返します");
  assert!(!content.content.contains("一つ目"), "ほかの指示書の本文を含めません");
  assert_eq!(content.size_bytes, "二つ目".len() as i64);
  assert!(!content.truncated);
  assert_read_instruction_through_takt_get_run(&harness, 2);
}

#[tokio::test]
async fn get_run_content_reads_an_instruction_of_a_run_missing_from_the_task_table_from_takt_get_run() {
  // ローカルの tasks.yaml に載っていない run の指示書の本文も、takt_get_run の値で返す。
  let harness = remote_harness(remote_instruction_state(json!([
    { "instructionId": 1, "issuedAt": "2026-11-13T08:50:00Z", "state": "pending", "content": "リモートの指示本文" },
  ])));
  let fixture = RunFixture::new(harness.project_dir());
  fixture.write_tasks(&[RunTaskLine { run_slug: Some("other-run"), source_run_slug: None }]);

  let content =
    request_content(&harness, instruction_request("run-1", 1)).await.expect("対応表に無い run の指示書も取得できます");

  assert_eq!(content.content, "リモートの指示本文", "本文は takt_get_run の値です");
  assert!(!content.truncated);
  assert_read_instruction_through_takt_get_run(&harness, 1);
}

#[tokio::test]
async fn get_run_content_reads_a_remote_instruction_larger_than_one_page_in_full() {
  // takt_get_run は1回の応答で最大 4096 バイトしか本文を返さない。それより大きい指示書も、
  // nextOffset をたどって全体を返す。本文は3バイトの文字で作り、ページの境界が文字の途中に
  // 来ても本文を壊さないことも確かめる。
  let large = "あ".repeat(3000);
  let harness = remote_harness(remote_instruction_state(json!([
    { "instructionId": 1, "issuedAt": "2026-11-13T08:50:00Z", "state": "pending", "content": large },
  ])));

  let content =
    request_content(&harness, instruction_request("run-1", 1)).await.expect("大きなリモートの指示書も返します");

  assert_eq!(content.content.len(), large.len(), "本文の全体を返します");
  assert!(content.content == large, "本文をページの境界で壊さずにつなぎます");
  assert_eq!(content.size_bytes, large.len() as i64, "size_bytes は指示書全体の大きさです");
  assert!(!content.truncated, "全体を返した本文は truncated ではありません");
  let calls = takt_get_run_calls(&harness);
  assert!(calls.len() >= 3, "4096 バイトを超える本文はページをたどって読みます: {calls:?}");
  assert_read_instruction_through_takt_get_run(&harness, 1);
}

#[tokio::test]
async fn legacy_instruction_absence_text_for_a_locally_unlisted_run_is_upstream_failed() {
  // ローカルの tasks.yaml に載っておらず、takt_get_run でも読めない run の指示書は Not Found
  // です。
  let mut state = remote_instruction_state(json!([
    { "instructionId": 1, "issuedAt": "2026-11-13T08:50:00Z", "state": "pending", "content": "リモートの指示本文" },
  ]));
  state["toolErrors"] = json!({ "takt_get_run": "Run read failed: Selected instruction does not exist" });
  let harness = remote_harness(state);
  let fixture = RunFixture::new(harness.project_dir());
  fixture.write_tasks(&[RunTaskLine { run_slug: Some("other-run"), source_run_slug: None }]);

  let status = request_content(&harness, instruction_request("run-1", 1))
    .await
    .expect_err("対応表に無く takt_get_run でも読めない run の指示書は返しません");

  assert_read_instruction_through_takt_get_run(&harness, 1);
  assert_content_failure(status, tonic::Code::Unavailable, "upstream-failed", "takt-mcp から取得できませんでした。");
}

#[tokio::test]
async fn get_run_content_keeps_unavailable_for_an_instruction_when_neither_can_be_read() {
  // ローカルの tasks.yaml を読めず、takt_get_run も失敗する run の指示書は、従来どおり
  // Unavailable です。
  let mut state = remote_instruction_state(json!([
    { "instructionId": 1, "issuedAt": "2026-11-13T08:50:00Z", "state": "pending", "content": "リモートの指示本文" },
  ]));
  state["isError"] = json!(["takt_get_run"]);
  let harness = remote_harness(state);

  let status = request_content(&harness, instruction_request("run-1", 1))
    .await
    .expect_err("どちらでも読めない run の指示書は返しません");

  assert_eq!(status.code(), tonic::Code::Unavailable, "読めない run は Unavailable です: {status:?}");
  assert!(!takt_get_run_calls(&harness).is_empty(), "ローカルで読めない run は takt_get_run を試します");
}

#[tokio::test]
async fn get_run_content_does_not_call_takt_mcp_for_a_report_of_a_cleaned_worktree() {
  // 掃除済みの worktree の run は、takt_get_run が本文を返せる状態でも MCP を呼ばずに Not Found
  // です。
  let harness = remote_harness(remote_report_state("plan.md", "リモートの計画本文"));
  let fixture = RunFixture::new(harness.project_dir());
  let worktree =
    harness.project_dir().parent().expect("プロジェクトの cwd には親があります").join("takt-worktrees").join("wt-gone");
  fixture.write_worktree_tasks(&[WorktreeTaskLine {
    run_slug:        Some("run-1"),
    source_run_slug: None,
    worktree_path:   &worktree,
  }]);

  let status = request_content(&harness, report_request("run-1", "plan.md"))
    .await
    .expect_err("掃除済みの worktree のレポートは返しません");

  assert_eq!(status.code(), tonic::Code::NotFound, "掃除済みの run のレポートは Not Found です: {status:?}");
  let calls = harness.recorded_calls();
  assert!(calls.is_empty(), "保存場所が残っていない run では takt-mcp の道具を呼びません: {calls:?}");
}
