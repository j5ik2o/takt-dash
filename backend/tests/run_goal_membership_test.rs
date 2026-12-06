//! 同じ保存状態を GetOverview と GetRunDetail から読み、run のゴール所属を照合する。

mod common;
mod grpc_harness;

use std::path::Path;

use common::{project, run, server_meta, task, time};
use grpc_harness::{client, start_server, GrpcHarness};
use serde_json::json;
use takt_dash_backend::{
  domain::{GoalId, RunSlug},
  model::{ProjectSnapshot, TaskEntry, TaskStatus},
  takt_dash::v1::{GetOverviewRequest, GetRunDetailRequest},
};

const SLUG: &str = "sample-run";

fn saved_task(name: &str, owner: Option<&str>, direct: Option<&str>, source: Option<&str>) -> TaskEntry {
  TaskEntry {
    goal_id: owner.map(|id| GoalId::try_from(id).expect("有効なゴールID")),
    run_slug: direct.map(|slug| RunSlug::try_from(slug).expect("有効なrunSlug")),
    source_run_slug: source.map(str::to_owned),
    ..task(name, TaskStatus::Running)
  }
}

#[tokio::test]
async fn overview_and_detail_resolve_goal_from_the_same_saved_tasks() {
  let remote = json!({"runs":{ "sample-run":{"runSlug":SLUG,"status":"running","stepLogs":[]} }});
  let harness = GrpcHarness::builder()
    .single_project(project("alpha", Path::new("/alpha")), server_meta(), remote)
    .without_file_host()
    .http_read()
    .build();
  let server = start_server(&harness).await;
  let mut client = client(server.address).await;
  let at = time("2026-11-13T09:06:00Z");
  let a = saved_task("task-a", Some("a"), Some(SLUG), None);
  let b = saved_task("task-b", Some("b"), Some(SLUG), None);
  let missing = saved_task("unassigned", None, Some(SLUG), None);
  let source = saved_task("resumed", Some("source"), Some("next-run"), Some(SLUG));
  let other_source = saved_task("another-resume", Some("other"), None, Some(SLUG));
  for (label, recorded, tasks, expected) in [
    ("所属なし", None, vec![], ""),
    ("別のrun", None, vec![saved_task("other-run", Some("a"), Some("another-run"), None)], ""),
    ("直接記録", Some("recorded"), vec![a.clone()], "recorded"),
    ("対応するタスク", None, vec![a.clone()], "a"),
    ("同じ所属が複数", None, vec![a.clone(), a.clone()], "a"),
    ("競合", None, vec![a.clone(), b.clone()], ""),
    ("順序反転", None, vec![b.clone(), a.clone()], ""),
    ("既知と不明", None, vec![a.clone(), missing.clone()], ""),
    ("不明と既知", None, vec![missing.clone(), a.clone()], ""),
    ("直接所属が不明", None, vec![missing, source.clone()], ""),
    ("再開元", None, vec![source.clone()], "source"),
    ("直接一致を優先", None, vec![source.clone(), a.clone()], "a"),
    ("直接一致が競合", None, vec![source.clone(), a.clone(), b], ""),
    ("再開元が競合", None, vec![source.clone(), other_source.clone()], ""),
    ("再開元の順序反転", None, vec![other_source, source], ""),
  ] {
    let mut active = run(SLUG, "running-task", at);
    active.goal_id = recorded.map(|id| GoalId::try_from(id).expect("有効なゴールID"));
    harness.store.record_success(
      "alpha",
      ProjectSnapshot { runs: vec![active], tasks, ..ProjectSnapshot::empty() },
      at,
    );
    let overview = client.get_overview(GetOverviewRequest {}).await.expect("概要を取得できる").into_inner();
    let detail = client
      .get_run_detail(GetRunDetailRequest { run_slug: SLUG.to_owned() })
      .await
      .expect("詳細を取得できる")
      .into_inner();
    assert_eq!(overview.runs.len(), 1, "{label}");
    assert_eq!(overview.runs[0].goal_id, expected, "一覧: {label}");
    assert_eq!(detail.goal_id, expected, "詳細: {label}");
    assert_eq!((&overview.runs[0].server_id, &overview.runs[0].project), (&detail.server_id, &detail.project));
  }
  drop(client);
  server.stop().await;
}

#[tokio::test]
async fn overview_keeps_same_slug_in_different_projects_and_servers_separate() {
  let mut beta = project("beta", Path::new("/beta"));
  beta.server = "secondary".to_owned();
  beta.write_server = beta.server.clone();
  let harness = GrpcHarness::builder().project(project("alpha", Path::new("/alpha"))).project(beta).build();
  let at = time("2026-11-13T09:06:00Z");
  for (name, tasks) in [("alpha", vec![]), ("beta", vec![saved_task("other", Some("b"), Some(SLUG), None)])] {
    harness.store.record_success(
      name,
      ProjectSnapshot { runs: vec![run(SLUG, "running-task", at)], tasks, ..ProjectSnapshot::empty() },
      at,
    );
  }
  let server = start_server(&harness).await;
  let mut client = client(server.address).await;
  let overview = client.get_overview(GetOverviewRequest {}).await.expect("概要を取得できる").into_inner();
  let mut owners: Vec<_> =
    overview.runs.iter().map(|r| (r.server_id.as_str(), r.project.as_str(), r.goal_id.as_str())).collect();
  owners.sort_unstable();
  assert_eq!(owners, [("mac-mini", "alpha", ""), ("secondary", "beta", "b")]);
  drop(client);
  server.stop().await;
}
