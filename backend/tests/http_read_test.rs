//! 常駐 takt-mcp HTTP サーバーへ backend
//! の読み取り経路を向ける契約と、書き込み用ハンドルの再試行の契約を検証する。
//!
//! mock HTTP MCP サーバー（`mock_mcp_http_server.mjs`）は実機 dist の HTTP transport と同じく、
//! `Authorization` の完全一致・`127.0.0.1` の待ち受け・`Mcp-Session-Id` の採番と再利用・
//! 未知セッションの 404 を再現する。ここでは HTTP 読み取りハンドル単体の往復・認証・
//! セッションの再利用と復旧・失敗の分類を観測する。

mod common;

use common::*;
use serde_json::json;
use takt_dash_backend::{
  mcp::{HttpReadHandle, HttpSession, ToolError, TransportError},
  model::TaskStatus,
};

fn write_state(directory: &std::path::Path, state: serde_json::Value) -> std::path::PathBuf {
  let path = directory.join("state.json");
  std::fs::write(&path, state.to_string()).expect("状態ファイルを書けます");
  path
}

/// snapshot の読み取りに渡す run ログの取っ手。テストのプロジェクトの cwd は空のため、
/// ローカルな run ログの補完は何も見つけません。
fn run_logs(cwd: &std::path::Path) -> takt_dash_backend::run_progress::RunLogHandle {
  let project = takt_dash_backend::domain::ProjectName::try_from("http-test").expect("プロジェクト名を作れます");
  let mut handles = takt_dash_backend::run_progress::RunLogHandles::default();
  handles.handle_for(&project, cwd)
}

fn project_dir(directory: &std::path::Path) -> std::path::PathBuf {
  let path = directory.join("project");
  std::fs::create_dir_all(&path).expect("プロジェクトの cwd を作れます");
  std::fs::canonicalize(&path).expect("プロジェクトの cwd の実パスを解決できます")
}

#[tokio::test]
async fn http_handle_reads_tools_over_the_resident_server() {
  // 常駐サーバーへ tools/call を送り、応答の本文を道具の結果として読める。
  // ゴール登録案の本文は一覧に無いため、常駐接続のまま一覧の conversationId で読み直す。
  let directory = tempfile::tempdir().expect("一時ディレクトリを作れます");
  let state = write_state(
    directory.path(),
    json!({
      "goals": [ { "id": "g1", "status": "created", "executionStatus": "active", "objective": "ゴール g1", "integrationBranch": "takt/g1" } ],
      "tasks": [ { "name": "implement", "status": "running", "runSlug": "r1", "startedAt": "2026-11-13T09:00:00Z" } ],
      "runs": { "r1": { "runSlug": "r1", "status": "running", "startedAt": "2026-11-13T09:00:00Z" } },
      "proposals": [
        {
          "revision": 3,
          "repositoryDirectory": "/abs/takt-dash",
          "summary": { "objective": "常駐接続でも登録案の本文を読む" }
        }
      ]
    }),
  );
  let server = HttpMockServer::start(&state, None);
  let cwd = project_dir(directory.path());
  let mut handle = HttpReadHandle::new(server.connection(), std::time::Duration::from_secs(10));

  let snapshot = handle.read_snapshot(&cwd, None, &run_logs(&cwd)).await.expect("読み取れます");

  assert_eq!(snapshot.goals.len(), 1, "HTTP 経由でゴールを読めます");
  assert_eq!(snapshot.tasks.first().expect("タスクがあります").status, TaskStatus::Running);
  let proposal = snapshot.proposals.first().expect("HTTP 経由で登録案を読めます");
  assert_eq!(proposal.revision.get(), 3, "一覧の revision をそのまま保ちます");
  assert!(
    proposal.summary.contains("常駐接続でも登録案の本文を読む"),
    "一覧の conversationId で読んだ本文がスナップショットに入ります: {}",
    proposal.summary
  );
  let calls = server.recorded_calls();
  assert!(
    calls.iter().any(|call| call["name"] == "takt_list_goals"),
    "HTTP サーバーへ takt_list_goals を送ります: {calls:?}"
  );
  let body_call = calls
    .iter()
    .find(|call| call["name"] == "takt_get_goal_registration_proposal")
    .expect("本文の取得も常駐接続で行います");
  assert_eq!(
    body_call["arguments"]["conversationId"],
    json!(proposal.conversation_id.as_str()),
    "一覧が返した持ち主の会話で本文を読みます: {body_call:?}"
  );
  assert_eq!(handle.session_count(), 1, "1 つのハンドルはサーバー上に 1 セッションだけ作ります");
}

#[tokio::test]
async fn http_handle_sends_the_authorization_header_from_the_connection() {
  // 接続設定の Authorization を全要求に付ける。mock は不一致を 403 で返すため、
  // 別トークンで設定したハンドルは読み取りに失敗する。
  let directory = tempfile::tempdir().expect("一時ディレクトリを作れます");
  let state = write_state(directory.path(), json!({ "goals": [] }));
  let server = HttpMockServer::start(&state, None);
  let cwd = project_dir(directory.path());

  let mut wrong = HttpReadHandle::new(http_connection(server.url(), "wrong-token"), std::time::Duration::from_secs(10));
  let error = wrong.read_snapshot(&cwd, None, &run_logs(&cwd)).await.expect_err("トークン不一致は読み取り失敗です");
  assert!(matches!(error, ToolError::Transport(_)), "認証失敗は輸送エラーの分類で表面化します: {error}");

  let mut correct =
    HttpReadHandle::new(http_connection(server.url(), server.token()), std::time::Duration::from_secs(10));
  correct.read_snapshot(&cwd, None, &run_logs(&cwd)).await.expect("正しいトークンでは読み取れます");
}

#[tokio::test]
async fn http_handle_reuses_one_session_across_calls() {
  // 同じハンドルが読み取りを繰り返しても initialize は 1 回だけで、同じセッションを再利用する。
  let directory = tempfile::tempdir().expect("一時ディレクトリを作れます");
  let state = write_state(directory.path(), json!({ "goals": [] }));
  let server = HttpMockServer::start(&state, None);
  let cwd = project_dir(directory.path());
  let mut handle = HttpReadHandle::new(server.connection(), std::time::Duration::from_secs(10));

  handle.read_snapshot(&cwd, None, &run_logs(&cwd)).await.expect("1 回目を読み取れます");
  handle.read_snapshot(&cwd, None, &run_logs(&cwd)).await.expect("2 回目を読み取れます");

  let events = server.session_events();
  assert_eq!(
    events.iter().filter(|event| event.starts_with("new ")).count(),
    1,
    "セッション採番は 1 回だけです: {events:?}"
  );
  assert_eq!(handle.session_count(), 1, "ハンドルはセッションを 1 つだけ保持します");
}

