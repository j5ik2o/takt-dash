//! マージ待ちゴールの PR 状態の確かめと、閉じたゴールの自動終了。
//!
//! 親モジュール（[`super::Poller`]）の `impl` の一部です。表示補正のための
//! PR 状態の確認（[`Poller::refresh_pull_request_states`]）と、その確認結果に
//! 基づく manager への終了依頼を担います。
//! ログの target は、解析器が `takt_dash_backend::poller`
//! を見るため、移動後も親モジュール名に固定します。

use super::*;

impl Poller {
  /// マージ待ちゴールの PR 状態を確認し、判断待ちの表示補正の記録へ反映する。
  ///
  /// 対象は、人のマージ待ちの条件を満たし、PR 番号を持つゴールです。自動終了の対象である
  /// 中止済みゴールに限りません。確認できた状態だけを記録し、確認できない場合は記録を
  /// 変えません（誤って隠しません）。終了依頼は行いません。依頼済みのゴールは、状態が
  /// 変わっても表示へ影響しないため確認を省きます。この確認は、採用した snapshot への
  /// 出来事の検出より前に行います。今回の確認結果が、出来事の検出と判断待ちの投影の
  /// 両方へ同じ周期で効くためです。
  pub(super) async fn refresh_pull_request_states(
    &mut self,
    project: &Project,
    snapshot: &ProjectSnapshot,
    prev: Option<&ProjectSnapshot>,
    verified: &mut BTreeMap<GoalId, (PullRequestNumber, PullRequestState)>,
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
      // gh の確かめを間引く（#40 の設計 1）：新しくマージ待ちになったゴール、
      // goal.json の鍵が変わったゴール、前の確かめから読み取り間隔以上たった
      // ゴールだけを確かめ、ほかは前回の記録を使います。
      // 人のマージ待ちに新しく入った・戻ったゴールを「新しくマージ待ち」とします。
      // 前の周期に仕上げタスクが走っていて人のマージ待ちでなかったゴールは、status が
      // awaiting_merge のままでも、人のマージ待ちに戻った周期に確かめ直します。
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
      let probe_key = (project.name.clone(), goal.goal_id.clone());
      let due = match self.gh_last_probe.get(&probe_key) {
        | Some(last) => self.cycle_instant.saturating_duration_since(*last) >= self.config_interval,
        | None => true,
      };
      if !newly_waiting && !key_changed && !due {
        continue;
      }
      self.gh_last_probe.insert(probe_key, self.cycle_instant);
      let probe = probe_pull_request_with(&self.gh_program, &project.cwd, pull_request).await;
      if let PullRequestProbe::Confirmed(state) = probe {
        // 共有のストアへは書かず、周期の手元（verified）にだけ持ちます。ストアへの
        // 反映は、snapshot を採用するときに 1 回で行います。
        verified.insert(goal.goal_id.clone(), (pull_request, state));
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
    verified_pr: &BTreeMap<String, BTreeMap<GoalId, (PullRequestNumber, PullRequestState)>>,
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
      // Remote / Unknown ではローカルの cwd で gh を起動しない。対象リポジトリを
      // 根拠付きで特定できないため確認不能とし、自動終了依頼を出さない。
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
      for goal in &snapshot.goals {
        if goal.pull_request_number.is_none() {
          continue;
        }
        if !self.is_auto_termination_candidate(project, goal, &merge_tasks) {
          continue;
        }
        let verified = verified_pr.get(&project.name).and_then(|by_goal| by_goal.get(&goal.goal_id)).copied();
        self.terminate_goal_if_closed(project, &manager_server, &manager, goal, *adopted_sequence, verified).await;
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
    verified: Option<(PullRequestNumber, PullRequestState)>,
  ) {
    let Some(pull_request) = goal.pull_request_number else {
      return;
    };
    let write_gate = self.registry.write_gate(&project.write_server, &project.name);
    let _write_gate = write_gate.lock().await;
    if self.registry.write_sequence(&project.write_server, &project.name) != adopted_sequence {
      tracing::info!(target: "takt_dash_backend::poller",
        project = %project.name,
        goal_id = %goal.goal_id,
        "読み取りの採用後に書き込みがあったため、このサイクルの終了依頼を見送ります。"
      );
      return;
    }
    // 終了は、この周期に gh で確かめた同じ PR 番号の状態だけで出します。この周期の
    // 表示補正（refresh_pull_request_states）が確かめた状態があればそれを使い、
    // 無ければ依頼の直前に gh で確かめ直します。前の周期の記録だけでは出しません
    // （Unknown・間引き・PR 番号の違いでは出さない）。
    let confirmed = match verified {
      | Some((number, state)) => {
        if number != pull_request || !state.is_closed() {
          return;
        }
        state
      },
      | None => {
        let probe = probe_pull_request_with(&self.gh_program, &project.cwd, pull_request).await;
        match probe {
          | PullRequestProbe::Confirmed(state) => {
            self.store.record_pull_request(&project.name, goal.goal_id.clone(), Some(state));
            if !state.is_closed() {
              return;
            }
            state
          },
          | PullRequestProbe::Unknown => return,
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
  }
}
