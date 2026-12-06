//! 状態ストア・activity・会話の読み取り結果から、proto のメッセージ型を組み立てる。
//!
//! 状態ストアと activity の読み取りと、proto のメッセージへの写像をまとめます。`assemble_state_for`
//! は DashboardState を組み立て、unary ハンドラの GetOverview・GetProjects・GetPendingDecisions・
//! GetActivity・WatchState が共有します。`conversation_response` は会話のページを GetConversation
//! の応答へ写します。

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};

use super::{
  mapping::{
    activity_kind, connection_state, conversation_speaker, execution_status, goal_status, host_load, inquiry_kind,
    optional_timestamp, pending_decision_type, pull_request_state, task_status, timestamp,
  },
  v1::{
    self, ActivityEvent, DashboardState, GetConversationResponse, PendingDecision, Project, Run, Server,
    TaskStatusCounts,
  },
};
use crate::{
  activity::ActivityStore,
  conversation::ConversationPage,
  domain::{PullRequestNumber, PullRequestState, RegistrationRevision, ServerHost, TaskCount},
  host_load::HostLoadSample,
  model::{self, TaskEntry},
  store::{resolve_pull_request_state, StateStore},
};

/// 表示サーバー ID が backend と同一のローカルホストに該当するかを 2
/// 段フェイルクローズ規則で判定する（issue #192）。
///
/// 1. `server_hosts.get(server_id)` が `Local` なら真、`Remote(_)` なら偽（最優先）。
/// 2. `Unknown` / 未登録の場合で、`write_only`（読み取りプロジェクトが空かつ `write_server_id ==
///    server_id` のプロジェクトが 1 件以上ある）のとき、その全プロジェクトの読み取り所属が `Local`
///    の場合のみ真。
/// 3. それ以外はすべて偽（リモートや未宣言サーバーへローカル負荷を誤紐付けしない）。
pub(crate) fn is_local_display_server(
  server_id: &str,
  server_hosts: &BTreeMap<String, ServerHost>,
  views: &[model::ProjectView],
) -> bool {
  match server_hosts.get(server_id) {
    | Some(ServerHost::Local) => return true,
    | Some(ServerHost::Remote(_)) => return false,
    | Some(ServerHost::Unknown) | None => {},
  }
  let has_read_projects = views.iter().any(|view| view.server_id.as_str() == server_id);
  if has_read_projects {
    return false;
  }
  let write_projects: Vec<&model::ProjectView> =
    views.iter().filter(|view| view.write_server_id.as_str() == server_id).collect();
  !write_projects.is_empty() && write_projects.iter().all(|view| view.host.is_local())
}

/// サーバーの接続状態と読めた時刻を、そのサーバーのプロジェクト群から組み立てる。
fn assemble_servers(
  servers: &BTreeMap<String, crate::config::ServerMeta>,
  server_hosts: &BTreeMap<String, ServerHost>,
  local_host_load: Option<&HostLoadSample>,
  views: &[model::ProjectView],
) -> Vec<Server> {
  servers
    .iter()
    .map(|(server_id, meta)| {
      let server_projects: Vec<&model::ProjectView> =
        views.iter().filter(|view| view.server_id.as_str() == server_id).collect();
      let connected = server_projects.iter().any(|view| view.connected);
      let last_read_at = server_projects.iter().filter_map(|view| view.last_read_at).max();
      // 書き込み専用は、読み取りプロジェクトを持たず、書き込み先として使われている
      // サーバーである。読み取りの応答を期待されていないため、frontend はこの印を
      // 見て「応答なし」と表示しない。読み取りも書き込みも担わない登録は対象外であり、
      // 従来どおり応答なしとして扱う。
      let write_only =
        server_projects.is_empty() && views.iter().any(|view| view.write_server_id.as_str() == server_id);
      let load =
        if is_local_display_server(server_id, server_hosts, views) { local_host_load.map(host_load) } else { None };
      Server {
        server_id: server_id.clone(),
        name: meta.name.clone(),
        kind: meta.kind.clone(),
        connected,
        last_read_at: optional_timestamp(last_read_at),
        write_only,
        host_load: load,
        verify_label: None,
      }
    })
    .collect()
}

