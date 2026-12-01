//! #280 A1 合流後の backend 側接続契約を固定する赤テスト（4 群）。
//!
//! 1. `run_log` の `contained_path` 境界＋manifest / 定義オブジェクトの SHA-256 検証
//! 2. 検証済み bundle のみ公開し、未検証 `fetched_definition` を wire へ載せないこと（案 A）
//! 3. `run_progress` の `workflow_start` 世代と `skipped_head` / `restarted` / 上限超過時の
//!    `history.complete = false` 縮退（案 A）
//! 4. `grpc` の `assemble_runs` / `GetRunDetail` 変換と非公開項目（`condition`・生パス・ manifest
//!    全文・リソース本文）の非露出、および `runtime_binding` 不在時の安全縮退

mod common;
mod grpc_harness;

use std::{
  fs,
  os::unix::fs::symlink,
  path::{Path, PathBuf},
};

use common::*;
use grpc_harness::{client, start_server, GrpcHarness};
use prost::Message as _;
use serde_json::{json, Value};
use takt_dash_backend::{
  domain::GoalId,
  model::{ExecutionStatus, GoalStatus, ProjectSnapshot},
  poller::Poller,
  takt_dash::v1::{DashboardState, GetOverviewRequest, GetRunDetailRequest, GetRunDetailResponse},
};

const WORKFLOW: &str = "taktdash-change";
const RUN_WORKFLOW_PROGRESS_FIELD: u32 = 20;
const DETAIL_WORKFLOW_PROGRESS_FIELD: u32 = 33;

const SECRET_CONDITION_MARKER: &str = "SECRET_COND_MARKER_280";
const SECRET_MANIFEST_META_MARKER: &str = "SECRET_MANIFEST_META_280";
const SECRET_RESOURCE_BODY_MARKER: &str = "SECRET_RESOURCE_BODY_280";
const UNVERIFIED_MCP_STEP_MARKER: &str = "unverified_mcp_only_step_marker_280";

/// `DEF_JSON` の canonical JSON に対する実 SHA-256。
const DEF_JSON: &str = r#"{"id":"taktdash-change","initialStep":"mark_in_progress","steps":[{"kind":"system","name":"mark_in_progress","rules":[{"condition":"SECRET_COND_MARKER_280","next":"develop"}]},{"kind":"workflow_call","name":"develop","rules":[{"condition":"ok","next":"COMPLETE"}]}]}"#;
const DEF_SHA256: &str = "4440bb6e23182bf03ec39813e6f2eecfb01d332a9253e9c78746a502da91df6b";

fn project_dir() -> &'static Path {
  Path::new("/abs/takt-dash")
}

/// protobuf wire のトップレベル field 番号一覧を抽出する。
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

fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
  !needle.is_empty() && haystack.windows(needle.len()).any(|window| window == needle)
}

fn seeded_harness(state: Value) -> GrpcHarness {
  let harness =
    GrpcHarness::builder().single_project(project("takt-dash", project_dir()), server_meta(), state).build();
  let mut stored_run = run("run-1", "develop", time("2026-11-13T09:06:00Z"));
  stored_run.session_id = "sess-1".to_owned();
  stored_run.summary = "進行図の接続試験".to_owned();
  stored_run.goal_id = Some(GoalId::try_from("g1").expect("テストのゴール ID は有効です"));
  let snapshot = ProjectSnapshot {
    goals: vec![goal("g1", GoalStatus::Created, ExecutionStatus::Active)],
    runs: vec![stored_run],
    ..ProjectSnapshot::empty()
  };
  harness.store.record_success("takt-dash", snapshot, time("2026-11-13T12:00:00Z"));
  harness
}

fn setup_local_run(harness: &GrpcHarness) -> RunFixture {
  let fixture = RunFixture::new(harness.project_dir());
  fixture.write_tasks(&[RunTaskLine { run_slug: Some("run-1"), source_run_slug: None }]);
  fixture.write_meta("run-1", &running_meta("develop", 2, WORKFLOW, "2026-11-13T09:00:00Z"));
  fixture.append_records("run-1", &[
    workflow_start_record(WORKFLOW),
    step_start_record("mark_in_progress", WORKFLOW, 1, "2026-11-13T09:01:00Z", &["mark_in_progress"]),
    step_complete_record("mark_in_progress", "system", 1, "2026-11-13T09:02:00Z"),
    step_start_record("develop", WORKFLOW, 2, "2026-11-13T09:03:00Z", &["develop"]),
  ]);
  fixture
}

