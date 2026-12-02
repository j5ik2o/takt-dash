//! マージ待ちゴールの PR 状態の確かめと、閉じたゴールの自動終了。
//!
//! 親モジュール（[`super::Poller`]）の `impl` の一部です。表示補正のための
//! PR 状態の確認（[`Poller::refresh_pull_request_states`]）と、その確認結果に
//! 基づく manager への終了依頼を担います。
//! ログの target は、解析器が `takt_dash_backend::poller`
//! を見るため、移動後も親モジュール名に固定します。

use super::*;
use crate::store::{ConfirmedPullRequest, GoalTermination};

/// 同一周期で確認した PR 状態の取得元。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PullRequestStateSource {
  /// Local の `gh pr view` による直接確認（表示補正・自動終了の根拠になる）。
  Gh,
  /// `takt-mcp` の `pullRequest.state` による確認（公開契約・表示補正に利用。上流鮮度契約が
  /// 未固定の間は自動終了の書き込み根拠には使わない）。
  Mcp,
}

/// 同一周期に確認した PR 番号・状態・確認元の組。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct VerifiedPullRequest {
  pub(super) number: PullRequestNumber,
  pub(super) state:  PullRequestState,
  pub(super) source: PullRequestStateSource,
}

/// 共有ストアの自動終了記録に、この周期で確認した PR 状態を重ね合わせる。
pub(super) fn overlay_terminations(
  mut base: Option<BTreeMap<GoalId, GoalTermination>>,
  verified: Option<&BTreeMap<GoalId, VerifiedPullRequest>>,
) -> Option<BTreeMap<GoalId, GoalTermination>> {
  if let Some(verified) = verified {
    for (goal_id, entry) in verified {
      base.get_or_insert_with(BTreeMap::new).entry(goal_id.clone()).or_default().pull_request =
        Some(ConfirmedPullRequest { number: entry.number, state: entry.state });
    }
  }
  base
}