#[tokio::test]
async fn unknown_session_is_recovered_by_creating_a_new_session() {
  // サーバー再起動などでセッションが消えると未知の ID は 404 になる。未知セッションだけは
  // セッションを作り直して 1 回だけ再試行し、次の読み取りでは成功する。
  let directory = tempfile::tempdir().expect("一時ディレクトリを作れます");
  let state = write_state(directory.path(), json!({ "goals": [] }));
  let cwd = project_dir(directory.path());
  let healthy = HttpMockServer::start(&state, None);
  let mut handle = HttpReadHandle::new(healthy.connection(), std::time::Duration::from_secs(10));

  // 1 回目はセッションを作り、以降は同じセッションを再利用する。
  handle.read_snapshot(&cwd, None, &run_logs(&cwd)).await.expect("初回の読み取りは成功します");
  assert_eq!(handle.session_count(), 1, "初回に 1 セッションだけ作ります");

  // サーバーを再起動してセッションを失わせる。同じ接続先・同じハンドルのまま次の読み取りを行う。
  // 旧プロセスを止めてポートを空けてから、同じポートで新しいプロセスを立ち上げる。
  let port = healthy.port();
  drop(healthy);
  let restarted = HttpMockServer::start_on_port(&state, None, port);
  handle
    .read_snapshot(&cwd, None, &run_logs(&cwd))
    .await
    .expect("セッション消失後の読み取りは新セッションで回復します");
  assert_eq!(handle.session_count(), 1, "再試行後もハンドルが保持するセッションは 1 つだけです");
  let events = restarted.session_events();
  assert!(
    events.iter().filter(|event| event.starts_with("new ")).count() >= 1,
    "再起動後のサーバーは新しいセッションを採番します: {events:?}"
  );
}

#[tokio::test]
async fn a_server_that_keeps_returning_404_fails_instead_of_looping() {
  // 404 を返し続けるサーバーでは、再試行を無限に繰り返さず読み取り失敗として表面化する。
  let directory = tempfile::tempdir().expect("一時ディレクトリを作れます");
  let state = write_state(directory.path(), json!({ "goals": [] }));
  let server = HttpMockServer::start(&state, Some("drop-session"));
  let cwd = project_dir(directory.path());
  let mut handle = HttpReadHandle::new(server.connection(), std::time::Duration::from_secs(2));

  let error =
    handle.read_snapshot(&cwd, None, &run_logs(&cwd)).await.expect_err("404 が続くサーバーは読み取り失敗です");
  assert!(matches!(error, ToolError::Transport(_)), "セッション消失の失敗は輸送エラーです: {error}");
}

#[tokio::test]
async fn session_loss_on_tools_call_retries_once_then_surfaces_failure() {
  // initialize は成功するが tools/call の時点でセッションが消えているサーバーでは、
  // セッションを作り直して 1 回だけ再試行し、それでも 404 なら失敗として表面化する。
  // initialize の回数と tools/call の回数を数え、再試行が 1 回で止まることを確認する。
  let directory = tempfile::tempdir().expect("一時ディレクトリを作れます");
  let state = write_state(directory.path(), json!({ "goals": [] }));
  let server = HttpMockServer::start(&state, Some("drop-session-on-call"));
  let cwd = project_dir(directory.path());
  let mut handle = HttpReadHandle::new(server.connection(), std::time::Duration::from_secs(10));

  let error = handle
    .read_snapshot(&cwd, None, &run_logs(&cwd))
    .await
    .expect_err("tools/call が 404 を返し続ける場合は読み取り失敗です");
  assert!(matches!(error, ToolError::Transport(_)), "セッション消失の失敗は輸送エラーです: {error}");

  let events = server.session_events();
  assert_eq!(
    events.iter().filter(|event| event.starts_with("new ")).count(),
    2,
    "initialize は初回と再試行の 2 回だけです: {events:?}"
  );
  let calls = server.recorded_calls();
  assert_eq!(calls.len(), 2, "tools/call は初回と再試行の 2 回だけです: {calls:?}");
  assert!(calls.iter().all(|call| call["name"] == calls[0]["name"]), "再試行は同じ道具を送り直します: {calls:?}");
}

#[tokio::test]
async fn connection_refused_is_a_transport_error_not_an_empty_snapshot() {
  // 常駐サーバーが落ちている（接続拒否）ときは、空 snapshot を成功として返さず輸送エラーにする。
  let directory = tempfile::tempdir().expect("一時ディレクトリを作れます");
  let cwd = project_dir(directory.path());
  // 待ち受けていないポートへ接続する。ポートは立ててすぐ落として確実に空ける。
  let server = {
    let state = write_state(directory.path(), json!({ "goals": [] }));
    let server = HttpMockServer::start(&state, None);
    let port = server.port();
    drop(server);
    port
  };
  let url = format!("http://127.0.0.1:{server}/");
  let mut handle = HttpReadHandle::new(http_connection(&url, "test-token"), std::time::Duration::from_secs(2));

  let error = handle.read_snapshot(&cwd, None, &run_logs(&cwd)).await.expect_err("接続拒否は読み取り失敗です");
  assert!(
    matches!(error, ToolError::Transport(_)),
    "接続拒否は輸送エラーに分類します（空 snapshot に縮退しません）: {error}"
  );
}

#[tokio::test]
async fn tool_error_is_distinguished_from_transport_failure() {
  // 道具が isError を返す場合は道具エラーで、接続断の輸送エラーとは区別する。
  let directory = tempfile::tempdir().expect("一時ディレクトリを作れます");
  let state = write_state(directory.path(), json!({ "goals": [], "isError": ["takt_list_goals"] }));
  let server = HttpMockServer::start(&state, None);
  let cwd = project_dir(directory.path());
  let mut handle = HttpReadHandle::new(server.connection(), std::time::Duration::from_secs(10));

  let error = handle.read_snapshot(&cwd, None, &run_logs(&cwd)).await.expect_err("道具エラーは読み取り失敗です");
  assert!(matches!(error, ToolError::Tool(_)), "道具の isError は道具エラーに分類します: {error}");
}

