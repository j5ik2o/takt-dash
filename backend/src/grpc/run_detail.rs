//! GetRunDetail の応答のうち run の状態を表す部分を、読み取り元ごとに組み立てる。
//!
//! 読み取り元は2つです。ローカルで読める run は run の保存場所の集計（[`RunLogView`]）から、
//! 保存場所の対応表に無い run と対応表を読めない run（SSH 越しに扱うリモートのサーバーの
//! プロジェクトなど）は takt-mcp の takt_get_run（[`RemoteRun`]）から組み立てます。どちらも
//! 最終ログ時刻を返し、ログの無音の判定は呼び出し側が状態ストアの閾値で行います。
//!
//! 詳細では、要約に含まれない指示書の一覧とタスク本文も takt_get_run の view から読みます。
//! GetRunUpdates の追記分も、ローカルで続きを読めない run は takt_get_run から組み立てます
//! （[`remote_run_updates`]）。
//!
//! GetRunDetail の全体は総上限（[`super::RUN_DETAIL_BUDGET`]）で打ち切ります（[`within_budget`]、
//! issue #59）。回り道の道具の時間切れは「run が無い」ではなく「応答なし」として返します
//! （[`remote_failure_status`]）。

use std::{
  collections::hash_map::DefaultHasher,
  future::Future,
  hash::{Hash, Hasher},
};

use chrono::{DateTime, Utc};
use tonic::Status;

use super::{
  mapping::{optional_timestamp, run_status, step_log},
  resolve::ReadSource,
  run_instruction, run_read_failure_status, TaktDashServiceImpl,
};
use crate::{
  domain::RunSlug,
  mcp::{RemoteRun, ToolCallError, ToolError, TransportError},
  model::{ReportEntry, TaskEntry},
  run_log::SessionActivity,
  run_progress::{
    read_run, read_run_instructions, LogCursor, LogLine, PublicStepLog, RunLogView, RunReadFailure, RunUpdates,
  },
  takt_dash::v1::{self, GetRunDetailResponse, RunReport},
};

/// `work` を受信時点で固定した絶対期限の中で進める。期限に達したら
/// DEADLINE_EXCEEDED を返します（issue #59 の総上限）。公開する文面は、対象や
/// 上限の値を含まない固定文だけです（承認設計の固定診断）。
///
/// tokio の `timeout_at` は内側の future を先に poll
/// するので、期限ちょうどに終わった仕事は結果を返します。
pub(super) async fn within_budget<T>(
  deadline: tokio::time::Instant,
  // 対象は呼び出し側の計測のためだけに受け取り、公開文にも失敗の診断にも
  // 使いません（承認設計の固定診断）。
  _run_slug: &RunSlug,
  work: impl Future<Output = Result<T, Status>>,
) -> Result<T, Status> {
  let budget = deadline.saturating_duration_since(tokio::time::Instant::now());
  match tokio::time::timeout_at(deadline, work).await {
    | Ok(result) => result,
    | Err(_) => {
      tracing::warn!(budget_ms = budget.as_millis() as u64, "run 詳細の読み取りが総上限に達しました。");
      Err(Status::deadline_exceeded("詳細の取得に時間がかかっています。"))
    },
  }
}

/// 遠隔の段で総期限へ達したときの固定分類（承認設計177行）。時間がかかって
/// いる上流の失敗として、DEADLINE_EXCEEDED と分類名を返します。
pub(super) fn remote_timeout_status() -> Status {
  super::failure::classified_status(
    tonic::Code::DeadlineExceeded,
    "takt-mcp からの取得に時間がかかっています。",
    super::failure::UPSTREAM_SLOW,
  )
}

