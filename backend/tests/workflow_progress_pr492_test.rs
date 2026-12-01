//! PR #492（#280）未解決レビュースレッドのうち、採る（製品修正）と判定した
//! backend 側 4 件の固定赤テスト。
//!
//! 1. `enrich_step_progress` が縮退対象エラーで失敗し、`apply_bundle_step_progress` で
//!    位置・総数が埋まらない場合（入れ子 step など）に前回サイクルの位置・総数を保持する
//! 2. `takt_get_workflow` が `TransportError::ProcessExited` 等の縮退対象外エラーを返した
//!    場合は、検証済み bundle があってもエラーを伝播する
//! 3. `workflow_progress` だけが変化したサイクルでも `StoreSignature` が変化を検出し、 `WatchState`
//!    購読者へ通知する
//! 4. `root.nodeId` 等が 64 KiB を超えて全 node 削除後も上限に収まらない場合は `workflow_progress`
//!    を `None` へ縮退する

mod common;
mod grpc_harness;

use std::{
  fs,
  future::Future,
  path::{Path, PathBuf},
  pin::Pin,
};

use common::*;
use grpc_harness::{client, start_server, GrpcHarness};
use prost::Message as _;
use serde_json::{json, Value};
use takt_dash_backend::{
  domain::GoalId,
  mcp::{CallError, ReadToolSet, ToolCaller, ToolError, TransportError},
  model::{ExecutionStatus, GoalStatus, ProjectSnapshot},
  poller::Poller,
  run_progress::run_log_handle,
  takt_dash::v1::GetRunDetailRequest,
};

const WORKFLOW: &str = "taktdash-change";
const DETAIL_WORKFLOW_PROGRESS_FIELD: u32 = 33;

const DEF_JSON: &str = r#"{"id":"taktdash-change","initialStep":"mark_in_progress","steps":[{"kind":"system","name":"mark_in_progress","rules":[{"condition":"ok","next":"develop"}]},{"kind":"workflow_call","name":"develop","rules":[{"condition":"ok","next":"COMPLETE"}]}]}"#;
const DEF_SHA256: &str = "6377bac0b31dd5a85dfdaec06ffc229eb15dbb2515c7ba940d6114dd5bf554a0";

fn project_dir() -> &'static Path {
  Path::new("/abs/takt-dash")
}

fn top_level_wire_fields(bytes: &[u8]) -> Vec<u32> {
  let mut fields = Vec::new();
  let mut pos = 0;
  while pos < bytes.len() {
    let Some((tag, next)) = read_varint(bytes, pos) else { break };
    pos = next;
    let field_number = (tag >> 3) as u32;
    let wire_type = tag & 0x7;
    fields.push(field_number);
    match wire_type {
      | 0 => {
        let Some((_, after)) = read_varint(bytes, pos) else { break };
        pos = after;
      },
      | 1 => pos = pos.saturating_add(8),
      | 2 => {
        let Some((len, after)) = read_varint(bytes, pos) else { break };
        pos = after.saturating_add(len as usize);
      },
      | 5 => pos = pos.saturating_add(4),
      | _ => break,
    }
  }
  fields
}

fn read_varint(bytes: &[u8], mut pos: usize) -> Option<(u64, usize)> {
  let mut value = 0u64;
  let mut shift = 0u32;
  while pos < bytes.len() && shift < 64 {
    let byte = bytes[pos];
    pos += 1;
    value |= u64::from(byte & 0x7f) << shift;
    if byte & 0x80 == 0 {
      return Some((value, pos));
    }
    shift += 7;
  }
  None
}

fn write_bundle_with_node_id(run_dir: &Path, root_node_id: &str, def_body: &str, declared_sha256: &str) -> PathBuf {
  let bundle_dir = run_dir.join("workflow-bundle");
  let objects_dir = bundle_dir.join("objects");
  fs::create_dir_all(&objects_dir).expect("bundle objects ディレクトリを作れます");
  let def_rel = format!("objects/{declared_sha256}.json");
  fs::write(bundle_dir.join(&def_rel), def_body).expect("定義オブジェクトを書けます");
  let manifest = json!({
    "formatVersion": 1,
    "root": { "nodeId": root_node_id, "object": def_rel, "sha256": declared_sha256 },
  });
  let manifest_path = bundle_dir.join("manifest.json");
  fs::write(&manifest_path, serde_json::to_string(&manifest).expect("manifest JSON")).expect("manifest を書けます");
  manifest_path
}