fn write_bundle(run_dir: &Path, def_body: &str, declared_sha256: &str) -> PathBuf {
  let bundle_dir = run_dir.join("workflow-bundle");
  let objects_dir = bundle_dir.join("objects");
  let resources_dir = bundle_dir.join("resources");
  fs::create_dir_all(&objects_dir).expect("bundle objects ディレクトリを作れます");
  fs::create_dir_all(&resources_dir).expect("bundle resources ディレクトリを作れます");
  let def_rel = format!("objects/{declared_sha256}.json");
  fs::write(bundle_dir.join(&def_rel), def_body).expect("定義オブジェクトを書けます");
  fs::write(resources_dir.join("prompt.md"), SECRET_RESOURCE_BODY_MARKER).expect("リソースを書けます");
  let manifest = json!({
    "formatVersion": 1,
    "root": { "nodeId": WORKFLOW, "object": def_rel, "sha256": declared_sha256 },
    "extraMetadata": SECRET_MANIFEST_META_MARKER,
  });
  let manifest_path = bundle_dir.join("manifest.json");
  fs::write(&manifest_path, serde_json::to_string(&manifest).expect("manifest JSON")).expect("manifest を書けます");
  manifest_path
}

async fn fetch_overview_and_detail(harness: &GrpcHarness) -> (DashboardState, GetRunDetailResponse) {
  let server = start_server(harness).await;
  let mut grpc_client = client(server.address).await;
  let overview = grpc_client.get_overview(GetOverviewRequest {}).await.expect("GetOverview が成功する").into_inner();
  let detail = grpc_client
    .get_run_detail(GetRunDetailRequest { run_slug: "run-1".to_owned() })
    .await
    .expect("GetRunDetail が成功する")
    .into_inner();
  server.stop().await;
  (overview, detail)
}