/// 回り道（takt_get_run）でも読めなかったときの状態。詳細・指示書・レポート本文・
/// v0/v1 の更新で共通に使います。
///
/// - 道具の時間切れは「応答なし」（DEADLINE_EXCEEDED）で、分類は `upstream-slow`。HTTP の
///   セッションの確立（送信前の再初期化）が期限切れになった場合も、送っていないことと
///   期限切れの両方を保つ `NotSentTimeout` として届くため、ここに入ります。
/// - それ以外の上流の失敗は、輸送・道具・解析・JSON-RPC のどれでも UNAVAILABLE で、分類は
///   `upstream-failed` です。保存場所の読み取りの失敗 `_local` の状態コードへは戻しません。
///
/// 文面は固定の文だけにします（issue #80 A1）。元の応答や理由の本文は文面にもメタデータにも
/// 入れません。
///
/// 輸送の失敗は run が無いことを意味しないため、保存場所の対応表に無い run（`NotListed`）を
/// NOT_FOUND（画面の 404）にしません。run 詳細で takt が run の記録の不在を明示した断りは、
/// ここへ来る前に [`run_record_absent`] で NOT_FOUND にします。
pub(super) fn remote_failure_status(_local: RunReadFailure, remote: &ToolError) -> Status {
  match remote {
    | ToolError::Transport(TransportError::Timeout(_) | TransportError::NotSentTimeout(_)) => remote_timeout_status(),
    | _ => super::failure::classified_status(
      tonic::Code::Unavailable,
      "takt-mcp から取得できませんでした。",
      super::failure::UPSTREAM_FAILED,
    ),
  }
}

/// takt_get_run が、`run_slug` の run の記録が残っていないと明示して断ったか（issue #570）。
///
/// takt は meta.json の無い run を `Run not found: <runSlug>` で、タスクの worktree が消えた
/// run を `Worktree directory does not exist: [path]` で断ります。どちらも run の記録の不在です。
/// 空や壊れた meta.json も前者の文面になりますが、読める記録が無いことに変わりはありません。
/// 権限の拒否や ENOENT を丸めた `not found` など、ほかの断りは不在と見なしません。
fn run_record_absent(error: &ToolError, run_slug: &RunSlug) -> bool {
  let ToolError::Tool(ToolCallError { tool, message, refused: true }) = error else {
    return false;
  };
  let Some(reason) = message.strip_prefix("Run read failed: ") else {
    return false;
  };
  tool == "takt_get_run"
    && (reason.strip_prefix("Run not found: ") == Some(run_slug.as_str())
      || reason.starts_with("Worktree directory does not exist: "))
}