/// プロジェクトの一覧を、直近24時間の完了タスクの件数つきで組み立てる。
fn assemble_projects(views: &[model::ProjectView], activity: &ActivityStore, now: DateTime<Utc>) -> Vec<Project> {
  let since = now - chrono::Duration::hours(24);
  views
    .iter()
    .map(|view| {
      let completed_tasks_24h =
        activity.completed_tasks_since(view.name.as_str(), since).map(TaskCount::get).unwrap_or_default();
      Project {
        name: view.name.as_str().to_owned(),
        about: view.about.clone(),
        server_id: view.server_id.as_str().to_owned(),
        concurrency: view.concurrency,
        concurrency_unknown: Some(view.concurrency <= 0),
        file_host: Some(view.host.generation_key()),
        completed_tasks_24h,
        connected: view.connected,
        last_read_at: optional_timestamp(view.last_read_at),
        connection_state: connection_state(view.connection_state) as i32,
        restored_from_cache: Some(view.restored_saved_at.is_some()),
        persisted_at: optional_timestamp(view.restored_saved_at),
      }
    })
    .collect()
}

/// ゴールの一覧を、タスクの件数と仕上げタスクの最後の状態つきで組み立てる。
pub(super) fn assemble_goals(store: &StateStore, views: &[model::ProjectView]) -> Vec<v1::Goal> {
  let mut goals = Vec::new();
  for view in views {
    let terminations = store.terminations(view.name.as_str());
    let merge_tasks: Vec<&TaskEntry> = view.tasks.iter().filter(|task| task.merge_task).collect();
    for goal in &view.goals {
      let goal_tasks: Vec<&TaskEntry> =
        view.tasks.iter().filter(|task| task.goal_id.as_ref() == Some(&goal.goal_id)).collect();
      let merge_task_last = merge_tasks
        .iter()
        .rev()
        .find(|task| task.goal_id.as_ref() == Some(&goal.goal_id))
        .map(|task| task_status(task.status) as i32);
      let resolved_pr_state =
        resolve_pull_request_state(goal, terminations.as_ref().and_then(|records| records.get(&goal.goal_id)));
      goals.push(v1::Goal {
        goal_id: goal.goal_id.as_str().to_owned(),
        server_id: view.server_id.as_str().to_owned(),
        project: view.name.as_str().to_owned(),
        name: goal.objective.text.clone(),
        name_truncated: goal.objective.truncated,
        status: goal_status(goal.status) as i32,
        execution_status: execution_status(goal.execution_status) as i32,
        task_counts: Some(task_status_counts(&goal_tasks)),
        paused_reason: goal.paused_reason.clone(),
        pull_request: pull_request(
          goal.pull_request_number.map(PullRequestNumber::get),
          goal.pull_request_url.as_deref(),
          resolved_pr_state,
        ),
        awaiting_merge_at: optional_timestamp(goal.awaiting_merge_at),
        merge_task_last,
      });
    }
  }
  goals
}

fn task_status_counts(tasks: &[&TaskEntry]) -> TaskStatusCounts {
  // 状態ごとの件数も `TaskCount` を通し、`i32` の上限を超える件数は proto の表現に合わせて
  // 飽和させます。実運用の件数は上限に届きませんが、集計の型を迂回しません。
  let count = |status: model::TaskStatus| {
    let total = tasks.iter().filter(|task| task.status == status).count();
    let total = i64::try_from(total).unwrap_or(i64::MAX);
    TaskCount::try_from(total).map(TaskCount::get).unwrap_or(i32::MAX)
  };
  TaskStatusCounts {
    pending:   count(model::TaskStatus::Pending),
    running:   count(model::TaskStatus::Running),
    completed: count(model::TaskStatus::Completed),
    failed:    count(model::TaskStatus::Failed),
    exceeded:  count(model::TaskStatus::Exceeded),
    pr_failed: count(model::TaskStatus::PrFailed),
  }
}

fn pull_request(number: Option<i64>, url: Option<&str>, state: Option<PullRequestState>) -> Option<v1::PullRequest> {
  match (number, url) {
    | (Some(number), Some(url)) => {
      Some(v1::PullRequest { number, url: url.to_owned(), state: pull_request_state(state) as i32 })
    },
    | _ => None,
  }
}

/// 判断待ちの一覧を、状態ストアの投影（未回答の問い合わせ・人のマージ待ち・
/// ゴール登録の承認待ち）から組み立てる。
fn assemble_pending_decisions(store: &StateStore, now: DateTime<Utc>) -> Vec<PendingDecision> {
  store
    .pending_decisions(now, model::PendingDecisionFilter::All)
    .into_iter()
    .map(|decision| PendingDecision {
      r#type:          pending_decision_type(decision.decision_type) as i32,
      server_id:       decision.server_id.as_str().to_owned(),
      project:         decision.project.as_str().to_owned(),
      goal_id:         decision.goal_id.map(|goal_id| goal_id.as_str().to_owned()),
      inquiry_kind:    inquiry_kind(decision.inquiry_kind) as i32,
      created_at:      Some(timestamp(decision.created_at)),
      body:            decision.body.text,
      body_truncated:  decision.body.truncated,
      options:         decision.options,
      pull_request:    pull_request(
        decision.pull_request_number.map(PullRequestNumber::get),
        decision.pull_request_url.as_deref(),
        decision.pull_request_state,
      ),
      stale:           decision.stale,
      inquiry_id:      decision
        .inquiry_id
        .as_ref()
        .map(|inquiry_id| inquiry_id.as_str().to_owned())
        .unwrap_or_default(),
      revision:        decision.revision.map(RegistrationRevision::get),
      merge_task_last: decision.merge_task_last.map(|status| task_status(status) as i32),
    })
    .collect()
}