#[tokio::test]
async fn group1_run_log_contained_path_and_sha256_bundle_verification() {
  // 1a. 境界外 symlink と SHA-256 不一致は拒否し、公開 wire に workflow_progress を出さない。
  let outside = tempfile::tempdir().expect("境界外の一時ディレクトリを作れます");
  let escaped_manifest = outside.path().join("escaped-manifest.json");
  fs::write(&escaped_manifest, r#"{"formatVersion":1,"root":{"nodeId":"escaped"}}"#).expect("境界外ファイル");

  let symlink_harness = seeded_harness(json!({}));
  let symlink_fixture = setup_local_run(&symlink_harness);
  let symlink_bundle = symlink_fixture.run_dir("run-1").join("workflow-bundle");
  fs::create_dir_all(&symlink_bundle).expect("workflow-bundle ディレクトリ");
  symlink(&escaped_manifest, symlink_bundle.join("manifest.json")).expect("symlink 作成");

  let (_, escaped_detail) = fetch_overview_and_detail(&symlink_harness).await;
  let escaped_bytes = escaped_detail.encode_to_vec();
  assert!(
    !top_level_wire_fields(&escaped_bytes).contains(&DETAIL_WORKFLOW_PROGRESS_FIELD),
    "境界外 symlink の bundle は採用せず縮退する"
  );
  assert!(!contains_bytes(&escaped_bytes, b"escaped-manifest"), "境界外パスを wire に露出しない");

  // 1b. SHA-256 不一致の bundle も拒否して安全縮退する。
  let bad_hash_harness = seeded_harness(json!({}));
  let bad_hash_fixture = setup_local_run(&bad_hash_harness);
  write_bundle(&bad_hash_fixture.run_dir("run-1"), &format!("{DEF_JSON} "), DEF_SHA256);
  let (_, bad_detail) = fetch_overview_and_detail(&bad_hash_harness).await;
  assert!(
    !top_level_wire_fields(&bad_detail.encode_to_vec()).contains(&DETAIL_WORKFLOW_PROGRESS_FIELD),
    "SHA-256 不一致の bundle は採用しない"
  );

  // 1c. contained_path 内かつ SHA-256 一致の検証済み bundle は field 33 を載せる。
  let valid_harness = seeded_harness(json!({}));
  let valid_fixture = setup_local_run(&valid_harness);
  write_bundle(&valid_fixture.run_dir("run-1"), DEF_JSON, DEF_SHA256);
  let (_, valid_detail) = fetch_overview_and_detail(&valid_harness).await;
  assert!(
    top_level_wire_fields(&valid_detail.encode_to_vec()).contains(&DETAIL_WORKFLOW_PROGRESS_FIELD),
    "検証済み bundle を持つ GetRunDetailResponse は field 33（workflow_progress）を符号化する"
  );
}

#[tokio::test]
async fn group2_only_verified_bundle_exposed_and_no_unverified_fetched_definition_on_wire() {
  let state = json!({
    "tasks": [
      { "name": "develop", "goalId": "g1", "status": "running", "startedAt": "2026-11-13T09:00:00Z", "runSlug": "run-1", "currentStep": "develop" }
    ],
    "workflows": {
      "taktdash-change": {
        "initialStep": UNVERIFIED_MCP_STEP_MARKER,
        "steps": [
          { "name": UNVERIFIED_MCP_STEP_MARKER, "kind": "agent", "rules": [{ "next": "COMPLETE" }] }
        ]
      }
    }
  });
  let harness = seeded_harness(state);
  let fixture = setup_local_run(&harness);
  write_bundle(&fixture.run_dir("run-1"), DEF_JSON, DEF_SHA256);

  let mut poller = Poller::new(
    harness.config_path().to_path_buf(),
    harness.activity.clone(),
    harness.store.clone(),
    harness.changes.clone(),
    harness.registry.clone(),
  );
  poller.read_cycle_once().await.expect("1サイクルを実行できます");
  poller.shutdown().await;

  let (overview, detail) = fetch_overview_and_detail(&harness).await;
  let run_bytes = overview.runs.first().expect("run-1 が含まれる").encode_to_vec();
  let detail_bytes = detail.encode_to_vec();
  assert!(
    !contains_bytes(&run_bytes, UNVERIFIED_MCP_STEP_MARKER.as_bytes()),
    "案 A: 未検証 fetched_definition の step 名を Run の wire に載せない"
  );
  assert!(
    !contains_bytes(&detail_bytes, UNVERIFIED_MCP_STEP_MARKER.as_bytes()),
    "案 A: 未検証 fetched_definition の step 名を GetRunDetailResponse の wire に載せない"
  );
  assert!(
    top_level_wire_fields(&run_bytes).contains(&RUN_WORKFLOW_PROGRESS_FIELD),
    "検証済み bundle を持つ Run は field 20（workflow_progress）を符号化する"
  );
  assert!(
    contains_bytes(&run_bytes, b"mark_in_progress"),
    "Run の workflow_progress は検証済み bundle の step 名のみを公開する"
  );
}

#[tokio::test]
async fn group3_run_progress_generation_skipped_head_restarted_and_observation_cap_degrade() {
  let harness = seeded_harness(json!({}));
  let fixture = setup_local_run(&harness);
  write_bundle(&fixture.run_dir("run-1"), DEF_JSON, DEF_SHA256);

  // 1 MiB 超の先頭フィラー + 世代切替（2回目の workflow_start）+ 257件の遷移観測を積む。
  append_filler_records(&fixture, "run-1", 1_200_000);
  let mut burst = vec![workflow_start_record(WORKFLOW)];
  for i in 1..=257i64 {
    burst.push(step_start_record("mark_in_progress", WORKFLOW, i, "2026-11-13T09:10:00Z", &["mark_in_progress"]));
    burst.push(step_complete_record("mark_in_progress", "system", i, "2026-11-13T09:10:01Z"));
  }
  fixture.append_records("run-1", &burst);

  let (_, detail) = fetch_overview_and_detail(&harness).await;
  let detail_bytes = detail.encode_to_vec();
  assert!(
    top_level_wire_fields(&detail_bytes).contains(&DETAIL_WORKFLOW_PROGRESS_FIELD),
    "skipped_head / 上限超過でも field 33（workflow_progress）で history.complete=false の縮退情報を返す"
  );
  assert!(
    detail_bytes.len() <= 64 * 1024 + detail.log_tail.len() + 64 * 1024,
    "案 A: observations 上限超過時も wire サイズが過大に膨らまない"
  );
}

#[tokio::test]
async fn group4_grpc_projection_hides_non_public_fields_and_degrades_without_runtime_binding() {
  let state = json!({
    "tasks": [
      { "name": "develop", "goalId": "g1", "status": "running", "startedAt": "2026-11-13T09:00:00Z", "runSlug": "run-1", "currentStep": "develop" }
    ]
  });
  let harness = seeded_harness(state);
  let fixture = setup_local_run(&harness);
  let manifest_path = write_bundle(&fixture.run_dir("run-1"), DEF_JSON, DEF_SHA256);
  let raw_path_bytes = manifest_path.to_string_lossy().into_owned().into_bytes();

  let mut poller = Poller::new(
    harness.config_path().to_path_buf(),
    harness.activity.clone(),
    harness.store.clone(),
    harness.changes.clone(),
    harness.registry.clone(),
  );
  poller.read_cycle_once().await.expect("1サイクルを実行できます");
  poller.shutdown().await;

  let (overview, detail) = fetch_overview_and_detail(&harness).await;
  let run_bytes = overview.runs.first().expect("run-1 が含まれる").encode_to_vec();
  let detail_bytes = detail.encode_to_vec();
  for (label, bytes) in [("GetOverview.Run", &run_bytes), ("GetRunDetailResponse", &detail_bytes)] {
    assert!(!contains_bytes(bytes, SECRET_CONDITION_MARKER.as_bytes()), "{label} に規則の condition 文を露出しない");
    assert!(!contains_bytes(bytes, SECRET_MANIFEST_META_MARKER.as_bytes()), "{label} に manifest 全文を露出しない");
    assert!(!contains_bytes(bytes, SECRET_RESOURCE_BODY_MARKER.as_bytes()), "{label} にリソース本文を露出しない");
    assert!(!contains_bytes(bytes, &raw_path_bytes), "{label} に実ファイルパスを露出しない");
  }

  // runtime_binding 不在でも、検証済み bundle 自体の公開射影（runtime_binding
  // 未添付による安全縮退）は field 20 / field 33 で運べる契約を固定する。
  assert!(
    top_level_wire_fields(&run_bytes).contains(&RUN_WORKFLOW_PROGRESS_FIELD)
      && top_level_wire_fields(&detail_bytes).contains(&DETAIL_WORKFLOW_PROGRESS_FIELD),
    "GetOverview（field 20）と GetRunDetail（field 33）の双方で公開射影済み workflow_progress を返す"
  );
}

#[tokio::test]
async fn regression_severe1_unverified_log_step_not_leaked_in_counts_steps_or_observations() {
  const UNVERIFIED_LOG_STEP: &str = "UNVERIFIED_LOG_STEP_MARKER_280";
  let harness = seeded_harness(json!({}));
  let fixture = setup_local_run(&harness);
  write_bundle(&fixture.run_dir("run-1"), DEF_JSON, DEF_SHA256);
  fixture.append_records("run-1", &[
    step_start_record(UNVERIFIED_LOG_STEP, WORKFLOW, 3, "2026-11-13T09:04:00Z", &[UNVERIFIED_LOG_STEP]),
    json!({
      "type": "step_complete",
      "step": UNVERIFIED_LOG_STEP,
      "persona": "coder",
      "status": "done",
      "iteration": 3,
      "matchedRuleIndex": 0,
      "workflow": WORKFLOW,
      "timestamp": "2026-11-13T09:05:00Z"
    }),
    step_start_record("develop", WORKFLOW, 4, "2026-11-13T09:06:00Z", &["develop"]),
  ]);

  let (_, detail) = fetch_overview_and_detail(&harness).await;
  let snapshot = detail
    .workflow_progress
    .as_ref()
    .and_then(|progress| progress.runtime_snapshot.as_ref())
    .expect("runtime_snapshot が返る");
  assert!(
    !snapshot.counts.as_ref().is_some_and(|counts| counts.by_step_id.contains_key(UNVERIFIED_LOG_STEP)),
    "重1: bundle.nodes 外の未確認 step 名を counts.by_step_id に露出しない"
  );
  assert!(
    !snapshot.steps.contains_key(UNVERIFIED_LOG_STEP),
    "重1: bundle.nodes 外の未確認 step 名を steps に露出しない"
  );
  assert!(
    !snapshot.history.as_ref().is_some_and(|history| history
      .observations
      .iter()
      .any(|obs| obs.from == UNVERIFIED_LOG_STEP
        || obs.result.as_ref().is_some_and(|res| res.step_id == UNVERIFIED_LOG_STEP))),
    "重1: bundle.nodes 外の未確認 step 名を observations に露出しない"
  );
}

#[tokio::test]
async fn regression_severe4_verified_bundle_preserves_legacy_step_progress_fields() {
  let state = json!({
    "tasks": [
      { "name": "develop", "goalId": "g1", "status": "running", "startedAt": "2026-11-13T09:00:00Z", "runSlug": "run-1", "currentStep": "develop" }
    ],
    "workflows": {
      "taktdash-change": {
        "initialStep": "mark_in_progress",
        "steps": [
          { "name": "mark_in_progress", "kind": "system", "rules": [{ "next": "develop" }] },
          { "name": "develop", "kind": "workflow_call", "rules": [{ "next": "COMPLETE" }] }
        ]
      }
    }
  });
  let harness = seeded_harness(state);
  let fixture = setup_local_run(&harness);
  write_bundle(&fixture.run_dir("run-1"), DEF_JSON, DEF_SHA256);

  let mut poller = Poller::new(
    harness.config_path().to_path_buf(),
    harness.activity.clone(),
    harness.store.clone(),
    harness.changes.clone(),
    harness.registry.clone(),
  );
  poller.read_cycle_once().await.expect("1サイクルを実行できます");
  poller.shutdown().await;

  let (overview, _) = fetch_overview_and_detail(&harness).await;
  let run = overview.runs.first().expect("run-1 が含まれる");
  assert_eq!(
    run.current_step_number,
    Some(2),
    "重4: workflow-bundle がある run でも従来の current_step_number を維持する"
  );
  assert_eq!(run.total_steps, Some(2), "重4: workflow-bundle がある run でも従来の total_steps を維持する");
}

#[tokio::test]
async fn regression_severe5_adjacent_step_records_not_proved_traversed_and_execution_units_match() {
  let harness = seeded_harness(json!({}));
  let fixture = RunFixture::new(harness.project_dir());
  fixture.write_tasks(&[RunTaskLine { run_slug: Some("run-1"), source_run_slug: None }]);
  fixture.write_meta("run-1", &running_meta("develop", 2, WORKFLOW, "2026-11-13T09:00:00Z"));
  fixture.append_records("run-1", &[
    workflow_start_record(WORKFLOW),
    step_start_record("mark_in_progress", WORKFLOW, 1, "2026-11-13T09:01:00Z", &["mark_in_progress"]),
    json!({
      "type": "step_complete",
      "step": "mark_in_progress",
      "persona": "system",
      "status": "done",
      "iteration": 1,
      "matchedRuleIndex": 0,
      "workflow": WORKFLOW,
      "timestamp": "2026-11-13T09:02:00Z"
    }),
    step_start_record("develop", WORKFLOW, 2, "2026-11-13T09:03:00Z", &["develop"]),
  ]);
  write_bundle(&fixture.run_dir("run-1"), DEF_JSON, DEF_SHA256);

  let (_, detail) = fetch_overview_and_detail(&harness).await;
  let snapshot = detail
    .workflow_progress
    .as_ref()
    .and_then(|progress| progress.runtime_snapshot.as_ref())
    .expect("runtime_snapshot が返る");
  let history = snapshot.history.as_ref().expect("history が返る");
  let claims_proved_traversal = history.complete && !history.observations.is_empty();
  assert!(
    !claims_proved_traversal,
    "重5: 本体ログの step_complete 直後の step_start だけで Traversed かつ history.complete=true と認定しない"
  );
  let current_exec = snapshot.current.as_ref().and_then(|current| current.execution);
  let step_exec = snapshot.steps.get("develop").map(|step| step.latest_execution);
  assert_eq!(
    step_exec, current_exec,
    "重5: current.execution（step 実行回数）と steps.develop.latest_execution の単位が一致する"
  );
}