impl TaktDashServiceImpl {
  /// 状態ストアと run の保存場所（読めなければ takt_get_run）から GetRunDetail の応答を組み立てる。
  pub(super) async fn read_run_detail(
    &self,
    run_slug: RunSlug,
    deadline: tokio::time::Instant,
  ) -> Result<GetRunDetailResponse, Status> {
    let target = self.resolve_run_target(&run_slug)?;
    let stored_run = target.view.runs.iter().find(|run| run.run_slug == run_slug.as_str()).cloned();
    // 完了した run は実行中一覧から消えるため、状態ストアのタスクから名前と時刻を補います。
    // 再開した run は、タスクの sourceRunSlug が元 run の runSlug と一致します。
    let stored_task = target
      .view
      .tasks
      .iter()
      .find(|task| task.run_slug.as_ref() == Some(&run_slug))
      .or_else(|| target.view.tasks.iter().find(|task| task.source_run_slug.as_deref() == Some(run_slug.as_str())))
      .cloned();
    let local = target.resolved.host.is_local();
    let (read, instructions) = if local {
      let run_logs = self.run_log_handle(&target.resolved.project, &target.resolved.cwd, &target.resolved.host)?;
      // 同期の解決と取っ手の取得から戻った時点で残期限を確かめ、期限を過ぎて
      // いれば仕事を始めません。ここまでの消費はローカルの段のため、分類は
      // ローカルの期限切れのままです（issue #80 A1）。
      if tokio::time::Instant::now() >= deadline {
        return Err(Status::deadline_exceeded("詳細の取得に時間がかかっています。"));
      }
      let read = read_run(&run_logs, run_slug.clone()).await;
      // 指示書も run の保存場所から読みます。保存場所を読めない run は takt_get_run から
      // 読む経路へ回るため、失敗はここで確定させず、保存場所から読めた場合にだけ返します。
      let instructions = read_run_instructions(target.resolved.cwd.clone(), run_slug.clone()).await;
      (read, instructions)
    } else {
      // Remote / Unknown ではローカルの run ファイルを 1 回も読まず、MCP 相当の
      // takt_get_run 経路へ直接回します。所属による未対応は NotListed に潰さず、
      // 固定の分類名を持つ Unsupported として扱います（設計書 §5.1）。
      let unsupported = RunReadFailure::Unsupported(
        target.resolved.host.unsupported_reason().unwrap_or("run-files-unsupported-unknown"),
      );
      (Err(unsupported.clone()), Err(unsupported))
    };
    let goal_id = target.view.run_goal_id(run_slug.as_str(), stored_run.as_ref().and_then(|run| run.goal_id.as_ref()));
    let task_name = stored_run
      .as_ref()
      .map(|run| run.task_name.clone())
      .or_else(|| stored_task.as_ref().map(|task| task.name.clone()))
      .map(|task_name| crate::run_log::public_text(task_name.as_str()))
      .unwrap_or_default();
    let mut response = GetRunDetailResponse {
      run_slug: run_slug.as_str().to_owned(),
      session_id: stored_run.as_ref().map(|run| run.session_id.clone()).unwrap_or_default(),
      server_id: target.resolved.server_id.as_str().to_owned(),
      project: target.view.name.as_str().to_owned(),
      goal_id: goal_id.map(|goal_id| goal_id.as_str().to_owned()).unwrap_or_default(),
      task_name,
      summary: stored_run.as_ref().map(|run| crate::run_log::public_text(&run.summary)).unwrap_or_default(),
      instructions: instructions.as_ref().map(|list| list.iter().map(run_instruction).collect()).unwrap_or_default(),
      server_connected: target.view.connected,
      server_last_read_at: optional_timestamp(target.view.last_read_at),
      restored_from_cache: Some(target.view.restored_saved_at.is_some()),
      public_projection_version: super::PUBLIC_PROJECTION_VERSION,
      file_host: Some(target.resolved.host.generation_key()),
      ..Default::default()
    };
    match read {
      | Ok(view) => {
        instructions.map_err(run_read_failure_status)?;
        tracing::info!(
          run_slug = %run_slug.as_str(),
          body_log_bytes_read = view.body_log_bytes_read,
          "run 詳細のために本体ログを読みました。"
        );
        let last_log_at = fill_from_run_log(&mut response, &view, stored_task.as_ref());
        response.workflow_progress = crate::workflow_progress::build_workflow_progress(
          target.resolved.server_id.as_str(),
          target.view.name.as_str(),
          run_slug.as_str(),
          &view,
        );
        response.log_silent = self.store.is_log_silent_at(last_log_at, self.now());
      },
      // 掃除済みの worktree など、run の保存場所が残っていない run はエラーにせず、状態ストアの値と
      // ログが残っていないことを返します。
      | Err(RunReadFailure::Missing) => {
        let started_at = stored_run
          .as_ref()
          .and_then(|run| run.started_at)
          .or_else(|| stored_task.as_ref().and_then(|task| task.started_at));
        let last_log_at = stored_run.as_ref().and_then(|run| run.last_log_at);
        response.logs_removed = true;
        response.status =
          stored_run.as_ref().map_or(v1::RunStatus::Unspecified as i32, |run| run_status(run.status) as i32);
        response.started_at = optional_timestamp(started_at);
        // 現在の step の名前は未確認の主張のため、公開形には出しません
        // （承認設計101行）。
        response.current_step = None;
        response.current_iteration = stored_run.as_ref().and_then(|run| run.current_iteration);
        response.current_step_started_at =
          optional_timestamp(stored_run.as_ref().and_then(|run| run.current_step_started_at));
        response.last_log_at = optional_timestamp(last_log_at);
        response.log_silent = self.store.is_log_silent_at(last_log_at, self.now());
      },
      // 保存場所の対応表に無い run と、対応表を読めない run（SSH 越しに扱うリモートのサーバーの
      // プロジェクトなど）は takt_get_run から読みます。takt_get_run でも読めなければ、保存場所の
      // 読み取りの失敗を返します。
      | Err(failure @ (RunReadFailure::NotListed | RunReadFailure::Unreadable(_) | RunReadFailure::Unsupported(_))) => {
        // 遠隔へ切り替える直前に絶対期限を確かめます。ローカルの段で
        // 尽きていたら、遠隔の作業は始めずにローカルの分類で返します。
        if tokio::time::Instant::now() >= deadline {
          return Err(Status::deadline_exceeded("詳細の取得に時間がかかっています。"));
        }
        let mut source = self.read_source(&target.resolved);
        // 遠隔の段にも同じ絶対期限を渡します。遠隔の段で総期限へ達したら、
        // 段階を区別して固定分類の期限切れを返します（issue #80 A1）。
        let last_log_at = match tokio::time::timeout_at(
          deadline,
          fill_from_takt_get_run(
            &mut response,
            &mut source,
            &target.resolved.cwd,
            &run_slug,
            stored_task.as_ref(),
            failure,
          ),
        )
        .await
        {
          | Ok(result) => result?,
          | Err(_) => return Err(remote_timeout_status()),
        };
        response.log_silent = self.store.is_log_silent_at(last_log_at, self.now());
      },
      | Err(failure) => return Err(run_read_failure_status(failure)),
    }
    // レポートの一覧は公開レジストリを通してから返します。親ディレクトリを含む名前や
    // 予約済みの綴りの名前は別名になり、掃除された run の一覧は空になって旧別名が切れます。
    let candidates: Vec<ReportEntry> = response
      .reports
      .iter()
      .map(|report| ReportEntry { filename: report.filename.clone(), size_bytes: report.size_bytes })
      .collect();
    response.reports = self
      .report_registry
      .publish(target.resolved.project.as_str(), run_slug.as_str(), &target.resolved.host, &candidates)
      .into_iter()
      .map(|report| RunReport { filename: report.filename, size_bytes: report.size_bytes })
      .collect();
    Ok(response)
  }
}