struct WorkflowErrorCaller {
  workflow_error: fn() -> CallError,
}

impl ToolCaller for WorkflowErrorCaller {
  fn call_tool<'a>(
    &'a mut self,
    name: &'a str,
    _arguments: Value,
  ) -> Pin<Box<dyn Future<Output = Result<String, CallError>> + Send + 'a>> {
    let make_err = self.workflow_error;
    Box::pin(async move {
      match name {
        | "takt_list_goals" => Ok(json!({ "goals": [], "nextOffset": null }).to_string()),
        | "takt_list_tasks" => Ok(
          json!({
            "tasks": [{
              "name": "develop",
              "goalId": null,
              "status": "running",
              "startedAt": "2026-11-13T09:00:00Z",
              "runSlug": "run-1"
            }],
            "nextOffset": null
          })
          .to_string(),
        ),
        | "takt_list_standalone_inquiries" => Ok(json!({ "inquiries": [], "nextOffset": null }).to_string()),
        | "takt_list_goal_registration_proposals" => Ok(json!({ "proposals": [], "nextOffset": null }).to_string()),
        | "takt_get_workflow" => Err(make_err()),
        | other => panic!("予期しない道具呼び出し: {other}"),
      }
    })
  }

  fn connection_key(&self) -> String {
    "fake-pr492".to_owned()
  }
}

#[tokio::test]
async fn pr492_t1_enrich_failure_with_unmatched_bundle_step_keeps_previous_step_numbers() {
  let tmp = tempfile::tempdir().expect("一時プロジェクトを作れます");
  let fixture = RunFixture::new(tmp.path());
  fixture.write_tasks(&[RunTaskLine { run_slug: Some("run-1"), source_run_slug: None }]);
  // meta.json の currentStep が bundle.nodes に無い入れ子 step 名のため、
  // apply_bundle_step_progress では current_step_number / total_steps を埋められない。
  fixture.write_meta("run-1", &running_meta("nested_child_step", 2, WORKFLOW, "2026-11-13T09:00:00Z"));
  fixture.append_records("run-1", &[
    workflow_start_record(WORKFLOW),
    step_start_record("mark_in_progress", WORKFLOW, 1, "2026-11-13T09:01:00Z", &["mark_in_progress"]),
  ]);
  write_bundle_with_node_id(&fixture.run_dir("run-1"), WORKFLOW, DEF_JSON, DEF_SHA256);

  let mut prev_run = run("run-1", "develop", time("2026-11-13T09:05:00Z"));
  prev_run.current_step_number = Some(2);
  prev_run.total_steps = Some(4);
  let prev = ProjectSnapshot { runs: vec![prev_run], ..ProjectSnapshot::empty() };

  let mut caller = WorkflowErrorCaller { workflow_error: || CallError::Transport(TransportError::Timeout(15)) };
  let handle = run_log_handle(tmp.path().to_path_buf());
  let snapshot = ReadToolSet::new(&mut caller, tmp.path().to_path_buf())
    .read_snapshot(Some(&prev), &handle)
    .await
    .expect("タイムアウト時は前回値へ縮退して成功する");

  let current = snapshot.runs.first().expect("run-1 が含まれる");
  assert_eq!(
    (current.current_step_number, current.total_steps),
    (Some(2), Some(4)),
    "bundle 側で位置・総数を埋められない場合は前回サイクルの位置・総数を維持する"
  );
}

#[tokio::test]
async fn pr492_t2_non_degradable_transport_error_propagates_even_with_verified_bundle() {
  let tmp = tempfile::tempdir().expect("一時プロジェクトを作れます");
  let fixture = RunFixture::new(tmp.path());
  fixture.write_tasks(&[RunTaskLine { run_slug: Some("run-1"), source_run_slug: None }]);
  fixture.write_meta("run-1", &running_meta("develop", 2, WORKFLOW, "2026-11-13T09:00:00Z"));
  fixture.append_records("run-1", &[
    workflow_start_record(WORKFLOW),
    step_start_record("develop", WORKFLOW, 2, "2026-11-13T09:01:00Z", &["develop"]),
  ]);
  write_bundle_with_node_id(&fixture.run_dir("run-1"), WORKFLOW, DEF_JSON, DEF_SHA256);

  let mut caller = WorkflowErrorCaller { workflow_error: || CallError::Transport(TransportError::ProcessExited) };
  let handle = run_log_handle(tmp.path().to_path_buf());
  let result = ReadToolSet::new(&mut caller, tmp.path().to_path_buf()).read_snapshot(None, &handle).await;

  assert!(
    matches!(result, Err(ToolError::Transport(TransportError::ProcessExited))),
    "bundle があっても ProcessExited のような縮退対象外の輸送エラーは伝播させる: {result:?}"
  );
}