#[tokio::test]
async fn read_handle_retries_once_when_the_connection_drops_during_a_call() {
  // 読み取りでは、tools/call の応答が届く前に接続が切れても、セッションを作り直して
  // 1 回だけ再試行し、読み取りを成功させる。
  let directory = tempfile::tempdir().expect("一時ディレクトリを作れます");
  let state = write_state(directory.path(), json!({ "goals": [] }));
  let server = HttpMockServer::start(&state, Some("drop-connection-once"));
  let cwd = project_dir(directory.path());
  let mut handle = HttpReadHandle::new(server.connection(), std::time::Duration::from_secs(10));

  let snapshot = handle.read_snapshot(&cwd, None, &run_logs(&cwd)).await.expect("接続断から再試行して読めます");

  assert_eq!(snapshot.goals.len(), 0, "再試行した読み取りの結果を返します");
  let calls = server.recorded_calls();
  let first = calls.first().expect("呼び出しが記録されます");
  assert_eq!(
    calls.iter().filter(|call| call["name"] == first["name"]).count(),
    2,
    "切れた呼び出しは 1 回だけ送り直されます: {calls:?}"
  );
}

#[tokio::test]
async fn write_handle_never_retries_a_write_when_the_connection_drops_during_a_call() {
  // 書き込みでは、tools/call の応答が届く前に接続が切れた場合、サーバーが書き込みを
  // 適用した後かもしれないため再試行しない。失敗として表面化し、書き込み道具は
  // 1 回だけサーバーへ渡る。
  let directory = tempfile::tempdir().expect("一時ディレクトリを作れます");
  let state = write_state(directory.path(), json!({}));
  let server = HttpMockServer::start(&state, Some("drop-connection-once"));
  let cwd = project_dir(directory.path());
  let mut handle = HttpReadHandle::new_for_write(server.connection(), std::time::Duration::from_secs(10));
  let goal_id =
    takt_dash_backend::domain::GoalId::try_from("11111111-1111-4111-8111-111111111111").expect("ゴール ID を作れます");
  let question_id =
    takt_dash_backend::domain::InquiryId::try_from("8f14e45f-ceea-4f6a-9a3c-0f1a2b3c4d5e").expect("質問 ID を作れます");

  let error = takt_dash_backend::mcp::WriteToolSet::new(&mut handle, cwd.clone())
    .answer_goal_question(&goal_id, &question_id, json!({ "text": "はい" }))
    .await
    .expect_err("接続断した書き込みは失敗として表面化します");

  assert!(matches!(error, ToolError::Transport(_)), "輸送エラーです: {error}");
  let calls = server.recorded_calls();
  assert_eq!(
    calls.iter().filter(|call| call["name"] == "takt_answer_goal_question").count(),
    1,
    "書き込み道具は 1 回だけサーバーへ渡ります: {calls:?}"
  );
}

#[tokio::test]
async fn dropping_the_last_handle_closes_its_session_on_the_server() {
  // セッションを使い終えたら（最後の持ち主が消えたら）DELETE で閉じる。接続先の設定が
  // 変わって作り直した読み取りハンドルの古いセッションを、サーバーに残さない。
  let directory = tempfile::tempdir().expect("一時ディレクトリを作れます");
  let state = write_state(directory.path(), json!({ "goals": [] }));
  let server = HttpMockServer::start(&state, None);
  let cwd = project_dir(directory.path());
  let mut handle = HttpReadHandle::new(server.connection(), std::time::Duration::from_secs(10));
  handle.read_snapshot(&cwd, None, &run_logs(&cwd)).await.expect("読み取れます");
  assert_eq!(server.live_session_count(), 1, "読み取りの間はセッションが 1 つ生きています");

  drop(handle);

  server.wait_for_live_sessions(0).await;
}

#[tokio::test]
async fn handles_sharing_a_session_recover_together_after_a_server_restart() {
  // 画面の読み取りと書き込みは、サーバーごとの 1 つのセッションを共有する。サーバーの再起動で
  // そのセッションが消えても、共有するハンドルは自動で作り直し、作り直すのは 1 つだけ。
  let directory = tempfile::tempdir().expect("一時ディレクトリを作れます");
  let state = write_state(directory.path(), json!({ "goals": [] }));
  let cwd = project_dir(directory.path());
  let healthy = HttpMockServer::start(&state, None);
  let session = HttpSession::new(healthy.connection());
  let timeout = std::time::Duration::from_secs(10);
  let mut first = HttpReadHandle::with_session(session.clone(), timeout);
  let mut second = HttpReadHandle::with_session(session.clone(), timeout);

  first.read_snapshot(&cwd, None, &run_logs(&cwd)).await.expect("1 つ目のハンドルで読み取れます");
  second.read_snapshot(&cwd, None, &run_logs(&cwd)).await.expect("2 つ目のハンドルで読み取れます");
  assert_eq!(healthy.created_session_count(), 1, "2 つのハンドルは 1 つのセッションを共有します");

  let port = healthy.port();
  drop(healthy);
  let restarted = HttpMockServer::start_on_port(&state, None, port);
  let logs = run_logs(&cwd);
  let (first_read, second_read) =
    tokio::join!(first.read_snapshot(&cwd, None, &logs), second.read_snapshot(&cwd, None, &logs));
  first_read.expect("再起動後、1 つ目のハンドルは自動で再接続します");
  second_read.expect("再起動後、2 つ目のハンドルは自動で再接続します");

  assert_eq!(
    restarted.created_session_count(),
    1,
    "再起動後に作り直すセッションは 1 つだけです: {:?}",
    restarted.session_events()
  );
}

#[tokio::test]
async fn closing_a_session_deletes_it_and_the_next_call_creates_a_new_one() {
  // backend の停止時は、DELETE の応答を待ってセッションを閉じる。閉じたあとの要求は、
  // セッションを作り直して通る。
  let directory = tempfile::tempdir().expect("一時ディレクトリを作れます");
  let state = write_state(directory.path(), json!({ "goals": [] }));
  let server = HttpMockServer::start(&state, None);
  let cwd = project_dir(directory.path());
  let mut handle = HttpReadHandle::new(server.connection(), std::time::Duration::from_secs(10));
  handle.read_snapshot(&cwd, None, &run_logs(&cwd)).await.expect("読み取れます");

  handle.close().await;

  assert_eq!(server.live_session_count(), 0, "閉じたセッションはサーバーに残りません: {:?}", server.session_events());
  assert_eq!(handle.session_count(), 0, "閉じたハンドルはセッションを保持しません");
  handle.read_snapshot(&cwd, None, &run_logs(&cwd)).await.expect("閉じたあとの読み取りは作り直して通ります");
  assert_eq!(server.live_session_count(), 1, "作り直したセッションが 1 つ生きています");
}