impl Poller {
  /// マージ待ちゴールの PR 状態を確認し、判断待ちの表示補正の記録へ反映する。
  ///
  /// 対象は、人のマージ待ちの条件を満たし、PR 番号を持つゴールです。自動終了の対象である
  /// 中止済みゴールに限りません。確認できた状態だけを記録し、確認できない場合は記録を
  /// 変えません（誤って隠しません）。終了依頼は行いません。依頼済みのゴールは、状態が
  /// 変わっても表示へ影響しないため確認を省きます。Local は `gh` を優先し未確認・間引き時は
  /// `takt-mcp` の `pullRequest.state` で補完します。Remote / Unknown はローカル `gh` を一切
  /// 起動せず、`takt-mcp` の `pullRequest.state` のみを取り込みます。
  pub(super) async fn refresh_pull_request_states(
    &mut self,
    project: &Project,
    local: bool,
    snapshot: &ProjectSnapshot,
    prev: Option<&ProjectSnapshot>,
    verified: &mut BTreeMap<GoalId, VerifiedPullRequest>,
  ) {
    let merge_tasks: Vec<&TaskEntry> = snapshot.tasks.iter().filter(|task| task.merge_task).collect();
    for goal in &snapshot.goals {
      if goal.status != GoalStatus::AwaitingMerge {
        continue;
      }
      let Some(pull_request) = goal.pull_request_number else {
        continue;
      };
      if !is_human_merge_wait(goal.status, &goal.goal_id, &merge_tasks) {
        continue;
      }
      let already_requested = self
        .store
        .termination(&project.name, &goal.goal_id)
        .is_some_and(|record| record.finish_request == FinishRequest::Requested);
      if already_requested {
        continue;
      }
      if !local {
        if let Some(state) = goal.pull_request_state {
          verified.insert(goal.goal_id.clone(), VerifiedPullRequest {
            number: pull_request,
            state,
            source: PullRequestStateSource::Mcp,
          });
        }
        continue;
      }
      // gh の確かめを間引く（#40 の設計 1）：新しくマージ待ちになったゴール、
      // goal.json の鍵が変わったゴール、PR 番号が替わったゴール（#488）、前の確かめから
      // 読み取り間隔以上たったゴールだけを確かめ、ほかは MCP 値があれば補完します。
      let prev_merge_tasks: Vec<&TaskEntry> =
        prev.map(|previous| previous.tasks.iter().filter(|task| task.merge_task).collect()).unwrap_or_default();
      let newly_waiting = !prev.is_some_and(|previous| {
        previous.goals.iter().any(|entry| {
          entry.goal_id == goal.goal_id && is_human_merge_wait(entry.status, &entry.goal_id, &prev_merge_tasks)
        })
      });
      let key_changed = match (
        prev.and_then(|previous| previous.terminal_reads.goals_key.as_ref()),
        snapshot.terminal_reads.goals_key.as_ref(),
      ) {
        | (Some(before), Some(after)) => {
          before.keys.get(goal.goal_id.as_str()) != after.keys.get(goal.goal_id.as_str())
        },
        | _ => false,
      };
      let probe_key = (project.name.clone(), goal.goal_id.clone(), pull_request);
      let due = match self.gh_last_probe.get(&probe_key) {
        | Some(last) => self.cycle_instant.saturating_duration_since(*last) >= self.config_interval,
        | None => true,
      };
      if !newly_waiting && !key_changed && !due {
        if let Some(state) = goal.pull_request_state {
          verified.insert(goal.goal_id.clone(), VerifiedPullRequest {
            number: pull_request,
            state,
            source: PullRequestStateSource::Mcp,
          });
        }
        continue;
      }
      self.gh_last_probe.insert(probe_key, self.cycle_instant);
      let probe = probe_pull_request_with(&self.gh_program, &project.cwd, pull_request).await;
      match probe {
        | PullRequestProbe::Confirmed(state) => {
          verified.insert(goal.goal_id.clone(), VerifiedPullRequest {
            number: pull_request,
            state,
            source: PullRequestStateSource::Gh,
          });
        },
        | PullRequestProbe::Unknown => {
          if let Some(state) = goal.pull_request_state {
            verified.insert(goal.goal_id.clone(), VerifiedPullRequest {
              number: pull_request,
              state,
              source: PullRequestStateSource::Mcp,
            });
          }
        },
      }
    }
  }

  /// 中止済みのマージ待ちゴールへ、manager 経由の終了依頼を投函する。
  ///
  /// 対象は、PR が閉じていると確認済みで、まだ依頼していない（または前回の依頼が失敗した）
  /// ゴールに限ります。依頼は、このサイクルで読み取りを採用したプロジェクトについてだけ
  /// 行います。設定 `autoTerminateClosedGoals` が false の場合と、manager 用エントリが
  /// 未設定の場合は依頼を行いません。表示補正は [`Poller::refresh_pull_request_states`] が
  /// 設定に依存せず担います。
  pub(super) async fn auto_terminate_closed_goals(
    &mut self,
    config: &Config,
    adopted_sequences: &BTreeMap<String, u64>,
    verified_pr: &BTreeMap<String, BTreeMap<GoalId, VerifiedPullRequest>>,
  ) {
    if !config.auto_terminate_closed_goals {
      return;
    }
    let Some(manager_server) = config.manager_server.clone() else {
      return;
    };
    let Some(McpServer::Stdio(manager)) = config.servers.get(&manager_server) else {
      return;
    };
    let manager = manager.clone();
    for project in &config.projects {
      // Remote / Unknown ではローカルの cwd で gh を起動しない。また上流 takt-mcp の
      // pullRequest.state 鮮度契約が未固定の間は、自動終了の書き込み発火をフェイルクローズで
      // 保留します（#498 設計 §2 / §4.2）。
      if !config.host_for_project(project).is_local() {
        continue;
      }
      let Some(adopted_sequence) = adopted_sequences.get(&project.name) else {
        continue;
      };
      let Some(snapshot) = self.previous.get(&project.name).cloned() else {
        continue;
      };
      let merge_tasks: Vec<&TaskEntry> = snapshot.tasks.iter().filter(|task| task.merge_task).collect();
      let mut finish_requested = false;
      for goal in &snapshot.goals {
        if goal.pull_request_number.is_none() {
          continue;
        }
        if !self.is_auto_termination_candidate(project, goal, &merge_tasks) {
          continue;
        }
        let verified = verified_pr.get(&project.name).and_then(|by_goal| by_goal.get(&goal.goal_id)).copied();
        if self.terminate_goal_if_closed(project, &manager_server, &manager, goal, *adopted_sequence, verified).await {
          finish_requested = true;
        }
      }
      if finish_requested {
        if let Some(last_read_at) = self.store.slot(&project.name).and_then(|slot| slot.last_read_at) {
          self.persist_project_snapshot(config, project, &snapshot, last_read_at);
        }
      }
    }
  }