/// 保存場所の集計から run の状態を埋め、最終ログ時刻を返す。
pub(super) fn fill_from_run_log(
  response: &mut GetRunDetailResponse,
  view: &RunLogView,
  task: Option<&TaskEntry>,
) -> Option<DateTime<Utc>> {
  let started_at = view.started_at(task);
  let last_log_at = view.resolve_last_log_at(started_at);
  // タスク本文は表示名の要約上限（512文字）で切らず、伏せだけを掛けて全文を返します。
  response.task_text = view.task_text.as_deref().map(crate::run_log::mask_text).unwrap_or_default();
  response.workflow = view.workflow.as_deref().map(crate::run_log::public_text).unwrap_or_default();
  response.status = run_status(view.status) as i32;
  response.started_at = optional_timestamp(started_at);
  // 現在の step の名前は未確認の主張のため、詳細の公開形には出しません
  // （承認設計101行）。集計側の内部の値は保持します。
  response.current_step = None;
  response.current_iteration = view.current_iteration;
  response.current_step_started_at = optional_timestamp(view.current_step_started_at);
  response.current_step_execution_count = view.current_step_execution_count;
  response.phase = view.phase;
  response.step_logs = view.step_logs().iter().map(step_log).collect();
  response.log_tail = view.log_tail();
  response.reports = run_reports(view.reports());
  response.last_log_at = optional_timestamp(last_log_at);
  last_log_at
}