#[tokio::test]
async fn a_session_whose_initialization_fails_midway_is_closed() {
  // initialize は成功したが notifications/initialized が失敗した場合、サーバーはセッションを
  // 作り終えている。保存しないセッションを残さないよう、DELETE で閉じる。
  let directory = tempfile::tempdir().expect("一時ディレクトリを作れます");
  let state = write_state(directory.path(), json!({ "goals": [] }));
  let server = HttpMockServer::start(&state, Some("fail-initialized"));
  let mut handle = HttpReadHandle::new(server.connection(), std::time::Duration::from_secs(10));

  handle.connect().await.expect_err("初期化の通知が失敗した接続は失敗です");

  assert_eq!(handle.session_count(), 0, "確立に失敗したセッションは保持しません");
  server.wait_for_live_sessions(0).await;
  assert_eq!(server.created_session_count(), 1, "サーバーはセッションを 1 つ作っていました");
}

fn answer_ids() -> (takt_dash_backend::domain::GoalId, takt_dash_backend::domain::InquiryId) {
  let goal_id =
    takt_dash_backend::domain::GoalId::try_from("11111111-1111-4111-8111-111111111111").expect("ゴール ID を作れます");
  let question_id =
    takt_dash_backend::domain::InquiryId::try_from("8f14e45f-ceea-4f6a-9a3c-0f1a2b3c4d5e").expect("質問 ID を作れます");
  (goal_id, question_id)
}

#[tokio::test]
async fn a_write_that_cannot_connect_on_an_established_session_is_reported_as_not_sent() {
  // 共有セッションが確立済みだと、書き込みの前の connect() は何もせずに通る。そのあとで
  // takt-mcp が止まっていると、道具を送る段で接続を張れない。要求は届いていないので、
  // 結果が不明な失敗（I/O エラー）ではなく、送る前の失敗として分けて返す。
  let directory = tempfile::tempdir().expect("一時ディレクトリを作れます");
  let state = write_state(directory.path(), json!({}));
  let server = HttpMockServer::start(&state, None);
  let cwd = project_dir(directory.path());
  let session = HttpSession::new(server.connection());
  let timeout = std::time::Duration::from_secs(10);
  let mut reader = HttpReadHandle::with_session(session.clone(), timeout);
  reader.connect().await.expect("共有セッションを確立できます");
  drop(server);

  let mut writer = HttpReadHandle::with_session_for_write(session, timeout);
  writer.connect().await.expect("確立済みのセッションでは、接続の確認は何も送らずに通ります");
  let (goal_id, question_id) = answer_ids();
  let error = takt_dash_backend::mcp::WriteToolSet::new(&mut writer, cwd)
    .answer_goal_question(&goal_id, &question_id, json!({ "text": "はい" }))
    .await
    .expect_err("止まっているサーバーへの書き込みは失敗です");

  assert!(
    matches!(error, ToolError::Transport(TransportError::NotSent(_))),
    "接続を張れなかった書き込みは、送る前の失敗です: {error:?}"
  );
}

#[tokio::test]
async fn a_write_whose_lost_session_cannot_be_recreated_is_reported_as_not_sent() {
  // 未知セッション（404）を受けた書き込みは処理されていない。セッションの作り直しに失敗すれば
  // 再試行も送っていないので、送る前の失敗として返す。書き込み道具が処理された記録は無い。
  let directory = tempfile::tempdir().expect("一時ディレクトリを作れます");
  let state = write_state(directory.path(), json!({}));
  let server = HttpMockServer::start(&state, Some("drop-session-then-refuse-initialize"));
  let cwd = project_dir(directory.path());
  let mut writer = HttpReadHandle::new_for_write(server.connection(), std::time::Duration::from_secs(10));
  writer.connect().await.expect("最初のセッションは確立できます");
  let (goal_id, question_id) = answer_ids();

  let error = takt_dash_backend::mcp::WriteToolSet::new(&mut writer, cwd)
    .answer_goal_question(&goal_id, &question_id, json!({ "text": "はい" }))
    .await
    .expect_err("セッションを作り直せない書き込みは失敗です");

  assert!(
    matches!(error, ToolError::Transport(TransportError::NotSent(_))),
    "作り直しに失敗した書き込みは、送る前の失敗です: {error:?}"
  );
  assert_eq!(server.created_session_count(), 1, "作り直しは成功していません");
}

#[tokio::test]
async fn a_session_whose_initialize_body_cannot_be_read_is_closed() {
  // initialize の応答の先頭で Mcp-Session-Id を受け取ったあと、本文を読めなかった場合も、
  // サーバーはセッションを作り終えている。ID を失わずに DELETE で閉じる。
  let directory = tempfile::tempdir().expect("一時ディレクトリを作れます");
  let state = write_state(directory.path(), json!({ "goals": [] }));
  let server = HttpMockServer::start(&state, Some("garble-initialize"));
  let mut handle = HttpReadHandle::new(server.connection(), std::time::Duration::from_secs(10));

  handle.connect().await.expect_err("本文を読めない initialize は失敗です");

  assert_eq!(server.created_session_count(), 1, "サーバーはセッションを 1 つ作っていました");
  assert_eq!(
    server.live_session_count(),
    0,
    "確立が失敗として返った時点で、作られたセッションは閉じています: {:?}",
    server.session_events()
  );
}

#[tokio::test]
async fn initialize_504_closes_the_session_named_in_the_response_header() {
  let directory = tempfile::tempdir().unwrap();
  let state = write_state(directory.path(), json!({}));
  let server = HttpMockServer::start(&state, Some("timeout-initialize-with-id"));
  let mut handle = HttpReadHandle::new(server.connection(), std::time::Duration::from_secs(10));
  assert!(matches!(handle.connect().await, Err(TransportError::NotSentTimeout(_))));
  assert_eq!(handle.session_count(), 0);
  assert_eq!(server.created_session_count(), 1);
  assert_eq!(server.live_session_count(), 0, "initialize returned a disposable session ID with the 504");
}

