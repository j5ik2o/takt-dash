//! 質問の宛先（`recipient`）で、人の判断待ちと人への知らせを分ける（issue #481）。
//!
//! takt の本家取り込み（j5ik2o/takt#248）の後、質問は宛先 `recipient`（`director` か `human`）を
//! 持つ。director 宛ての質問は director が答えるもので、人用の回答 API は宛先の不一致で拒む。
//! そのため takt-dash は director 宛ての質問を人の判断待ちに出さず、知らせも起こさない。
//!
//! 宛先の無い古い応答（取り込み前の takt）と null は human とみなす。知らない値も、人が
//! 気づけない方が危ないので human とみなす（人に見せる側に倒す）。
//!
//! mock MCP の状態から Poller の1周期を回し、外から見える判断待ち（`pending_decisions`）と
//! 出来事（`recent_events` の Inquiry）だけを確かめる。宛先を状態ストアにどう持つかは決めない。
//!
//! 固定例の形は j5ik2o/takt#248（95feaa1ec）から写した。
//! - ゴールの質問：`takt_list_goal_questions` は `GoalStore.get` が `GoalQuestionSchema` で読んだ
//!   質問を返す。既定が埋まるので `recipient`・`questionType`・`kind` が必ず出る。director の作った
//!   ゴールでは `routine` が director 宛て、`permission` が human 宛て
//!   （src/__tests__/goal-question-operations.test.ts の L51-64）。
//! - director 宛ての質問を人へ上げる（`escalateGoalQuestion`）と、同じ id のまま `questionType:
//!   unsure`・ `recipient: human`
//!   になる。ゴールの宛先を変える（`setGoalQuestionRoute`）と、答えていない `routine`
//!   の質問の宛先が同じ id のまま変わる（src/infra/goals/questions.ts の L33-45）。
//! - 単独の問い合わせ：`takt_list_standalone_inquiries` は human 宛てだけを返し、`questionType` を
//!   省き、`createdAt` が無いと null を出す（src/__tests__/standalone-inquiries.test.ts の
//!   L152-169）。

mod common;

use std::{
  collections::BTreeMap,
  path::{Path, PathBuf},
  sync::Arc,
};

use common::*;
use serde_json::{json, Value};
use takt_dash_backend::{
  activity::ActivityStore,
  mcp::McpClientRegistry,
  model::{EventKind, PendingDecisionFilter},
  poller::Poller,
  store::StateStore,
};

const PROJECT: &str = "takt-dash";
const GOAL_ID: &str = "550e8400-e29b-41d4-a716-446655440000";
const DIRECTOR_QUESTION_ID: &str = "650e8400-e29b-41d4-a716-446655440001";
const HUMAN_QUESTION_ID: &str = "650e8400-e29b-41d4-a716-446655440002";
const DIRECTOR_QUESTION_BODY: &str = "A と B のどちらを使いますか";
const HUMAN_QUESTION_BODY: &str = "本番のデータベースを消してよいですか";

struct Harness {
  _directory:  tempfile::TempDir,
  config_path: PathBuf,
  state_path:  PathBuf,
  activity:    Arc<ActivityStore>,
  store:       Arc<StateStore>,
  changes:     tokio::sync::broadcast::Sender<()>,
}

fn write_json(path: &Path, value: &Value) {
  std::fs::write(path, serde_json::to_vec_pretty(value).expect("JSON にできます")).expect("ファイルを書けます");
}

impl Harness {
  fn new(state: Value) -> Self {
    let directory = tempfile::tempdir().expect("一時ディレクトリを作れます");
    let config_path = directory.path().join("taktdash.config.json");
    let state_path = directory.path().join("state.json");
    let project_dir = directory.path().join("project");
    std::fs::create_dir_all(&project_dir).expect("プロジェクトの cwd を作れます");
    write_json(&state_path, &state);
    write_json(
      &config_path,
      &json!({
        "mcpServers": { "mac-mini": { "command": "node", "args": [mock_script().display().to_string(), "--state", state_path.display().to_string()], "env": {}, "fileHost": "local" } },
        "servers": { "mac-mini": { "name": "j5ik2o-mac-mini", "kind": "Mac mini", "concurrency": 4 } },
        "projects": [ { "name": PROJECT, "server": "mac-mini", "about": "説明", "cwd": project_dir.display().to_string() } ],
        "intervalSeconds": 30,
        "thresholds": { "pendingDecisionStaleMinutes": 240, "runLogSilentMinutes": 10 },
        "sqlite": { "path": "data/taktdash.sqlite" }
      }),
    );
    let mut servers = BTreeMap::new();
    servers.insert("mac-mini".to_owned(), server_meta());
    let store = Arc::new(StateStore::new(servers, vec![project(PROJECT, &project_dir)], thresholds()));
    let activity = Arc::new(ActivityStore::open(&directory.path().join("events.sqlite")).expect("SQLite を開けます"));
    let (changes, _) = tokio::sync::broadcast::channel(16);
    Harness { _directory: directory, config_path, state_path, activity, store, changes }
  }