  /// 自動終了の対象条件（awaiting_merge・aborted・人のマージ待ち・未依頼）を満たすか。
  fn is_auto_termination_candidate(&self, project: &Project, goal: &GoalEntry, merge_tasks: &[&TaskEntry]) -> bool {
    if goal.status != GoalStatus::AwaitingMerge || goal.execution_status != ExecutionStatus::Aborted {
      return false;
    }
    if !is_human_merge_wait(goal.status, &goal.goal_id, merge_tasks) {
      return false;
    }
    match self.store.termination(&project.name, &goal.goal_id) {
      // 依頼済み（Requested）は再投函しません。失敗（Failed）はこのサイクルでは再試行せず、
      // 次の読み取りサイクルで再評価します。表示は PR の確認状態で決まります。
      | Some(record) => {
        record.finish_request == FinishRequest::NotRequested
          || matches!(record.finish_request, FinishRequest::Failed(_))
      },
      | None => true,
    }
  }

  /// 1ゴールの終了依頼を、書き込みとの競合を避けて投函する。
  ///
  /// 書き込みゲートを保持し、読み取りの採用時点の書き込み通し番号が変わっていないことを
  /// 確かめます。変わっている場合は、マージ承認などの書き込みが割り込んだ可能性があるため、
  /// このサイクルでは依頼せず、次のサイクルの読み取りで再評価します。PR の状態も依頼の
  /// 直前に確認し直し、閉じていると再確認できた場合だけ、manager 用エントリへ
  /// `takt_finish_goal` を1回投函します。manager のクライアントは manager 用エントリの
  /// ID で登録します。読み取り先の ID で登録すると、manager 用エントリを設定から外しても
  /// 子プロセスが残り続けます。
  async fn terminate_goal_if_closed(
    &mut self,
    project: &Project,
    manager_server: &str,
    manager: &crate::config::StdioMcpServer,
    goal: &GoalEntry,
    adopted_sequence: u64,
    verified: Option<VerifiedPullRequest>,
  ) -> bool {
    let Some(pull_request) = goal.pull_request_number else {
      return false;
    };
    let write_gate = self.registry.write_gate(&project.write_server, &project.name);
    let _write_gate = write_gate.lock().await;
    if self.registry.write_sequence(&project.write_server, &project.name) != adopted_sequence {
      tracing::info!(target: "takt_dash_backend::poller",
        project = %project.name,
        goal_id = %goal.goal_id,
        "読み取りの採用後に書き込みがあったため、このサイクルの終了依頼を見送ります。"
      );
      return false;
    }
    // 終了は、この周期に gh で直接確かめた同じ PR 番号の状態だけで出します。
    // MCP 由来のみ（PullRequestStateSource::Mcp）では上流鮮度契約が未固定のため
    // 自動終了の発火根拠とせず、依頼の直前に gh で直接確かめ直します。
    let confirmed = match verified {
      | Some(VerifiedPullRequest { number, state, source: PullRequestStateSource::Gh }) => {
        if number != pull_request || !state.is_closed() {
          return false;
        }
        state
      },
      | Some(VerifiedPullRequest { source: PullRequestStateSource::Mcp, .. }) | None => {
        let probe = probe_pull_request_with(&self.gh_program, &project.cwd, pull_request).await;
        match probe {
          | PullRequestProbe::Confirmed(state) => {
            self.store.record_pull_request(
              &project.name,
              goal.goal_id.clone(),
              Some(ConfirmedPullRequest { number: pull_request, state }),
            );
            if !state.is_closed() {
              return false;
            }
            state
          },
          | PullRequestProbe::Unknown => return false,
        }
      },
    };
    // 終了の理由は、確認したプルリクエストの状態を含む文にします（takt_finish_goal の必須入力）。
    let reason = format!(
      "プルリクエスト #{pull_request} の状態は gh の確認で {confirmed} でした。ゴールは中止済みでマージ待ちのまま残っているため、自動終了を依頼します。"
    );
    let handle = self
      .registry
      .client(manager_server, &project.name, crate::mcp::Lane::Manager, || client_config(manager, &project.cwd));
    let finish_request = {
      let mut client = handle.0.lock().await;
      request_finish_goal(&mut client, &project.cwd, &goal.goal_id, &reason).await
    };
    let requested = finish_request.is_ok();
    let record = match finish_request {
      | Ok(()) => FinishRequest::Requested,
      | Err(reason) => {
        tracing::warn!(target: "takt_dash_backend::poller",
          project = %project.name,
          goal_id = %goal.goal_id,
          reason = %reason,
          "終了依頼 (takt_finish_goal) に失敗しました。プルリクエストが閉じているためゴールは判断待ちに出しません。依頼は次の読み取りサイクルで再試行します。"
        );
        FinishRequest::Failed(reason)
      },
    };
    self.store.record_finish_request(&project.name, goal.goal_id.clone(), record);
    requested
  }