pub(super) fn activity_event(event: model::ActivityEvent) -> ActivityEvent {
  ActivityEvent {
    occurred_at: Some(timestamp(event.occurred_at)),
    server_id:   event.server_id,
    project:     event.project,
    kind:        activity_kind(event.kind) as i32,
    body:        event.body,
    run_slug:    event.run_slug.map(|run_slug| run_slug.as_str().to_owned()),
  }
}

/// 会話のページを proto の応答へ写す。
pub(super) fn conversation_response(page: ConversationPage) -> GetConversationResponse {
  GetConversationResponse {
    project:            page.project.as_str().to_owned(),
    session_id:         page.session_id,
    provider:           page.provider,
    messages:           page
      .messages
      .into_iter()
      .map(|message| v1::ConversationMessage {
        seq:         message.seq,
        occurred_at: Some(timestamp(message.occurred_at)),
        speaker:     conversation_speaker(message.speaker) as i32,
        text:        message.text,
        notice:      message.notice,
        detail:      message
          .detail
          .map(|detail| v1::ConversationDetail { question: detail.question, source_json: detail.source_json }),
      })
      .collect(),
    next_after_seq:     page.next_after_seq,
    has_more:           page.has_more,
    skipped:            page
      .skipped
      .into_iter()
      .map(|summary| v1::ConversationSkipped {
        reason: summary.reason,
        count:  i32::try_from(summary.count).unwrap_or(i32::MAX),
      })
      .collect(),
    unavailable_reason: page.unavailable_reason,
  }
}

fn assemble_stale_mergeable_prs(store: &StateStore, now: DateTime<Utc>) -> Vec<v1::StaleMergeablePullRequest> {
  store
    .stale_mergeable_prs(now)
    .into_iter()
    .map(|pr| v1::StaleMergeablePullRequest {
      server_id:       pr.server_id,
      project:         pr.project,
      number:          pr.number.get(),
      url:             pr.url,
      title:           pr.title,
      goal_id:         pr.goal_id.map(|id| id.as_str().to_owned()),
      mergeable_since: Some(timestamp(pr.mergeable_since)),
    })
    .collect()
}

/// サーバーの表示情報と閾値は呼び出しのたびに状態ストアから読むため、稼働中の設定変更が
/// 次の組み立て（WatchState の変化通知後の再組み立てを含む）へ反映されます。
pub(super) fn assemble_state_for(
  store: &StateStore,
  activity: &ActivityStore,
  now: DateTime<Utc>,
  assemble_runs: impl Fn(&[model::ProjectView], &StateStore, DateTime<Utc>) -> Vec<Run>,
) -> DashboardState {
  let views = store.project_views();
  let servers = store.servers();
  let server_hosts = store.server_hosts();
  let local_host_load = store.host_load();
  let thresholds = store.thresholds();
  DashboardState {
    read_at: optional_timestamp(views.iter().filter_map(|view| view.last_read_at).max()),
    servers: assemble_servers(&servers, &server_hosts, local_host_load.as_ref(), &views),
    projects: assemble_projects(&views, activity, now),
    goals: assemble_goals(store, &views),
    runs: assemble_runs(&views, store, now),
    pending_decisions: assemble_pending_decisions(store, now),
    thresholds: Some(v1::AnomalyThresholds {
      pending_decision_stale_minutes: thresholds.pending_decision_stale_minutes.get(),
      run_log_silent_minutes:         thresholds.run_log_silent_minutes.get(),
      mergeable_pr_stale_minutes:     Some(thresholds.mergeable_pr_stale_minutes.get()),
    }),
    build_info: Some(crate::build_info::current()),
    applied_refresh_interval_ms: 0,
    stale_mergeable_prs: assemble_stale_mergeable_prs(store, now),
  }
}

#[cfg(test)]
#[path = "host_load_tests.rs"]
mod host_load_tests;