#[tokio::test]
async fn tools_call_504_with_session_id_header_keeps_shared_session_alive() {
  let directory = tempfile::tempdir().unwrap();
  let state = write_state(
    directory.path(),
    json!({
      "runs": {
        "r1": {
          "runSlug": "r1",
          "status": "running",
          "startedAt": "2026-11-13T09:00:00Z",
          "stepLogs": []
        }
      }
    }),
  );
  let server = HttpMockServer::start(&state, Some("timeout-call-once-with-id"));
  let cwd = project_dir(directory.path());
  let slug = takt_dash_backend::domain::RunSlug::try_from("r1").unwrap();
  let session = HttpSession::new(server.connection());
  let mut first = HttpReadHandle::with_session(session.clone(), std::time::Duration::from_secs(10));
  let mut second = HttpReadHandle::with_session(session, std::time::Duration::from_secs(10));
  first.connect().await.expect("shared session establishes");
  assert_eq!(server.created_session_count(), 1);
  assert_eq!(server.live_session_count(), 1);

  let error =
    first.read_remote_run_page(&cwd, &slug, 0, 50).await.expect_err("504 on tools/call returns a timeout error");
  assert!(matches!(error, ToolError::Transport(TransportError::Timeout(_))));
  assert_eq!(server.live_session_count(), 1, "504 on an established tools/call must not DELETE the shared session");
  assert_eq!(first.session_count(), 1);

  let page = second.read_remote_run_page(&cwd, &slug, 0, 50).await.expect("peer reuses the live shared session");
  assert_eq!(page["runSlug"], "r1");
  assert_eq!(server.created_session_count(), 1, "peer call reuses the established session without recreating it");
  assert_eq!(server.live_session_count(), 1);
}

#[tokio::test]
async fn closing_waits_for_an_establishment_in_flight_and_closes_its_session() {
  // backend の停止時に確立の途中だったセッションも、確立が終わるのを待ってから閉じる。
  // 待たずに閉じると、あとから保存されたセッションがサーバーに残る。
  let directory = tempfile::tempdir().expect("一時ディレクトリを作れます");
  let state = write_state(directory.path(), json!({ "goals": [] }));
  let server = HttpMockServer::start(&state, Some("slow-initialize:300"));
  let session = HttpSession::new(server.connection());
  let mut handle = HttpReadHandle::with_session(session.clone(), std::time::Duration::from_secs(10));
  let connecting = tokio::spawn(async move { handle.connect().await });
  // サーバーが initialize を受け取り、セッションを採番するまで待つ（応答はまだ返っていない）。
  let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
  while server.created_session_count() == 0 {
    assert!(std::time::Instant::now() < deadline, "initialize がサーバーに届きません");
    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
  }

  session.close().await;

  assert_eq!(server.live_session_count(), 0, "確立の途中だったセッションも閉じています: {:?}", server.session_events());
  connecting.await.expect("確立のタスクが終わります").expect("確立そのものは成功しています");
}

#[tokio::test]
async fn a_slow_establishment_outlives_its_callers_and_is_shared_once_it_finishes() {
  // 確立は initialize と notifications/initialized の 2 往復のあいだ鍵を持つ。1 往復は上限の
  // 内側でも、確立の全体が呼び出しの期限を超えると、呼び出しは期限で離れる（#576）。確立の
  // タスクは最後まで走り、鍵を待っていたほうも時間切れにならずに、作り終えたセッションを
  // 共有する。
  let directory = tempfile::tempdir().expect("一時ディレクトリを作れます");
  let state = write_state(directory.path(), json!({ "goals": [] }));
  // 1 往復は 1.7 秒（上限の 3 秒以内）。確立の全体は 3.4 秒かかり、呼び出しの期限を超える。
  let server = HttpMockServer::start(&state, Some("slow-initialize:1700"));
  let session = HttpSession::new(server.connection());
  let timeout = std::time::Duration::from_secs(3);
  let mut first = HttpReadHandle::with_session(session.clone(), timeout);
  let mut second = HttpReadHandle::with_session(session, timeout);

  let (first_result, second_result) = tokio::join!(first.connect(), second.connect());

  assert!(matches!(first_result, Err(TransportError::NotSentTimeout(3))), "呼び出しは期限で離れます: {first_result:?}");
  assert!(
    matches!(second_result, Err(TransportError::NotSentTimeout(3))),
    "鍵を待っていた呼び出しも期限で離れます: {second_result:?}"
  );
  let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
  while first.session_count() == 0 {
    assert!(std::time::Instant::now() < deadline, "確立のタスクがセッションを保存しません");
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
  }
  second.connect().await.expect("作り終えたセッションを使えます");
  assert_eq!(server.created_session_count(), 1, "作るセッションは 1 つだけです");
}

#[tokio::test]
async fn a_write_that_must_recreate_a_session_dropped_by_another_request_is_reported_as_not_sent() {
  // 書き込みの前の接続の確認のあとで、ほかの要求が 404 を受けて共有セッションを手放すと、
  // 書き込みは道具を送る前にセッションを作り直す。その失敗は、道具を送っていないので、
  // 送る前の失敗として返す。
  let directory = tempfile::tempdir().expect("一時ディレクトリを作れます");
  let state = write_state(directory.path(), json!({ "goals": [] }));
  let server = HttpMockServer::start(&state, Some("drop-session-then-refuse-initialize"));
  let cwd = project_dir(directory.path());
  let session = HttpSession::new(server.connection());
  let timeout = std::time::Duration::from_secs(10);
  let mut reader = HttpReadHandle::with_session(session.clone(), timeout);
  let mut writer = HttpReadHandle::with_session_for_write(session, timeout);
  writer.connect().await.expect("書き込みの前の接続の確認は通ります");
  reader.read_snapshot(&cwd, None, &run_logs(&cwd)).await.expect_err("読み取りは 404 を受け、作り直しにも失敗します");
  assert_eq!(writer.session_count(), 0, "読み取りが共有セッションを手放しています");
  let calls_before = server.recorded_calls().len();
  let (goal_id, question_id) = answer_ids();

  let error = takt_dash_backend::mcp::WriteToolSet::new(&mut writer, cwd)
    .answer_goal_question(&goal_id, &question_id, json!({ "text": "はい" }))
    .await
    .expect_err("セッションを作り直せない書き込みは失敗です");

  assert!(
    matches!(error, ToolError::Transport(TransportError::NotSent(_))),
    "道具を送る前の作り直しの失敗は、送る前の失敗です: {error:?}"
  );
  assert_eq!(server.recorded_calls().len(), calls_before, "書き込み道具はサーバーへ送っていません");
}