  fn poller(&self) -> Poller {
    Poller::new(
      self.config_path.clone(),
      self.activity.clone(),
      self.store.clone(),
      self.changes.clone(),
      McpClientRegistry::new(),
    )
  }

  fn rewrite_state(&self, state: Value) {
    write_json(&self.state_path, &state);
  }

  /// 人の判断待ちに出ている問い合わせの id。`filter` の絞り込みごとに確かめる。
  fn pending_inquiry_ids(&self, filter: PendingDecisionFilter) -> Vec<String> {
    let mut ids: Vec<String> = self
      .store
      .pending_decisions(chrono::Utc::now(), filter)
      .into_iter()
      .filter_map(|decision| decision.inquiry_id.map(|inquiry_id| inquiry_id.as_str().to_owned()))
      .collect();
    ids.sort();
    ids
  }

  /// 記録した Inquiry の出来事の本文。
  fn inquiry_event_bodies(&self) -> Vec<String> {
    self
      .activity
      .recent_events(50)
      .expect("記録した出来事を読めます")
      .into_iter()
      .filter(|event| event.kind == EventKind::Inquiry)
      .map(|event| event.body)
      .collect()
  }

  /// 判断待ちの一覧（Inquiry の絞り込み）と全体（GetOverview の判断待ち）の両方で、出ている
  /// 問い合わせの id が `expected` に一致することを確かめる。
  #[track_caller]
  fn assert_pending_inquiries(&self, expected: &[&str], message: &str) {
    let mut expected: Vec<String> = expected.iter().map(|id| (*id).to_owned()).collect();
    expected.sort();
    assert_eq!(self.pending_inquiry_ids(PendingDecisionFilter::Inquiry), expected, "判断待ちの一覧: {message}");
    assert_eq!(self.pending_inquiry_ids(PendingDecisionFilter::All), expected, "全体の判断待ち: {message}");
  }
}

fn goal() -> Value {
  json!({ "id": GOAL_ID, "status": "created", "executionStatus": "active", "objective": "director が作ったゴール", "integrationBranch": format!("takt/{GOAL_ID}") })
}

/// takt#248 の `takt_list_goal_questions` が返す1件。`GoalQuestionSchema` の既定が埋まった形。
fn new_shape_question(id: &str, body: &str, question_type: &str, recipient: &str) -> Value {
  json!({
    "recipient": recipient,
    "questionType": question_type,
    "body": body,
    "kind": "question",
    "id": id,
    "status": "pending",
    "createdAt": "2026-11-29T00:00:00.000Z"
  })
}

/// director が作ったゴールの `routine` の質問（director 宛て）。
fn director_question() -> Value {
  new_shape_question(DIRECTOR_QUESTION_ID, DIRECTOR_QUESTION_BODY, "routine", "director")
}

/// director が作ったゴールの `permission` の質問（human 宛て）。
fn human_question() -> Value {
  new_shape_question(HUMAN_QUESTION_ID, HUMAN_QUESTION_BODY, "permission", "human")
}

/// 取り込み前の takt の質問（宛先の欄が無い形）。
fn legacy_question(id: &str, body: &str) -> Value {
  json!({ "id": id, "status": "pending", "kind": "question", "body": body, "createdAt": "2026-11-29T00:00:00.000Z" })
}

fn state_with_goal_questions(questions: Vec<Value>) -> Value {
  json!({ "goals": [goal()], "goalQuestions": { GOAL_ID: questions } })
}

