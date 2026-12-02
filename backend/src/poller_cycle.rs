//! 定期読み取りの1周期：2段の読みの段取りと、周期の行の集計。
//!
//! 親モジュール（[`super::Poller`]）の `impl` の一部です。周期の開始から、
//! プロジェクトごとの読み取りの回収、出来事の記録、周期の行の出力までを担います。
//! ログの target は、解析器が `takt_dash_backend::poller`
//! を見るため、移動後も親モジュール名に固定します。

use super::*;

/// 周期の行へ出す段ごとの数え。
#[derive(Debug, Default, Clone, Copy)]
struct CycleCounters {
  full_projects:     usize,
  fast_projects:     usize,
  upgraded_projects: usize,
  tool_skipped:      usize,
  tasks_skipped:     usize,
  content_skipped:   usize,
  goals_upgraded:    usize,
  forced_tasks:      usize,
  local_mismatch:    usize,
}

impl Poller {
  /// 1サイクル分、全プロジェクトの状態を読み取って差し替え、出来事を記録する。
  ///
  /// 設定ファイルを再読み込みし、プロジェクト一覧の変化（追加・削除）を状態ストアと
  /// takt-mcp のクライアントのレジストリへ追随させます。読み取り間隔もこのサイクルで解決し、
  /// [`CycleReport::interval`] で返します。
  pub async fn read_cycle_once(&mut self) -> Result<CycleReport, crate::config::ConfigError> {
    let now = Utc::now();
    self.read_cycle_once_inner(now, Instant::now(), false).await
  }

  /// 指定した時刻を異常判定に使って1サイクル分を実行する。
  ///
  /// ログの無音と判断待ちの滞留は時刻から導出されるため、テストでは固定時刻を渡して
  /// 実時間に依存せず閾値の跨ぎを検証します。出来事の記録時刻と `last_read_at` は
  /// 従来どおり読み取り時点の実時刻です。
  ///
  /// プロジェクトごとの読み取りは子プロセスのクライアントを排他取得したうえで並列に走らせ、
  /// 設定順に結果を回収します。回収した道具呼び出しの集計はマージし、サイクルの末尾で
  /// 1行のログに出します。
  pub async fn read_cycle_once_at(&mut self, now: DateTime<Utc>) -> Result<CycleReport, crate::config::ConfigError> {
    self.read_cycle_once_inner(now, Instant::now(), true).await
  }

  /// 周期の開始時刻（単調時計）を渡して1サイクル分を実行する（テスト用）。
  ///
  /// 渡した時刻は、段の決め方（[`read_scope`]）と要求の実効間隔の両方に使います
  /// （1 周期に時計は 1 つ）。
  pub async fn read_cycle_once_on(
    &mut self,
    now: DateTime<Utc>,
    instant: Instant,
  ) -> Result<CycleReport, crate::config::ConfigError> {
    self.read_cycle_once_inner(now, instant, true).await
  }