/// mock サーバーへの接続先を、レジストリが受け取る HTTP の接続先として取り出す。
fn http_server_of(server: &HttpMockServer) -> takt_dash_backend::config::HttpMcpServer {
  match server.connection() {
    | takt_dash_backend::config::McpConnection::Http(server) => server,
    | takt_dash_backend::config::McpConnection::Stdio(_) => unreachable!("mock は HTTP の接続先です"),
  }
}

/// レジストリに常駐サーバーのセッションを登録し、確立まで済ませる。
async fn establish_registered_session(
  registry: &takt_dash_backend::mcp::McpClientRegistry,
  server_id: &str,
  server: &HttpMockServer,
) {
  let session = registry.http_session(server_id, &http_server_of(server));
  let mut handle = HttpReadHandle::with_session(session, std::time::Duration::from_secs(5));
  handle.connect().await.expect("セッションを確立できます");
}

#[tokio::test]
async fn shutdown_does_not_wait_for_an_unresponsive_server_before_closing_the_others() {
  // DELETE に応答しないサーバーが ID の並びで前にあっても、後ろの応答するサーバーのセッションは
  // 待たずに閉じる。1 件ずつ閉じると、後ろのサーバーは前の DELETE の打ち切り（5 秒）を待つ。
  let directory = tempfile::tempdir().expect("一時ディレクトリを作れます");
  let state = write_state(directory.path(), json!({ "goals": [] }));
  let hanging = HttpMockServer::start(&state, Some("hang-delete"));
  let responsive = HttpMockServer::start(&state, None);
  let registry = takt_dash_backend::mcp::McpClientRegistry::new();
  establish_registered_session(&registry, "a-hanging", &hanging).await;
  establish_registered_session(&registry, "b-responsive", &responsive).await;
  assert_eq!(responsive.live_session_count(), 1);

  let _ = tokio::time::timeout(std::time::Duration::from_secs(3), registry.shutdown_all()).await;

  assert_eq!(
    responsive.live_session_count(),
    0,
    "応答するサーバーのセッションは、応答しないサーバーを待たずに閉じます: {:?}",
    responsive.session_events()
  );
  assert_eq!(hanging.live_session_count(), 1, "応答しないサーバーのセッションは閉じられません");
}