/// 1周期目は基準化だけで出来事を出さない。質問の無い状態で1周期を回し、2周期目に質問を出す。
async fn poller_after_baseline(harness: &Harness) -> Poller {
  let mut poller = harness.poller();
  poller.read_cycle_once().await.expect("基準化の周期を実行できます");
  assert!(harness.inquiry_event_bodies().is_empty(), "基準化の周期では出来事を出しません");
  poller
}

#[tokio::test]
async fn only_the_human_question_is_a_pending_decision_in_the_new_list_shape() {
  let harness = Harness::new(state_with_goal_questions(vec![director_question(), human_question()]));
  let mut poller = harness.poller();

  poller.read_cycle_once().await.expect("周期を実行できます");
  poller.shutdown().await;

  harness.assert_pending_inquiries(&[HUMAN_QUESTION_ID], "director 宛ての質問は人の判断待ちに出しません");
}

#[tokio::test]
async fn only_the_human_question_records_an_inquiry_event_in_the_new_list_shape() {
  let harness = Harness::new(state_with_goal_questions(vec![]));
  let mut poller = poller_after_baseline(&harness).await;

  harness.rewrite_state(state_with_goal_questions(vec![director_question(), human_question()]));
  poller.read_cycle_once().await.expect("質問の出た周期を実行できます");
  poller.shutdown().await;

  let bodies = harness.inquiry_event_bodies();
  assert_eq!(bodies.len(), 1, "人への知らせは human 宛ての質問の1件だけです: {bodies:?}");
  assert!(bodies[0].contains(HUMAN_QUESTION_BODY), "知らせは human 宛ての質問のものです: {bodies:?}");
  assert!(
    bodies.iter().all(|body| !body.contains(DIRECTOR_QUESTION_BODY)),
    "director 宛ての質問では知らせません: {bodies:?}"
  );
}

#[tokio::test]
async fn questions_without_a_recipient_or_with_null_stay_pending_decisions_and_are_notified() {
  // 取り込み前の takt の応答（欄が無い）と null は human とみなし、今までどおり人に出す。
  let missing = legacy_question(DIRECTOR_QUESTION_ID, "欄の無い質問");
  let mut null = legacy_question(HUMAN_QUESTION_ID, "null の質問");
  null["recipient"] = Value::Null;
  let harness = Harness::new(state_with_goal_questions(vec![]));
  let mut poller = poller_after_baseline(&harness).await;

  harness.rewrite_state(state_with_goal_questions(vec![missing, null]));
  poller.read_cycle_once().await.expect("質問の出た周期を実行できます");
  poller.shutdown().await;

  harness.assert_pending_inquiries(&[DIRECTOR_QUESTION_ID, HUMAN_QUESTION_ID], "宛先の無い質問は human とみなします");
  let bodies = harness.inquiry_event_bodies();
  assert_eq!(bodies.len(), 2, "宛先の無い質問は2件とも知らせます: {bodies:?}");
}

#[tokio::test]
async fn standalone_inquiry_in_the_new_list_shape_stays_a_pending_decision_and_is_notified() {
  // takt#248 の単独の問い合わせは human 宛てだけで、questionType を省き、createdAt が無いと null
  // を出す。
  let standalone = json!({
    "id": HUMAN_QUESTION_ID,
    "body": "どのゴールに入れますか",
    "recipient": "human",
    "status": "pending",
    "kind": "question",
    "createdAt": null
  });
  let harness = Harness::new(json!({ "goals": [] }));
  let mut poller = poller_after_baseline(&harness).await;

  harness.rewrite_state(json!({ "goals": [], "standaloneInquiries": [standalone] }));
  poller.read_cycle_once().await.expect("問い合わせの出た周期を実行できます");
  poller.shutdown().await;

  harness.assert_pending_inquiries(&[HUMAN_QUESTION_ID], "human 宛ての単独の問い合わせは人の判断待ちに出します");
  assert_eq!(harness.inquiry_event_bodies().len(), 1, "human 宛ての単独の問い合わせは知らせます");
}

#[tokio::test]
async fn question_with_an_unknown_recipient_is_shown_to_the_human() {
  // 知らない宛先は human とみなす。人が気づけない方が危ないので、人に見せる側に倒す。
  let unknown = new_shape_question(HUMAN_QUESTION_ID, HUMAN_QUESTION_BODY, "routine", "reviewer");
  let harness = Harness::new(state_with_goal_questions(vec![]));
  let mut poller = poller_after_baseline(&harness).await;

  harness.rewrite_state(state_with_goal_questions(vec![unknown]));
  let report = poller.read_cycle_once().await.expect("知らない宛先でも周期を実行できます");
  poller.shutdown().await;

  assert_eq!(report.projects_read, 1, "知らない宛先でも読み取りは成功です");
  harness.assert_pending_inquiries(&[HUMAN_QUESTION_ID], "知らない宛先の質問は人の判断待ちに出します");
  let bodies = harness.inquiry_event_bodies();
  assert_eq!(bodies.len(), 1, "知らない宛先の質問は知らせます: {bodies:?}");
}