/// takt_get_run から run を読んで状態を埋め、最終ログ時刻を返す。
///
/// takt_get_run でも読めなければ、run の記録の不在（[`run_record_absent`]）は NOT_FOUND、
/// それ以外は [`remote_failure_status`] の状態を返します。
pub(super) async fn fill_from_takt_get_run(
  response: &mut GetRunDetailResponse,
  source: &mut ReadSource,
  cwd: &std::path::Path,
  run_slug: &RunSlug,
  task: Option<&TaskEntry>,
  failure: RunReadFailure,
) -> Result<Option<DateTime<Utc>>, Status> {
  let remote = match source.read_remote_run_detail(cwd, run_slug).await {
    | Ok(remote) => remote,
    | Err(error) => {
      tracing::warn!(
        local = failure.class(),
        error = error.class(),
        "run 詳細を保存場所からも takt_get_run からも読めませんでした。"
      );
      if run_record_absent(&error, run_slug) {
        return Err(Status::not_found("run の記録が残っていません。"));
      }
      return Err(remote_failure_status(failure, &error));
    },
  };
  let started_at = remote.started_at(task);
  let last_log_at = remote.resolve_last_log_at(started_at);
  response.task_text = remote.task_text.clone();
  response.workflow = remote.workflow.clone().unwrap_or_default();
  response.status = run_status(remote.status) as i32;
  response.started_at = optional_timestamp(started_at);
  // 遠隔の現在の step の名前も未確認の主張のため、詳細の公開形には
  // 出しません（承認設計101行）。
  response.current_step = None;
  response.current_iteration = remote.current_iteration;
  response.current_step_started_at = optional_timestamp(remote.current_step_started_at);
  response.current_step_execution_count = remote.current_step_execution_count;
  response.phase = remote.phase;
  response.step_logs = remote.step_logs.iter().map(|entry| step_log(&PublicStepLog::from_entry(entry))).collect();
  response.log_tail = remote.log_tail();
  response.reports = run_reports(&remote.reports);
  response.instructions = remote.instructions.iter().map(run_instruction).collect();
  response.last_log_at = optional_timestamp(last_log_at);
  Ok(last_log_at)
}

/// GetRunUpdates の追記分を takt_get_run から組み立てる。
///
/// ローカルで本体ログの続きを読めない run のための経路です。ステップの記録から作った行の
/// 末尾を返し、続きの位置は行の集まりから決まる世代で判定します。前回と同じ世代で末尾の
/// 行まで受け取り済みなら、追記分は空で reset しません。セッションログからの活動の印は
/// takt_get_run からは得られないため、印なしで返します。
///
/// takt_get_run でも読めなければ、保存場所の読み取りの失敗 `failure` のステータスを返します。
pub(super) async fn remote_run_updates(
  source: &mut ReadSource,
  cwd: &std::path::Path,
  run_slug: &RunSlug,
  after: Option<LogCursor>,
  failure: RunReadFailure,
  deadline: tokio::time::Instant,
) -> Result<RunUpdates, Status> {
  // 遠隔を始める直前に絶対期限を確かめます。尽きていたら遠隔の作業は
  // 始めずに、ローカルの分類で返します。
  if tokio::time::Instant::now() >= deadline {
    return Err(Status::deadline_exceeded("取得に時間がかかっています。"));
  }
  // 遠隔の段にも、受信時点で固定した同じ絶対期限を渡します。遠隔の段で
  // 総期限へ達したら、固定分類の期限切れを返します（issue #80 A1）。
  let remote = match tokio::time::timeout_at(deadline, source.read_remote_run(cwd, run_slug)).await {
    | Ok(Ok(remote)) => remote,
    | Ok(Err(error)) => {
      tracing::warn!(
        local = failure.class(),
        error = error.class(),
        "run の追記分を保存場所からも takt_get_run からも読めませんでした。"
      );
      return Err(remote_failure_status(failure, &error));
    },
    | Err(_) => return Err(remote_timeout_status()),
  };
  Ok(run_updates_from_remote(&remote, after))
}