#[tokio::test]
async fn pr492_t3_workflow_progress_change_notifies_watch_state_subscribers() {
  let state = json!({
    "tasks": [
      { "name": "develop", "goalId": "g1", "status": "running", "startedAt": "2026-11-13T09:00:00Z", "runSlug": "run-1", "currentStep": "develop" }
    ],
    "workflows": {
      "taktdash-change": ["mark_in_progress", "develop"]
    }
  });
  let harness =
    GrpcHarness::builder().single_project(project("takt-dash", project_dir()), server_meta(), state).build();
  let fixture = RunFixture::new(harness.project_dir());
  fixture.write_tasks(&[RunTaskLine { run_slug: Some("run-1"), source_run_slug: None }]);
  fixture.write_meta("run-1", &running_meta("develop", 2, WORKFLOW, "2026-11-13T09:00:00Z"));
  fixture.append_records("run-1", &[
    workflow_start_record(WORKFLOW),
    step_start_record("mark_in_progress", WORKFLOW, 1, "2026-11-13T09:01:00Z", &["mark_in_progress"]),
    step_complete_record("mark_in_progress", "system", 1, "2026-11-13T09:02:00Z"),
    step_start_record("develop", WORKFLOW, 2, "2026-11-13T09:03:00Z", &["develop"]),
  ]);

  let mut changes = harness.changes.subscribe();
  let mut poller = Poller::new(
    harness.config_path().to_path_buf(),
    harness.activity.clone(),
    harness.store.clone(),
    harness.changes.clone(),
    harness.registry.clone(),
  );
  poller.read_cycle_once().await.expect("1サイクル目が成功する");
  while changes.try_recv().is_ok() {}

  // RunEntry（snapshot）は変えず、workflow-bundle だけを追加する。
  write_bundle_with_node_id(&fixture.run_dir("run-1"), WORKFLOW, DEF_JSON, DEF_SHA256);
  poller.read_cycle_once().await.expect("2サイクル目が成功する");
  poller.shutdown().await;

  assert!(changes.try_recv().is_ok(), "workflow_progress の追加・変化だけでも WatchState 購読者へ変化通知を送る");
}

#[tokio::test]
async fn pr492_t4_oversized_root_node_id_exceeding_64kib_degrades_to_none() {
  let harness =
    GrpcHarness::builder().single_project(project("takt-dash", project_dir()), server_meta(), json!({})).build();
  let mut stored_run = run("run-1", "develop", time("2026-11-13T09:06:00Z"));
  stored_run.goal_id = Some(GoalId::try_from("g1").expect("有効なゴール ID"));
  let snapshot = ProjectSnapshot {
    goals: vec![goal("g1", GoalStatus::Created, ExecutionStatus::Active)],
    runs: vec![stored_run],
    ..ProjectSnapshot::empty()
  };
  harness.store.record_success("takt-dash", snapshot, time("2026-11-13T12:00:00Z"));

  let fixture = RunFixture::new(harness.project_dir());
  fixture.write_tasks(&[RunTaskLine { run_slug: Some("run-1"), source_run_slug: None }]);
  fixture.write_meta("run-1", &running_meta("develop", 2, WORKFLOW, "2026-11-13T09:00:00Z"));
  fixture.append_records("run-1", &[
    workflow_start_record(WORKFLOW),
    step_start_record("develop", WORKFLOW, 2, "2026-11-13T09:03:00Z", &["develop"]),
  ]);
  let huge_node_id = "n".repeat(70_000);
  write_bundle_with_node_id(&fixture.run_dir("run-1"), &huge_node_id, DEF_JSON, DEF_SHA256);

  let server = start_server(&harness).await;
  let mut grpc_client = client(server.address).await;
  let detail = grpc_client
    .get_run_detail(GetRunDetailRequest { run_slug: "run-1".to_owned() })
    .await
    .expect("GetRunDetail が成功する")
    .into_inner();
  server.stop().await;

  let detail_bytes = detail.encode_to_vec();
  assert!(
    !top_level_wire_fields(&detail_bytes).contains(&DETAIL_WORKFLOW_PROGRESS_FIELD),
    "全 node 削除後も 64 KiB を超える場合は workflow_progress を None へ縮退して上限を厳守する"
  );
}