#[tokio::test]
async fn director_question_stays_out_while_the_goal_question_read_fails() {
  // 質問の読み取りが道具エラーの周期は、前回の質問を引き継ぐ。引き継いだ director 宛ての質問も
  // 人の判断待ちに出さない。失敗の周期の一覧は空にして、human 宛ての質問が前回値の引き継ぎからだけ
  // 来るようにする（道具エラーが起きなければ判断待ちは空になって落ちる）。
  let harness = Harness::new(state_with_goal_questions(vec![director_question(), human_question()]));
  let mut poller = harness.poller();
  poller.read_cycle_once().await.expect("初回の周期を実行できます");

  let mut failing = state_with_goal_questions(vec![]);
  failing["isError"] = json!([format!("takt_list_goal_questions:{GOAL_ID}")]);
  harness.rewrite_state(failing);
  poller.read_cycle_once().await.expect("道具エラーでも周期は完了します");
  poller.shutdown().await;

  harness.assert_pending_inquiries(
    &[HUMAN_QUESTION_ID],
    "引き継いだ human 宛ての質問は出し、director 宛ての質問は出しません",
  );
}

#[tokio::test]
async fn director_question_escalated_to_the_human_becomes_a_pending_decision_and_is_notified_once() {
  // takt の escalateGoalQuestion は、同じ id のまま questionType を unsure、recipient を human
  // に変える。 director 宛てのときは知らせず、人へ上がった時点で一度だけ知らせる。
  let harness = Harness::new(state_with_goal_questions(vec![]));
  let mut poller = poller_after_baseline(&harness).await;

  harness.rewrite_state(state_with_goal_questions(vec![director_question()]));
  poller.read_cycle_once().await.expect("director 宛ての質問の出た周期を実行できます");
  harness.assert_pending_inquiries(&[], "director 宛てのうちは人の判断待ちに出しません");
  assert!(harness.inquiry_event_bodies().is_empty(), "director 宛てのうちは知らせません");

  let escalated = new_shape_question(DIRECTOR_QUESTION_ID, DIRECTOR_QUESTION_BODY, "unsure", "human");
  harness.rewrite_state(state_with_goal_questions(vec![escalated]));
  poller.read_cycle_once().await.expect("人へ上がった周期を実行できます");
  poller.shutdown().await;

  harness.assert_pending_inquiries(&[DIRECTOR_QUESTION_ID], "人へ上がった質問は人の判断待ちに出します");
  let bodies = harness.inquiry_event_bodies();
  assert_eq!(bodies.len(), 1, "人へ上がった時点で一度だけ知らせます: {bodies:?}");
  assert!(bodies[0].contains(DIRECTOR_QUESTION_BODY), "知らせは人へ上がった質問のものです: {bodies:?}");
}

#[tokio::test]
async fn human_question_rerouted_to_the_director_leaves_the_pending_decisions() {
  // takt の setGoalQuestionRoute は、答えていない routine の質問の宛先を同じ id のまま変える。
  // director 宛てに変わった質問は、人の判断待ちから外す。
  let routine_for_human = new_shape_question(DIRECTOR_QUESTION_ID, DIRECTOR_QUESTION_BODY, "routine", "human");
  let harness = Harness::new(state_with_goal_questions(vec![routine_for_human]));
  let mut poller = harness.poller();
  poller.read_cycle_once().await.expect("初回の周期を実行できます");
  harness.assert_pending_inquiries(&[DIRECTOR_QUESTION_ID], "human 宛てのうちは人の判断待ちに出します");

  harness.rewrite_state(state_with_goal_questions(vec![director_question()]));
  poller.read_cycle_once().await.expect("宛先の変わった周期を実行できます");
  poller.shutdown().await;

  harness.assert_pending_inquiries(&[], "director 宛てに変わった質問は人の判断待ちから外します");
}