/// リモートの run の行と続きの位置から追記分を作る。
fn run_updates_from_remote(remote: &RemoteRun, after: Option<LogCursor>) -> RunUpdates {
  let epoch = lines_epoch(&remote.log_lines());
  let tail = remote.log_tail_lines();
  let received_all = after.is_some_and(|cursor| cursor.epoch == epoch && cursor.sequence >= tail.len() as u64);
  let lines = if received_all {
    Vec::new()
  } else {
    tail.iter().enumerate().map(|(index, text)| LogLine { sequence: index as u64 + 1, text: text.clone() }).collect()
  };
  RunUpdates { epoch, reset: !received_all, lines, activity: SessionActivity::default() }
}

/// JavaScript の Number.MAX_SAFE_INTEGER（2の53乗 - 1）。世代を Web 側で損失なく
/// 扱える上限です。
const JS_MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;

/// 行の集まりから決まる世代。ステップが進んで行が変われば世代も変わります。
/// 世代は proto の i64 で往復し、Web 側では JavaScript の数値として解釈するため、
/// 安全な整数の範囲に収めます。
fn lines_epoch(lines: &[String]) -> u64 {
  let mut hasher = DefaultHasher::new();
  lines.hash(&mut hasher);
  hasher.finish() & JS_MAX_SAFE_INTEGER
}

fn run_reports(reports: &[ReportEntry]) -> Vec<RunReport> {
  reports.iter().map(|report| RunReport { filename: report.filename.clone(), size_bytes: report.size_bytes }).collect()
}

#[cfg(test)]
mod tests {
  use std::time::Duration;

  use proptest::prelude::*;

  use super::*;

  fn run_slug() -> RunSlug {
    RunSlug::try_from("run-1").expect("テストの runSlug は有効です")
  }