  async fn read_cycle_once_inner(
    &mut self,
    now: DateTime<Utc>,
    instant: Instant,
    fixed_clock: bool,
  ) -> Result<CycleReport, crate::config::ConfigError> {
    let started = std::time::Instant::now();
    self.cycle_instant = instant;
    self.last_cycle_started = Some(instant);
    // 起動の記録は、設定の読み込みや読み取りの成否と独立に行います。
    let start_record = self.record_pending_start();
    let config = load_config(&self.config_path)?;
    self.refresh_demand.set_min_read(config.min_read_interval);
    self.config_interval = Duration::from_secs(config.interval_seconds);
    self.idle_interval = Duration::from_secs(config.idle_interval_seconds);
    // 実効設定の差分は Store を触る前に「反映中」を確定する。フィンガープリントは
    // 秘密・接続先・cwd を含むためメモリ内だけで比べ、ディスクへは出さない。
    let authority_scope = ActivityAuthority::scope_for(&config);
    let effective_fingerprint = ActivityAuthority::fingerprint_for(&config);
    let config_changed =
      self.authority.as_mut().is_some_and(|authority| authority.effective_config_changed(effective_fingerprint));
    if config_changed {
      if let Some(authority) = self.authority.as_mut() {
        // 変更の開始を確定できなければ、ストアを触らずにこの周期を失敗させる。
        authority.begin_change().map_err(|source| crate::config::ConfigError::Authority { source })?;
      }
    }
    let before = match self.last_signature.take() {
      | Some(signature) => signature,
      | None => StoreSignature::capture(&self.store, now),
    };
    self.store.set_thresholds(config.thresholds);
    self.store.set_servers(config.server_meta.clone());
    self.store.set_server_hosts(config.server_hosts.clone());
    for previous in self.store.project_views() {
      if !config
        .projects
        .iter()
        .any(|project| project.name == previous.name.as_str() && project.server == previous.server_id.as_str())
      {
        self.reset_project_baseline(previous.server_id.as_str(), previous.name.as_str(), &authority_scope);
      }
    }
    // 所属を含む設定世代を照合する。同じ server ID・プロジェクト名・cwd でも所属が
    // 切り替わったら、前の世代の snapshot・比較鍵・workflow の覚え・読み位置・
    // 公開レポート別名を残さない。
    for project in &config.projects {
      let host = config.host_for_project(project);
      if self.hosts.get(&project.name).is_some_and(|known| known != &host) {
        self.reset_project_baseline(&project.server, &project.name, &authority_scope);
      }
      self.hosts.insert(project.name.clone(), host);
    }
    self.hosts.retain(|name, _| config.projects.iter().any(|project| &project.name == name));
    self.store.set_projects(config.projects.clone());
    #[cfg(test)]
    self.pause_read(rebuild_tests::ReadBoundary::AfterProjectsPublished).await;
    self.sync_clients(&config);
    self.sync_reads(&config, &authority_scope);
    self.run_logs.retain(|name| config.projects.iter().any(|project| &project.name == name));
    if config_changed {
      // stdio の読み取りは、次にレーンを取得したときに `rebuilt` で再構築が分かる。
      // 新世代を有効にする前に、その旧基準の破棄まで済ませる。
      self.discard_rebuilt_stdio_baselines(&config, &authority_scope);
      if let Some(authority) = self.authority.as_mut() {
        if let Err(error) = authority.confirm_change(&authority_scope, effective_fingerprint) {
          tracing::warn!(error = %error, "アクティビティ権威の「有効」を書けませんでした。");
        }
      }
    }
    let mut report = CycleReport {
      projects_read:   0,
      projects_failed: 0,
      events_recorded: usize::from(matches!(start_record, Ok(true))),
      interval:        self.refresh_demand.effective(Duration::from_secs(config.interval_seconds), instant),
      tool_timeouts:   0,
    };
    let mut counters = CycleCounters::default();
    // この周期に gh で確かめた PR の状態（プロジェクト・ゴールごと、PR 番号つき）。
    // 終了依頼はこの周期の確認だけで出し、前回の記録だけでは出しません。
    let mut verified_pr: BTreeMap<String, BTreeMap<GoalId, super::gh::VerifiedPullRequest>> = BTreeMap::new();
    let key_settle = self.key_settle;
    let file_key_fn = self.file_key_fn;
    let tasks_skip_flag = self.tasks_skip;
    let mut metrics = ToolCallMetrics::default();
    // 記録に失敗したプロジェクトがあっても、残りのプロジェクトの読み取りと状態変化の通知を
    // 続けるため、最初の記録エラーだけを保持してサイクルの末尾で返します。
    let mut record_error: Option<crate::config::ConfigError> = start_record.err();
    let mut handles = Vec::with_capacity(config.projects.len());
    // 周期の始めに取り出した workflow の覚えの戻し先と、この周期に読み直すか。
    // 読みに失敗した周期では覚えを消さず、取り出した状態へ戻します。
    let mut workflow_backups: Vec<WorkflowBackup> = Vec::with_capacity(config.projects.len());
    let mut workflow_refreshes: Vec<bool> = Vec::with_capacity(config.projects.len());
    for project in &config.projects {
      #[cfg(test)]
      self.pause_read(rebuild_tests::ReadBoundary::BeforeAcquisition).await;
      let acquired = self.registry.take_for_read(&project.server, &project.name, &project.write_server);
      // 他レーンの置換ではなく、実際の読取先の変更に合わせて比較基準を捨てます。
      if acquired.as_ref().is_some_and(|read| read.rebuilt) {
        self.reset_project_baseline(&project.server, &project.name, &authority_scope);
      }
      // 書き込みの通し番号は、読取先の取得と同じ時点で固定します。取得後に書き込みが
      // 成功した周期の読み取り結果は、書き込み前の状態を映すため採用しません。
      // HTTP 読み取りのプロジェクトはレジストリに読取先が無いため、その場で読みます。
      let write_sequence_at_start = match &acquired {
        | Some(read) => read.write_sequence,
        | None => self.registry.write_sequence(&project.write_server, &project.name),
      };
      #[cfg(test)]
      self.pause_read(rebuild_tests::ReadBoundary::AfterAcquisition).await;
      // 再起動や作り直しで比較基準が無いプロジェクトは、記録済みの接続の出来事から
      // 基準を作り、未対応の切断を取りこぼさないようにします。
      self.seed_connection_baseline(project);
      self.forget_answered_terminal_questions(&project.name);
      let prev = self.previous.get(&project.name).cloned();
      let host = config.host_for_project(project);
      let local = host.is_local();
      // 再起動直後など、このプロセスに前回サイクルの基準が無い場合は、直近に
      // 採用した store の snapshot を読みの縮退基準にする。検証済み bundle を
      // 持つ run では、MCP の補完が縮退対象外の輸送エラーで失敗しても、前回の
      // run を引けるため進行図と位置を落とさずに済む。
      let read_baseline = prev.clone().or_else(|| self.store.snapshot_of(&project.name));
      let http_read =
        self.reads.get(&project.name).map(|read| (read.handle.clone(), read.cwd.clone(), read.server.endpoint.url()));
      // 段の決め方。鍵を使えるのは HTTP の読みで、最後の読みで写しが合っていた
      // プロジェクトだけです（stdio は毎周期全部読み）。Remote / Unknown は
      // 速い段も鍵も使わず、毎周期 MCP から全部読みます。
      let usable_keys = local
        && match &http_read {
          | Some(_) => self.keys_usable.get(&project.name).copied().unwrap_or(true),
          | None => false,
        };
      let scope = if local {
        read_scope(
          prev.is_some(),
          self.full_reads.get(&project.name).map(|full| (full.started, full.write_sequence)),
          report.interval,
          self.config_interval,
          instant,
          write_sequence_at_start,
          usable_keys,
        )
      } else {
        ReadScope::Full
      };
      let (workflows, workflow_backup, workflow_refresh) = if scope == ReadScope::Fast {
        let taken = self.workflows_cache.remove(&project.name).unwrap_or_default();
        let cached_at = self.workflows_cached_at.get(&project.name).copied();
        // 昇格した周期も workflow の覚えの期限を数えます。期限（読み取り間隔）を
        // 過ぎたら、速い段から上げた周期でも覚えを捨てて読み直します。
        let expired = cached_at.is_some_and(|at| instant.saturating_duration_since(at) >= self.config_interval);
        let refresh = expired || cached_at.is_none();
        let backup = (taken.clone(), cached_at);
        (if expired { HashMap::new() } else { taken }, Some(backup), refresh)
      } else {
        (HashMap::new(), None, true)
      };
      workflow_backups.push(workflow_backup);
      workflow_refreshes.push(workflow_refresh);
      if let Some((handle, cwd, url)) = http_read {
        // 読み取りが HTTP 接続先のプロジェクトは、常駐サーバーのハンドルから読みます。
        // 書き込みの通し番号は書き込み先（`write_server`）のものを使います。
        let permits = self
          .permit_overrides
          .get(&url)
          .cloned()
          .or_else(|| self.read_permits.get(&url).map(|(_, semaphore)| semaphore.clone()));
        let budget = Arc::new(AuxBudget::new());
        let run_logs = self.run_logs.handle_for_host(&project.name, &cwd, &host);
        let task = ReadTask::spawn(async move {
          let read_at = Utc::now();
          let mut forks: Vec<HttpReadHandle> = {
            let mut handle = handle.lock().await;
            handle.set_permits(permits);
            handle.set_budget(Some(budget.clone()));
            (0..5).map(|_| handle.fork()).collect()
          };
          let mut sets: Vec<ReadToolSet> = forks.iter_mut().map(|fork| ReadToolSet::new(fork, cwd.clone())).collect();
          let (main_set, branch_sets) = sets.split_at_mut(1);
          let opts = ScopedOptions {
            scope,
            use_keys: local,
            tasks_skip: local && tasks_skip_flag,
            key_settle,
            file_key: file_key_fn,
            workflows,
            budget,
          };
          let result = main_set[0].read_snapshot_scoped(read_baseline.as_ref(), &run_logs, branch_sets, opts).await;
          let mut metrics = ToolCallMetrics::default();
          for set in sets.iter_mut() {
            metrics.merge(set.take_metrics());
          }
          (read_at, result, metrics)
        });
        handles.push(Some((task, write_sequence_at_start)));
        continue;
      }
      match acquired {
        | Some(read) => {
          let run_logs = self.run_logs.handle_for_host(&project.name, &read.cwd, &host);
          let cwd = read.cwd;
          let handle = read.client;
          let task = ReadTask::spawn(async move {
            let read_at = Utc::now();
            let mut client = handle.lock().await;
            let mut tools = ReadToolSet::new(&mut *client, cwd);
            let opts = ScopedOptions {
              scope: ReadScope::Full,
              use_keys: false,
              tasks_skip: false,
              key_settle,
              file_key: file_key_fn,
              workflows: HashMap::new(),
              budget: Arc::new(AuxBudget::new()),
            };
            let mut branches: Vec<ReadToolSet> = Vec::new();
            let result = tools.read_snapshot_scoped(read_baseline.as_ref(), &run_logs, &mut branches, opts).await;
            let metrics = tools.take_metrics();
            (read_at, result, metrics)
          });
          handles.push(Some((task, write_sequence_at_start)));
        },
        | None => handles.push(None),
      }
    }
    // このサイクルで読み取りを採用したプロジェクトと、採用時点の書き込み通し番号。
    // 終了依頼は、採用したプロジェクトについてだけ、通し番号が変わっていない条件で
    // 行います。
    let mut adopted_sequences: BTreeMap<String, u64> = BTreeMap::new();
    for (index, (project, handle)) in config.projects.iter().zip(handles).enumerate() {
      let prev = self.previous.get(&project.name).cloned();
      let local = config.host_for_project(project).is_local();
      let Some((handle, write_sequence_at_start)) = handle else {
        let error = ToolError::Parse(format!("プロジェクト {} の子プロセスがありません", project.name));
        self.apply_failure(project, &error, prev.as_ref(), Utc::now(), &mut report, &mut record_error);
        continue;
      };
      match handle.await {
        | Ok((read_at, result, project_metrics)) => {
          metrics.merge(project_metrics);
          match result {
            | Ok(scoped) => {
              let crate::mcp::ScopedRead {
                snapshot,
                read: actual_scope,
                upgraded,
                goals_upgraded,
                tasks_skipped,
                content_skipped,
                forced_tasks,
                local_mismatch,
                keys_usable: scoped_keys_usable,
                tool_skipped,
                workflows,
                workflow_progress,
              } = scoped;
              #[cfg(test)]
              self.pause_read(rebuild_tests::ReadBoundary::BeforeApply).await;
              // 書き込みゲートを保持したまま、古さの確認と反映を行います。書き込み側は
              // 書き込み RPC の発行前から通し番号の記録まで同じゲートを保持するため、
              // 確認と反映の間に書き込みが割り込むことはありません。
              let gate_server = &project.write_server;
              let write_gate = self.registry.write_gate(gate_server, &project.name);
              let _write_gate = write_gate.lock().await;
              // 読み取りの開始後に書き込みが成功していたら、この結果は書き込み前の状態を
              // 映している可能性があるため、store へ反映せず、差分基準（previous）も進めず、
              // 出来事の検出も行わずに捨てます。出来事の検出は、書き込み後の状態を読む
              // 次のサイクルで行われます。接続状態もこの結果では進めません。
              let write_sequence = self.registry.write_sequence(gate_server, &project.name);
              if read_result_is_stale(write_sequence_at_start, write_sequence) {
                tracing::info!(target: "takt_dash_backend::poller",
                  project = %project.name,
                  write_sequence_at_start,
                  write_sequence,
                  "読み取りの開始後に書き込みがあったため、この読み取り結果を捨てます。"
                );
                continue;
              }
              // 接続断・復帰の比較基準は、最後に記録へ成功した状態（`notified`）に置きます。
              // 記録に失敗したサイクルでは基準を進めず、次サイクルで同じ差分を再検出します。
              let mut outage =
                self.store.success_transition(&project.name, read_at).and_then(|transition| transition.outage);
              if let Some(lost_at) = self.seeded_outages.get(&project.name) {
                // 記録済みの切断から基準化した場合は、
                // 状態ストアの起点ではなく記録の時刻から数えます。
                outage = Some(read_at - *lost_at);
              }
              let mut transition = self.notified_transition(&project.name, ConnectionState::Connected, outage);
              // 記録に失敗した接続断を保持している場合は、その接続断からの復帰として扱います。
              // 接続断を先頭に置いて同じトランザクションで記録するため、接続断だけ、または
              // 復帰だけが残ることはありません。
              let unrecorded_lost = self.unrecorded_lost.get(&project.name).cloned();
              if let Some(lost) = &unrecorded_lost {
                transition = Some(ConnectionTransition {
                  previous: Some(ConnectionState::Unresponsive),
                  next:     Some(ConnectionState::Connected),
                  outage:   Some(read_at - lost.occurred_at),
                });
              }
              // 判断待ちの表示補正のため、この snapshot のマージ待ちゴールの PR 状態を
              // 確認して記録します。出来事の検出と判断待ちの投影は、この記録を使って判定
              // します。確認は書き込みゲートの保持中に行い、確認と反映の間に書き込みが
              // 割り込まないようにします。
              // 出来事の記録に失敗して snapshot を捨てる周期のために、gh の観測の
              // 巻き戻し先を取っておきます（採用した周期だけが観測を進めます）。
              let probe_backup = (actual_scope == ReadScope::Full)
                .then(|| (self.gh_last_probe.clone(), self.store.terminations(&project.name)));
              if actual_scope == ReadScope::Full {
                let verified = verified_pr.entry(project.name.clone()).or_default();
                self.refresh_pull_request_states(project, local, &snapshot, prev.as_ref(), verified).await;
              }
              // 周期の中の PR の状態は周期の手元に持ち、共有のストアへは採用のときに
              // 1 回で書きます。出来事の検出には、この周期に確かめた状態（PR 番号付き）を
              // 重ねた手元の記録を使います（採用前の周期の途中では、前の snapshot のまま
              // 見えます）。
              let terminations =
                super::gh::overlay_terminations(self.store.terminations(&project.name), verified_pr.get(&project.name));
              let mut events = detect_with_terminations(
                &project.server,
                &project.name,
                prev.as_ref(),
                &snapshot,
                transition,
                terminations.as_ref(),
                read_at,
              );
              if let Some(lost) = unrecorded_lost {
                events.insert(0, lost);
              }
              match self.record_events(&events) {
                | Ok(()) => {
                  self.unrecorded_lost.remove(&project.name);
                  // 記録に成功したサイクルだけ、snapshot と差分基準を進めます。
                  self.store.record_success(&project.name, snapshot.clone(), read_at);
                  self.record_workflow_progress(project, &snapshot, &workflow_progress);
                  self.previous.insert(project.name.clone(), snapshot);
                  if actual_scope == ReadScope::Full {
                    adopted_sequences.insert(project.name.clone(), write_sequence);
                    if !tasks_skipped {
                      self.full_reads.insert(project.name.clone(), FullRead {
                        started:        instant,
                        write_sequence: write_sequence_at_start,
                      });
                    }
                  }
                  counters.full_projects += usize::from(actual_scope == ReadScope::Full);
                  counters.fast_projects += usize::from(actual_scope == ReadScope::Fast);
                  counters.upgraded_projects += usize::from(upgraded);
                  counters.tool_skipped += tool_skipped;
                  counters.tasks_skipped += usize::from(tasks_skipped);
                  counters.content_skipped += usize::from(content_skipped);
                  counters.goals_upgraded += usize::from(goals_upgraded);
                  counters.forced_tasks += usize::from(forced_tasks);
                  counters.local_mismatch += usize::from(local_mismatch);
                  if local && self.reads.contains_key(&project.name) {
                    self.keys_usable.insert(project.name.clone(), scoped_keys_usable);
                  }
                  self.workflows_cache.insert(project.name.clone(), workflows);
                  if workflow_refreshes[index] {
                    self.workflows_cached_at.insert(project.name.clone(), instant);
                  }
                  // 採用が決まったので、この周期に確かめた PR の状態を共有のストアへ
                  // 1 回で書きます。
                  if let Some(verified) = verified_pr.get(&project.name) {
                    for (goal_id, entry) in verified {
                      self.store.record_pull_request(
                        &project.name,
                        goal_id.clone(),
                        Some(crate::store::ConfirmedPullRequest { number: entry.number, state: entry.state }),
                      );
                    }
                  }
                  if let Some(saved_snapshot) = self.previous.get(&project.name).cloned() {
                    self.persist_project_snapshot(&config, project, &saved_snapshot, read_at);
                  }
                  // 記録済みの接続の出来事への照会がまだ成功していないプロジェクトは、
                  // 空の出来事群の記録が成功しても接続状態の比較基準を確定しません。
                  // 確定すると以後のサイクルで照会を試し直せず、未対応の切断に対応する
                  // 復帰を取りこぼします。
                  if !self.seed_pending.contains(&project.name) {
                    self.notified.insert(project.name.clone(), ConnectionState::Connected);
                    self.seeded_outages.remove(&project.name);
                  }
                  report.projects_read += 1;
                  report.events_recorded += events.len();
                },
                | Err(error) => {
                  if let Some((probes, terminations)) = probe_backup {
                    self.gh_last_probe = probes;
                    self.store.restore_terminations(&project.name, terminations);
                  }
                  record_error.get_or_insert(error);
                },
              }
            },
            | Err(error) => {
              // 読みに失敗した周期では workflow の覚えを消しません。周期の始めに
              // 取り出した覚えと、その期限の起点を戻します。
              if let Some((cache, cached_at)) = &workflow_backups[index] {
                self.workflows_cache.insert(project.name.clone(), cache.clone());
                match cached_at {
                  | Some(at) => {
                    self.workflows_cached_at.insert(project.name.clone(), *at);
                  },
                  | None => {
                    self.workflows_cached_at.remove(&project.name);
                  },
                }
              }
              self.apply_failure(project, &error, prev.as_ref(), read_at, &mut report, &mut record_error);
            },
          }
        },
        | Err(error) => {
          let error =
            ToolError::Parse(format!("プロジェクト {} の読み取りタスクが異常終了しました: {error}", project.name));
          self.apply_failure(project, &error, prev.as_ref(), Utc::now(), &mut report, &mut record_error);
        },
      }
    }
    // snapshot の反映の後に、PR が閉じていると確認できた中止済みゴールへ、manager 経由の
    // 終了依頼を投函します。表示補正のための PR 状態の確認は、反映の前に済ませています。
    self.auto_terminate_closed_goals(&config, &adopted_sequences, &verified_pr).await;
    // 書き込みゲートの外側で、Local プロジェクトの開いている PR
    // のマージ可能状態を直列照会します（issue #135）。
    // 本番サイクルでは照会完了時の実時刻を起点にし、
    // テストの固定時刻口では渡された固定時刻を保ちます。
    self.probe_mergeable_prs(&config, || if fixed_clock { now } else { Utc::now() }).await;
    // ローカル所属のサーバーがあるサイクルだけ、プロジェクト読み取りの成否と独立して
    // ホスト負荷を 1 回採取します。失敗してもサイクル全体は失敗させません（issue #192）。
    if config.server_hosts.values().any(ServerHost::is_local) {
      let sample = self.host_load.sample_at(Utc::now());
      self.store.set_host_load(Some(sample));
    } else {
      self.store.set_host_load(None);
    }
    let after = StoreSignature::capture(&self.store, if fixed_clock { now } else { Utc::now() });
    let changed = after != before;
    self.last_signature = Some(after);
    if changed {
      let _ = self.changes.send(());
    }
    let timeouts = metrics.total_timeouts();
    report.tool_timeouts = timeouts;
    self.idle_wait = self.should_idle_wait(&config, &report);
    if timeouts > 0 {
      self.stall_count = self.stall_count.saturating_add(1);
    } else {
      self.stall_count = 0;
    }
    self.last_cycle_ended = Some(Instant::now());
    let stall_wait_ms = if timeouts == 0 {
      0
    } else {
      let wait = stop::stall_wait(self.stall_count, self.stall_backoff_base, self.config_interval);
      // 要求が無い周期では詰まりの待ちは次の周期の開始を遅らせません
      // （next_cycle_at と同じ頭打ち）。出す値は、実際にその後に待つ時間です。
      let capped = if report.interval < self.config_interval { wait } else { Duration::ZERO };
      capped.as_millis() as usize
    };
    tracing::info!(target: "takt_dash_backend::poller",
      cycle_ms = started.elapsed().as_millis(),
      projects = config.projects.len(),
      projects_read = report.projects_read,
      projects_failed = report.projects_failed,
      events_recorded = report.events_recorded,
      tool_calls = metrics.total_calls(),
      tool_failures = metrics.total_failures(),
      tool_timeouts = metrics.total_timeouts(),
      full_projects = counters.full_projects,
      fast_projects = counters.fast_projects,
      upgraded_projects = counters.upgraded_projects,
      tool_skipped = counters.tool_skipped,
      stall_wait_ms = stall_wait_ms,
      tasks_skipped = counters.tasks_skipped,
      content_skipped = counters.content_skipped,
      goals_upgraded = counters.goals_upgraded,
      forced_tasks = counters.forced_tasks,
      local_mismatch = counters.local_mismatch,
      idle_wait = self.idle_wait,
      tools = %metrics,
      "定期読み取りの1サイクルを終えました。"
    );
    match record_error {
      | Some(error) => Err(error),
      | None => Ok(report),
    }
  }