proptest::proptest! {
  #![proptest_config(proptest::prelude::ProptestConfig::with_cases(6))]

  /// 停止は、DELETE に応答しないサーバーが ID の並びのどこにあっても、応答するサーバーの
  /// セッション（レジストリの置き場とプロジェクトの読み取りハンドル）と、起動済みの子プロセスを
  /// 閉じ終える。時間は、上限を大きく超えなかったかだけを見る（高負荷のホストでも揺れないように）。
  #[test]
  fn shutdown_closes_everything_that_responds_whatever_the_order(
    servers in proptest::collection::vec((proptest::prelude::any::<u8>(), proptest::prelude::any::<bool>()), 1..=3),
    reads in proptest::collection::vec(proptest::prelude::any::<usize>(), 0..=2),
    children in 0usize..=2,
  ) {
    let runtime = tokio::runtime::Builder::new_multi_thread()
      .enable_all()
      .build()
      .expect("テストの tokio ランタイムを作れます");
    runtime.block_on(async {
      let directory = tempfile::tempdir().expect("一時ディレクトリを作れます");
      let state = write_state(directory.path(), json!({ "goals": [] }));
      let registry = takt_dash_backend::mcp::McpClientRegistry::new();
      let mocks: Vec<(HttpMockServer, bool)> = servers
        .iter()
        .map(|(_, hangs)| (HttpMockServer::start(&state, if *hangs { Some("hang-delete") } else { None }), *hangs))
        .collect();
      for (index, ((order, _), (mock, _))) in servers.iter().zip(&mocks).enumerate() {
        establish_registered_session(&registry, &format!("{order:03}-{index}"), mock).await;
      }
      let mut read_handles = Vec::new();
      for pick in &reads {
        let (mock, _) = &mocks[pick % mocks.len()];
        let mut handle = HttpReadHandle::new(mock.connection(), std::time::Duration::from_secs(5));
        handle.connect().await.expect("読み取りハンドルのセッションを確立できます");
        read_handles.push(std::sync::Arc::new(tokio::sync::Mutex::new(handle)));
      }
      let processes = directory.path().join("processes.txt");
      for index in 0..children {
        let mut config = mock_config(directory.path(), &state, None);
        config.args.push("--processes".to_owned());
        config.args.push(processes.display().to_string());
        let (client, _) = registry.client("local", &format!("proj-{index}"), takt_dash_backend::mcp::Lane::Write, || config);
        client.lock().await.warm_up().await.expect("子プロセスを起動できます");
      }
      let pids: Vec<u32> = std::fs::read_to_string(&processes)
        .unwrap_or_default()
        .lines()
        .map(|line| line.trim().parse().expect("pid を読めます"))
        .collect();
      proptest::prop_assert_eq!(pids.len(), children);

      let deadline = std::time::Duration::from_secs(2);
      let started = std::time::Instant::now();
      registry.shutdown_within(deadline, read_handles).await;
      let elapsed = started.elapsed();

      proptest::prop_assert!(
        elapsed < deadline + std::time::Duration::from_millis(2500),
        "停止は上限を大きく超えません（{:?}）",
        elapsed
      );
      for (mock, hangs) in &mocks {
        if !hangs {
          proptest::prop_assert_eq!(mock.live_session_count(), 0, "応答するサーバーのセッションは閉じます: {:?}", mock.session_events());
        }
      }
      for pid in pids {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while process_exists(pid) && std::time::Instant::now() < deadline {
          tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        proptest::prop_assert!(!process_exists(pid), "起動済みの子プロセス {} は止まります", pid);
      }
      Ok(())
    })?;
  }
}

#[tokio::test]
async fn dropping_a_session_during_an_establishment_longer_than_the_close_wait_closes_it_afterwards() {
  // 設定の反映などで置き場を手放すとき（`Drop`）は、確立の鍵を待たない。確立が停止時の待ち
  // （5 秒）より長くかかっても、確立は別のタスクで最後まで走り、終わってから最後の持ち主が
  // 消えた時点で DELETE を送る。サーバーにセッションを残さない。
  let directory = tempfile::tempdir().expect("一時ディレクトリを作れます");
  let state = write_state(directory.path(), json!({ "goals": [] }));
  // initialize と notifications/initialized をそれぞれ 3 秒遅らせ、確立の全体を 6 秒にします。
  let server = HttpMockServer::start(&state, Some("slow-initialize:3000"));
  let session = HttpSession::new(server.connection());
  let mut handle = HttpReadHandle::with_session(session, std::time::Duration::from_secs(10));
  // 確立を始めたところで、呼び出しを打ち切ってハンドル（最後の持ち主）を捨てます。
  let _ = tokio::time::timeout(std::time::Duration::from_millis(500), handle.connect()).await;
  drop(handle);
  assert_eq!(server.created_session_count(), 1, "サーバーはセッションを採番しています");

  let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
  while server.live_session_count() != 0 {
    assert!(std::time::Instant::now() < deadline, "確立のあとでセッションを閉じます: {:?}", server.session_events());
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
  }
}

// 中C: the inquiry times out while the proposal branch renews its session after a 404.
#[tokio::test]
async fn review_488_reconnect_rechecks_auxiliary_budget_before_retry() {
  use std::{sync::Arc, time::Duration};

  use takt_dash_backend::mcp::{tools::read_keys::default_file_key, AuxBudget, ReadScope, ReadToolSet, ScopedOptions};
  let directory = tempfile::tempdir().unwrap();
  let proposals = "takt_list_goal_registration_proposals";
  let inquiries = "takt_list_standalone_inquiries";
  let state = write_state(
    directory.path(),
    json!({"goals":[],"tasks":[],"delayMs":{inquiries:2500},"httpStatus":{proposals:404}}),
  );
  let cwd = project_dir(directory.path());
  let server = HttpMockServer::start(&state, Some("slow-initialize:600"));
  let session = HttpSession::new(server.connection());
  let mut root = HttpReadHandle::with_session(session.clone(), Duration::from_secs(5));
  root.connect().await.unwrap();
  let budget = Arc::new(AuxBudget::new());
  let permits = Arc::new(tokio::sync::Semaphore::new(4));
  root.set_permits(Some(permits.clone()));
  root.set_budget(Some(budget.clone()));
  // Only the inquiry has a short deadline. The renewal itself has time to finish.
  let mut inquiry = HttpReadHandle::with_session(session, Duration::from_millis(700));
  inquiry.set_permits(Some(permits));
  inquiry.set_budget(Some(budget.clone()));
  let mut notices = root.fork();
  let mut proposal = root.fork();
  let mut core = ReadToolSet::new(&mut root, cwd.clone());
  let mut branches = [
    ReadToolSet::new(&mut inquiry, cwd.clone()),
    ReadToolSet::new(&mut notices, cwd.clone()),
    ReadToolSet::new(&mut proposal, cwd.clone()),
  ];
  let options = ScopedOptions {
    scope:      ReadScope::Full,
    use_keys:   false,
    tasks_skip: false,
    key_settle: Duration::ZERO,
    file_key:   default_file_key,
    workflows:  Default::default(),
    budget:     budget.clone(),
  };
  let logs = run_logs(&cwd);
  let renewing = async {
    server.wait_for_live_sessions(2).await;
    assert!(!budget.timed_out());
    assert!(server.recorded_calls().iter().any(|c| c["name"] == inquiries));
  };
  let (read, ()) = tokio::join!(core.read_snapshot_scoped(None, &logs, &mut branches, options), renewing);
  assert!(budget.timed_out());
  assert_eq!(
    server.recorded_calls().iter().filter(|c| c["name"] == proposals).count(),
    1,
    "only the original request that received 404 may reach the server"
  );
  assert!(read.is_ok(), "{read:?}");
}

enum ScopedExit {
  Success,
  Error,
  Cancel,
}

async fn check_remote_reads_after_scoped_exit(exit: ScopedExit) {
  use std::{sync::Arc, time::Duration};

  use takt_dash_backend::{
    domain::RunSlug,
    mcp::{tools::read_keys::default_file_key, AuxBudget, ReadScope, ReadToolSet, ScopedOptions},
  };

  let directory = tempfile::tempdir().unwrap();
  let mut state = json!({
    "goals":[], "tasks":[],
    "runs":{"r1":{"runSlug":"r1","status":"running","startedAt":"2026-11-13T09:00:00Z"}},
    "holdPage":{"name":"takt_list_tasks","offset":0}, "delayMs":{"takt_list_standalone_inquiries":1500}
  });
  if matches!(exit, ScopedExit::Error) {
    state["tasks"] = json!([{"name":"t1","status":"invalid-task-status"}]);
  }
  let path = write_state(directory.path(), state.clone());
  let server = HttpMockServer::start(&path, None);
  let cwd = project_dir(directory.path());
  let session = HttpSession::new(server.connection());
  let mut root = HttpReadHandle::with_session(session.clone(), Duration::from_secs(5));
  let mut inquiry = HttpReadHandle::with_session(session, Duration::from_millis(200));
  let mut notices = root.fork();
  let mut proposals = root.fork();
  let mut core = ReadToolSet::new(&mut root, cwd.clone());
  let mut branches = [
    ReadToolSet::new(&mut inquiry, cwd.clone()),
    ReadToolSet::new(&mut notices, cwd.clone()),
    ReadToolSet::new(&mut proposals, cwd.clone()),
  ];
  let budget = Arc::new(AuxBudget::new());
  let options = ScopedOptions {
    scope:      ReadScope::Full,
    use_keys:   false,
    tasks_skip: false,
    key_settle: Duration::ZERO,
    file_key:   default_file_key,
    workflows:  Default::default(),
    budget:     budget.clone(),
  };
  let logs = run_logs(&cwd);
  {
    let mut scoped = Box::pin(core.read_snapshot_scoped(None, &logs, &mut branches, options));
    // Hold the core response until the inquiry branch exhausts this cycle's budget.
    let depleted = async {
      while !budget.timed_out() {
        tokio::time::sleep(Duration::from_millis(5)).await;
      }
    };
    tokio::select! {
      result = &mut scoped => panic!("scoped read finished before the task list was released: {result:?}"),
      () = depleted => {}
    }
    match exit {
      | ScopedExit::Cancel => drop(scoped),
      | ScopedExit::Success | ScopedExit::Error => {
        state.as_object_mut().unwrap().remove("holdPage");
        let next = directory.path().join("next.json");
        std::fs::write(&next, state.to_string()).unwrap();
        std::fs::rename(next, &path).unwrap();
        let result = scoped.await;
        assert!(
          matches!((exit, &result), (ScopedExit::Success, Ok(_)) | (ScopedExit::Error, Err(ToolError::Parse(_)))),
          "{result:?}"
        );
      },
    }
  }

  let slug = RunSlug::try_from("r1").unwrap();
  let mut results = Vec::new();
  for tools in std::iter::once(&mut core).chain(&mut branches) {
    results.push(tools.read_remote_run(&slug).await.map(|run| run.run_slug));
  }
  let sent = server
    .recorded_calls()
    .into_iter()
    .filter(|c| c["name"] == "takt_get_run" && c["arguments"]["runSlug"] == "r1")
    .count();
  assert_eq!(sent, 4, "each reused tool set must send its run detail request: {results:?}");
  for result in results {
    assert_eq!(result.unwrap(), slug);
  }
}

#[tokio::test]
async fn remote_run_after_scoped_success_reaches_server() {
  check_remote_reads_after_scoped_exit(ScopedExit::Success).await;
}

#[tokio::test]
async fn remote_run_after_scoped_error_reaches_server() {
  check_remote_reads_after_scoped_exit(ScopedExit::Error).await;
}

#[tokio::test]
async fn remote_run_after_scoped_cancel_reaches_server() {
  check_remote_reads_after_scoped_exit(ScopedExit::Cancel).await;
}

#[tokio::test]
async fn initial_session_establishment_rechecks_auxiliary_budget_before_send() {
  use std::{sync::Arc, time::Duration};

  use takt_dash_backend::mcp::{AuxBudget, CallError, ToolCaller};
  let directory = tempfile::tempdir().unwrap();
  let release = directory.path().join("release-initialize");
  let state = write_state(directory.path(), json!({"standaloneInquiries":[], "initializeReleaseFile":release}));
  let server = HttpMockServer::start(&state, Some("hold-initialize"));
  let mut handle = HttpReadHandle::with_session(HttpSession::new(server.connection()), Duration::from_secs(5));
  let budget = Arc::new(AuxBudget::new());
  handle.set_budget(Some(budget.clone()));
  handle.set_aux(true);
  let name = "takt_list_standalone_inquiries";
  let exhaust_during_initialize = async {
    server.wait_for_live_sessions(1).await;
    assert!(server.recorded_calls().is_empty());
    budget.mark_timed_out();
    std::fs::write(&release, "").unwrap();
  };
  let (result, ()) = tokio::join!(handle.call_tool(name, json!({"cwd":directory.path()})), exhaust_during_initialize);
  // notifications/initialized reached the server, so establishment itself succeeded.
  assert!(server.session_events().iter().any(|event| event.starts_with("reuse ")));
  assert!(server.recorded_calls().is_empty(), "an exhausted auxiliary reached the server");
  assert!(matches!(result, Err(CallError::Transport(TransportError::NotSent(_)))));
}

#[tokio::test]
async fn bare_session_404_does_not_replay_a_write_but_allows_the_next_write_to_reconnect() {
  let directory = tempfile::tempdir().unwrap();
  let state = write_state(directory.path(), json!({ "httpStatus": { "takt_answer_goal_question": 404 } }));
  let server = HttpMockServer::start(&state, None);
  let cwd = project_dir(directory.path());
  let mut writer = HttpReadHandle::new_for_write(server.connection(), std::time::Duration::from_secs(10));
  let (goal_id, question_id) = answer_ids();
  let calls = || server.recorded_calls().iter().filter(|call| call["name"] == "takt_answer_goal_question").count();

  let result = takt_dash_backend::mcp::WriteToolSet::new(&mut writer, cwd.clone())
    .answer_goal_question(&goal_id, &question_id, json!({ "text": "fixture first operation" }))
    .await;
  assert!(matches!(result, Err(ToolError::Transport(_))));
  assert_eq!(calls(), 1, "one attempt for the failed write");
  assert_eq!(server.created_session_count(), 1, "the failed operation does not reconnect");

  // The server is healthy for the next independently requested write.
  std::fs::write(&state, "{}").unwrap();
  takt_dash_backend::mcp::WriteToolSet::new(&mut writer, cwd)
    .answer_goal_question(&goal_id, &question_id, json!({ "text": "fixture next operation" }))
    .await
    .unwrap();
  assert_eq!(calls(), 2, "one attempt for each of the two operations");
  assert_eq!(server.created_session_count(), 2, "the next operation establishes a fresh session");
}

#[tokio::test]
async fn a_write_whose_session_expired_with_32001_recreates_and_retries() {
  // takt #140 の修正後、使われないまま期限を過ぎたセッションへの書き込みは HTTP 404 かつ
  // JSON-RPC -32001（Session not found）で返る。書き込みはこれを失効とみなし、セッションを
  // 作り直して 1 回だけ再試行して成功する。素の 404 と違い、送信済みの要求を送り直す理由に
  // ならない -32001 は、要求が処理されていないことが分かるため、書き込みでも再試行できる。
  let directory = tempfile::tempdir().unwrap();
  let state = write_state(directory.path(), json!({}));
  let server = HttpMockServer::start(&state, Some("expire-session-on-call-32001"));
  let cwd = project_dir(directory.path());
  let mut writer = HttpReadHandle::new_for_write(server.connection(), std::time::Duration::from_secs(10));
  writer.connect().await.expect("最初のセッションは確立できます");
  let (goal_id, question_id) = answer_ids();

  takt_dash_backend::mcp::WriteToolSet::new(&mut writer, cwd)
    .answer_goal_question(&goal_id, &question_id, json!({ "text": "はい" }))
    .await
    .expect("-32001 の失効は作り直して再試行し、書き込みが成功します");

  assert_eq!(server.created_session_count(), 2, "失効したセッションを作り直しています");
  let calls = server.recorded_calls();
  assert_eq!(
    calls.iter().filter(|call| call["name"] == "takt_answer_goal_question").count(),
    2,
    "失効した書き込みは 1 回だけ送り直されます: {calls:?}"
  );
}