  /// Local プロジェクトの開いている PR を `gh api graphql`
  /// で直列照会し、マージ可能滞留状態を更新する。
  ///
  /// 書き込みゲート（`write_gate`）の外側で呼び出します。Remote / Unknown プロジェクトでは
  /// ローカル `gh` を一切起動しません（#281 / #498 / #135）。
  pub(super) async fn probe_mergeable_prs(&mut self, config: &Config, observed_now: impl Fn() -> DateTime<Utc>) {
    let check_now = observed_now();
    if self.pr_readiness_backoff_until.is_some_and(|until| check_now < until) {
      self.store.evict_expired_mergeable_prs(check_now);
      return;
    }
    self.pr_readiness_backoff_until = None;
    let local_count = config.projects.iter().filter(|project| config.host_for_project(project).is_local()).count();
    let interval = self
      .pr_readiness_interval_override
      .unwrap_or_else(|| crate::mergeable_pr::effective_probe_interval(self.config_interval, local_count));
    for project in &config.projects {
      if !config.host_for_project(project).is_local() {
        continue;
      }
      let due = match self.pr_readiness_last_probe.get(&project.name) {
        | Some(last) => self.cycle_instant.saturating_duration_since(*last) >= interval,
        | None => true,
      };
      if !due {
        continue;
      }
      self.pr_readiness_last_probe.insert(project.name.clone(), self.cycle_instant);
      match crate::mergeable_pr::probe_open_pull_requests_with(&self.gh_program, &project.cwd).await {
        | Ok(result) => {
          let observed_at = observed_now();
          self.store.record_mergeable_pr_probe_success(&project.name, &result.prs, observed_at);
          if let Some(until) =
            result.rate_limit.as_ref().and_then(|rl| crate::mergeable_pr::compute_backoff_until(rl, observed_at))
          {
            self.pr_readiness_backoff_until = Some(until);
            break;
          }
        },
        | Err(failure) => {
          let observed_at = observed_now();
          self.store.record_mergeable_pr_probe_failure(&project.name);
          if let Some(until) =
            failure.rate_limit.as_ref().and_then(|rl| crate::mergeable_pr::compute_backoff_until(rl, observed_at))
          {
            self.pr_readiness_backoff_until = Some(until);
            break;
          }
        },
      }
    }
  }
}