  proptest! {
    #![proptest_config(ProptestConfig { cases: 256, ..ProptestConfig::default() })]

    /// 設計の PBT 1：返る時刻は min(work, budget)。work が budget 以下なら仕事の結果、超えれば
    /// DEADLINE_EXCEEDED（上限ちょうどは、内側を先に poll するので結果を返す）。終わらない仕事も
    /// budget で返る。
    #[test]
    fn within_budget_returns_at_the_earlier_of_the_work_and_the_budget(
      budget in 1u64..=120,
      work in prop::option::of(0u64..=180),
    ) {
      let runtime = tokio::runtime::Builder::new_current_thread().enable_time().start_paused(true).build().unwrap();
      runtime.block_on(async move {
        let started = tokio::time::Instant::now();
        let result = within_budget(started + Duration::from_secs(budget), &run_slug(), async move {
          match work {
            | Some(work) => tokio::time::sleep(Duration::from_secs(work)).await,
            | None => std::future::pending::<()>().await,
          }
          Ok::<_, Status>(work)
        })
        .await;
        let elapsed = started.elapsed();
        match work {
          | Some(work) if work <= budget => {
            assert_eq!(result.expect("上限の中の仕事は結果を返します"), Some(work));
            assert_eq!(elapsed, Duration::from_secs(work));
          },
          | _ => {
            let status = result.expect_err("上限を超える仕事は打ち切ります");
            assert_eq!(status.code(), tonic::Code::DeadlineExceeded);
            assert!(status.metadata().get("x-takt-dash-failure").is_none(), "ローカル期限には上流の印を付けない");
            assert!(status.message() == "詳細の取得に時間がかかっています。", "ローカル期限の文面は固定");
            assert!(status.details().is_empty(), "ローカル期限に付加診断を返さない");
            assert_eq!(elapsed, Duration::from_secs(budget));
          },
        }
      });
    }

    /// PBT 3：遠隔での期限切れには upstream-slow、その他の上流失敗には upstream-failed を返す。
    /// ローカル未掲載でも、輸送や解析の失敗を対象の不在にしない。
    #[test]
    fn remote_failure_status_never_turns_a_transport_failure_into_not_found(
      local_kind in 0usize..2,
      remote_kind in 0usize..13,
      seconds in any::<u64>(),
      code in any::<i64>(),
      text in ".{0,16}",
    ) {
      let local = || match local_kind {
        | 0 => RunReadFailure::NotListed,
        | _ => RunReadFailure::Unreadable(text.clone()),
      };
      let remote = match remote_kind {
        | 0 => ToolError::Transport(TransportError::Timeout(seconds)),
        | 1 => ToolError::Transport(TransportError::Io(text.clone())),
        | 2 => ToolError::Transport(TransportError::ProcessExited),
        | 3 => ToolError::Transport(TransportError::Spawn(text.clone())),
        | 4 => ToolError::Transport(TransportError::NotSent(text.clone())),
        | 5 => ToolError::Transport(TransportError::Backoff(seconds)),
        | 6 => ToolError::Transport(TransportError::InvalidJson(text.clone())),
        | 7 => ToolError::Transport(TransportError::Http(text.clone())),
        | 8 => ToolError::Transport(TransportError::Protocol(text.clone())),
        | 9 => ToolError::Transport(TransportError::Rpc { code, message: text.clone() }),
        | 10 => ToolError::Tool(ToolCallError { tool: "takt_get_run".to_owned(), message: text.clone(), refused: true }),
        | 11 => ToolError::Parse(text.clone()),
        | _ => ToolError::Transport(TransportError::NotSentTimeout(seconds)),
      };
      let status = remote_failure_status(local(), &remote);
      let (code, class, summary) = match remote_kind {
        | 0 | 12 => (tonic::Code::DeadlineExceeded, "upstream-slow", "takt-mcp からの取得に時間がかかっています。"),
        | _ => (tonic::Code::Unavailable, "upstream-failed", "takt-mcp から取得できませんでした。"),
      };
      prop_assert_eq!(status.code(), code);
      prop_assert_eq!(status.metadata().get("x-takt-dash-failure").and_then(|v| v.to_str().ok()), Some(class));
      prop_assert_eq!(status.message(), summary);
    }
  }

  fn refusal(tool: &str, message: String, refused: bool) -> ToolError {
    ToolError::Tool(ToolCallError { tool: tool.to_owned(), message, refused })
  }

  /// issue #570：takt_get_run が run の記録の不在を明示した断りだけを不在と見なす。
  #[test]
  fn run_record_absent_accepts_only_explicit_absence_of_the_requested_run() {
    let slug = run_slug();
    let not_found = || format!("Run read failed: Run not found: {}", slug.as_str());
    let missing_worktree = || "Run read failed: Worktree directory does not exist: [path]".to_owned();
    assert!(run_record_absent(&refusal("takt_get_run", not_found(), true), &slug));
    assert!(run_record_absent(&refusal("takt_get_run", missing_worktree(), true), &slug));

    let other_slug = RunSlug::try_from("run-2").expect("テストの runSlug は有効です");
    assert!(!run_record_absent(&refusal("takt_get_run", not_found(), true), &other_slug));
    assert!(!run_record_absent(&refusal("takt_get_run", not_found(), false), &slug));
    assert!(!run_record_absent(&refusal("takt_get_goal", not_found(), true), &slug));
    for message in ["Run read failed: not found", "Run read failed: permission denied", "Run not found: run-1"] {
      assert!(!run_record_absent(&refusal("takt_get_run", message.to_owned(), true), &slug), "{message}");
    }
    let message = not_found();
    for error in [
      ToolError::Transport(TransportError::Timeout(1)),
      ToolError::Transport(TransportError::Rpc { code: -32001, message: message.clone() }),
      ToolError::Transport(TransportError::Http(message.clone())),
      ToolError::Parse(message),
      ToolError::Skipped,
    ] {
      assert!(!run_record_absent(&error, &slug), "{error:?}");
    }
  }
}
