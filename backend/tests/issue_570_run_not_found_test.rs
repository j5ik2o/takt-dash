//! issue #570：run の記録が消えた run の詳細を、backend 不達（UNAVAILABLE）ではなく
//! 不在（NOT_FOUND）で返す。
//!
//! 本番と同じ形（`fileHost` を宣言しない常駐 HTTP の所属、ServerHost::Unknown）で、
//! GetRunDetail はローカルを読まずに takt_get_run だけを読みます。takt-mcp が run の記録が
//! 無いと明示して断ったときだけ NOT_FOUND にし、ほかの断りと輸送の失敗は UNAVAILABLE の
//! ままにします。

mod common;
mod grpc_harness;

use std::path::Path;

use common::*;
use grpc_harness::GrpcHarness;
use serde_json::json;
use takt_dash_backend::{poller::Poller, takt_dash::v1::GetRunDetailRequest};

const RUN_SLUG: &str = "20261201-101500-r570";

/// takt_get_run を `tool_error` の文面の isError で断らせた Unknown 所属で、RUN_SLUG の
/// GetRunDetail を1回要求する。`tool_error` が None なら、mock は解析できない空の応答を返す。
async fn request_detail_with(tool_error: Option<String>) -> tonic::Status {
  let mut state = json!({
    "goals": [],
    "tasks": [
      { "name": "task-570", "status": "completed", "runSlug": RUN_SLUG, "startedAt": "2026-12-01T01:00:00Z" }
    ]
  });
  if let Some(text) = tool_error {
    state["toolErrors"] = json!({ "takt_get_run": text });
  }
  let harness = GrpcHarness::builder()
    .single_project(project("takt-dash", Path::new("/placeholder")), server_meta(), state)
    .http_read()
    .without_file_host()
    .build();
  let mut poller = Poller::new(
    harness.config_path().to_path_buf(),
    harness.activity.clone(),
    harness.store.clone(),
    harness.changes.clone(),
    harness.registry.clone(),
  );
  poller.read_cycle_once().await.expect("定期読み取りが完了します");

  let server = grpc_harness::start_server(&harness).await;
  let mut client = grpc_harness::client(server.address).await;
  let result = client.get_run_detail(GetRunDetailRequest { run_slug: RUN_SLUG.to_owned() }).await;
  drop(client);
  server.stop().await;
  result.expect_err("takt_get_run が断った run の詳細はエラーです")
}

fn assert_upstream_failed(status: &tonic::Status) {
  assert_eq!(status.code(), tonic::Code::Unavailable, "{status:?}");
  assert_eq!(
    status.metadata().get("x-takt-dash-failure").and_then(|value| value.to_str().ok()),
    Some("upstream-failed")
  );
  assert_eq!(status.message(), "takt-mcp から取得できませんでした。");
}

#[tokio::test]
async fn run_not_found_from_takt_get_run_is_not_found() {
  let status = request_detail_with(Some(format!("Run read failed: Run not found: {RUN_SLUG}"))).await;

  assert_eq!(status.code(), tonic::Code::NotFound, "run の記録が無い run は 404 です: {status:?}");
  assert_eq!(status.message(), "run の記録が残っていません。");
}

#[tokio::test]
async fn missing_worktree_from_takt_get_run_is_not_found() {
  // worktree を消した後もタスクに worktreePath が残ると、takt は meta を読む前に worktree の
  // 不在で断ります。パスは takt が [path] に伏せます。
  let status = request_detail_with(Some("Run read failed: Worktree directory does not exist: [path]".to_owned())).await;

  assert_eq!(status.code(), tonic::Code::NotFound, "worktree ごと消えた run は 404 です: {status:?}");
  assert_eq!(status.message(), "run の記録が残っていません。");
}

#[tokio::test]
async fn run_not_found_for_another_run_slug_stays_upstream_failed() {
  let status = request_detail_with(Some("Run read failed: Run not found: 20261201-101500-other".to_owned())).await;

  assert_upstream_failed(&status);
}

#[tokio::test]
async fn other_takt_get_run_refusals_stay_upstream_failed() {
  for text in ["Run read failed: permission denied", "Run read failed: not found"] {
    let status = request_detail_with(Some(text.to_owned())).await;

    assert_upstream_failed(&status);
  }
}

#[tokio::test]
async fn unparsable_takt_get_run_response_stays_upstream_failed() {
  // mock は run の無い takt_get_run に空の JSON を返し、backend は解析できません。
  let status = request_detail_with(None).await;

  assert_upstream_failed(&status);
}
