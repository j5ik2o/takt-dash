//! サイクルの前後で観測可能な状態が変わったかを判定する指紋。
//!
//! [`crate::poller::Poller`] が周期ごとに取り直し、内容が同じサイクルを変化として扱わない
//! ようにするために使います。

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};

use crate::{
  config::{ServerMeta, Thresholds},
  domain::{GoalId, ProjectName, ServerHost, ServerId},
  host_load::HostLoadSummary,
  mergeable_pr::StaleMergeablePr,
  model::{ConnectionState, PendingDecisionFilter, PendingDecisionType, ProjectSnapshot, TerminalReads},
  store::{ConfirmedPullRequest, StateStore},
  takt_dash::v1::WorkflowProgressPayload,
};

/// サイクルの前後で観測可能な状態が変わったかを判定するための指紋。
///
/// WatchState
/// は「状態が変わるたび送る」ため、プロジェクトの並び・読み取り成否・状態・同時実行上限・閾値・
/// サーバーの
/// 表示情報に加えて、時刻から導出されるログの無音と判断待ちの滞留の真偽が変わったサイクルだけを
/// 変化とみなします。読めた時刻（last_read_at）は読み取りのたびに進むため、内容が同じサイクルを
/// 変化として扱わないよう指紋から除きます。終端のゴールで補助読み取りに成功したかの記録
/// （`terminal_reads`）も、次の周期で読み直すかを決めるための内部の記録で画面には出ないため、
/// 指紋から除きます。
#[derive(Debug, PartialEq)]
pub(crate) struct StoreSignature {
  thresholds:        Thresholds,
  servers:           BTreeMap<String, ServerMeta>,
  server_hosts:      BTreeMap<String, ServerHost>,
  host_load:         Option<HostLoadSummary>,
  projects:          Vec<ProjectSignature>,
  pending_decisions: Vec<PendingDecisionSignature>,
}

// `WorkflowProgressPayload` は生成型で `Eq` を実装しないため、比較に必要な
// `PartialEq` だけを導出する。
#[derive(Debug, PartialEq)]
struct ProjectSignature {
  name:                    ProjectName,
  concurrency:             i32,
  host:                    crate::domain::ServerHost,
  connection_state:        Option<ConnectionState>,
  snapshot:                Option<ProjectSnapshot>,
  /// run ごとの進行図。`workflow_progress` だけが変わったサイクルも
  /// `WatchState` の購読者へ届くよう指紋に含める（issue #280）。
  workflow_progress:       BTreeMap<String, WorkflowProgressPayload>,
  silent_runs:             Vec<(String, bool)>,
  /// 確認済み PR 状態（`gh` または `takt-mcp`）。snapshot が不変でも PR 状態が変わった
  /// サイクルを `WatchState` へ配信するため指紋に含める（#498）。
  confirmed_pull_requests: BTreeMap<GoalId, ConfirmedPullRequest>,
  /// 滞留中のマージ可能 PR 一覧。時刻経過で閾値を跨いだサイクルを `WatchState` へ配信する（#135）。
  stale_mergeable_prs:     Vec<StaleMergeablePr>,
  // 書き込み先は、サーバーの「書き込み専用」の印を決める。書き込み先だけが変わる
  // 設定変更でも画面の表示が変わるため、指紋に含める。
  write_server_id:         ServerId,
  /// 永続化スナップショットの復元表示中か。スナップショット内容が同一でも「復元 → 最新」の
  /// 切り替わりを `WatchState` へ即座に配信するため指紋に含める（issue #181）。
  restored_from_cache:     bool,
}

#[derive(Debug, PartialEq, Eq)]
struct PendingDecisionSignature {
  decision_type: PendingDecisionType,
  project:       ProjectName,
  goal_id:       Option<GoalId>,
  stale:         bool,
}

impl StoreSignature {
  pub(crate) fn capture(store: &StateStore, now: DateTime<Utc>) -> Self {
    let projects = store
      .project_views()
      .into_iter()
      .map(|view| {
        let silent_runs = view.runs.iter().map(|run| (run.run_slug.clone(), store.is_log_silent(run, now))).collect();
        let workflow_progress = store.workflow_progress_by_run(view.server_id.as_str(), view.name.as_str());
        let confirmed_pull_requests = store
          .terminations(view.name.as_str())
          .map(|records| {
            records.into_iter().filter_map(|(goal_id, record)| record.pull_request.map(|pr| (goal_id, pr))).collect()
          })
          .unwrap_or_default();
        let stale_mergeable_prs = store.stale_mergeable_prs_for_project(view.name.as_str(), now);
        ProjectSignature {
          name: view.name,
          concurrency: view.concurrency,
          host: view.host,
          connection_state: view.connection_state,
          snapshot: view
            .snapshot
            .map(|snapshot| ProjectSnapshot { terminal_reads: TerminalReads::default(), ..snapshot }),
          workflow_progress,
          silent_runs,
          confirmed_pull_requests,
          stale_mergeable_prs,
          write_server_id: view.write_server_id,
          restored_from_cache: view.restored_saved_at.is_some(),
        }
      })
      .collect();
    let pending_decisions = store
      .pending_decisions(now, PendingDecisionFilter::All)
      .into_iter()
      .map(|decision| PendingDecisionSignature {
        decision_type: decision.decision_type,
        project:       decision.project,
        goal_id:       decision.goal_id,
        stale:         decision.stale,
      })
      .collect();
    StoreSignature {
      thresholds: store.thresholds(),
      servers: store.servers(),
      server_hosts: store.server_hosts(),
      host_load: store.host_load().as_ref().map(crate::host_load::HostLoadSample::summary),
      projects,
      pending_decisions,
    }
  }
}