  /// 全プロジェクトの稼働タスク・判断待ち（未回答の質問/問い合わせ・登録提案・マージ待ちゴール）が
  /// 0 件かつ障害・タイムアウト・未完了再試行が無いアイドル状態かを判定する。
  fn should_idle_wait(&self, config: &Config, report: &CycleReport) -> bool {
    if self.idle_interval <= self.config_interval {
      return false;
    }
    if report.projects_failed > 0 || report.tool_timeouts > 0 || report.projects_read != config.projects.len() {
      return false;
    }
    if !self.seed_pending.is_empty()
      || !self.unrecorded_lost.is_empty()
      || self.pending_start.is_some()
      || self.store.has_tracked_mergeable_prs()
    {
      return false;
    }
    config.projects.iter().all(|project| {
      self.previous.get(&project.name).is_some_and(|snapshot| {
        !snapshot
          .tasks
          .iter()
          .any(|task| matches!(task.status, crate::model::TaskStatus::Pending | crate::model::TaskStatus::Running))
          && !snapshot.inquiries.iter().any(|inquiry| !inquiry.answered)
          && snapshot.proposals.is_empty()
          && !snapshot.goals.iter().any(|goal| goal.status == GoalStatus::AwaitingMerge)
      })
    })
  }
}

#[cfg(all(test, feature = "quint-mbt"))]
#[path = "poller_activity_failure_mbt_tests.rs"]
mod activity_failure_mbt_tests;

#[cfg(all(test, feature = "quint-mbt"))]
#[path = "poller_event_recording_mbt_tests.rs"]
mod event_recording_mbt_tests;
