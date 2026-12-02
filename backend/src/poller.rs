//! 定期読み取りの調整。
//!
//! 各サイクルの前に設定ファイルを再読み込みし、変更後の間隔・閾値・プロジェクト一覧に従います。
//! 1プロジェクトの読み取り失敗はそのプロジェクトだけ遅延中（Delayed、接続中）とし、
//! 他のプロジェクトは止めません。
//! 連続失敗回数と遅延時間の両方を満たす最初の失敗で応答なし（Unresponsive）へ移し、
//! その間は起点を更新しません。 読み取りのたびに前回の状態との差分から出来事を検出し、SQLite
//! へ記録します。

use std::{
  collections::{BTreeMap, BTreeSet, HashMap},
  path::PathBuf,
  sync::Arc,
  time::Duration,
};

use chrono::{DateTime, Utc};
use tokio::{sync::broadcast, time::Instant};

pub use crate::mcp::ReadScope;
use crate::{
  activity::ActivityStore,
  authority::ActivityAuthority,
  config::{load_config, Config, HttpMcpServer, McpServer, Project, DEFAULT_INTERVAL_SECONDS},
  domain::{GoalId, PullRequestNumber, PullRequestState, RunSlug, ServerHost},
  events::{backend_started, detect, detect_with_terminations},
  host_load::{HostLoadCollector, HostLoadSampler},
  mcp::{
    client_config, tools::read_keys, AuxBudget, HttpReadHandle, McpClientRegistry, ReadToolSet, ScopedOptions,
    ToolCallMetrics, ToolError, SHUTDOWN_DEADLINE,
  },
  model::{
    ActivityEvent, ConnectionState, ConnectionTransition, EventKind, ExecutionStatus, GoalEntry, GoalStatus,
    ProjectSnapshot, TaskEntry,
  },
  pull_request::{probe_pull_request_with, PullRequestProbe},
  refresh::RefreshDemand,
  run_progress::RunLogHandles,
  store::{is_human_merge_wait, FinishRequest, StateStore},
  termination::request_finish_goal,
};

/// 読み取り 1 回のタイムアウト。常駐サーバーとの往復に十分な余裕を持たせます。
const READ_TIMEOUT_SECONDS: u64 = 15;

/// 定期読み取りを1サイクル実行するための調整役。
pub struct Poller {
  config_path: PathBuf,
  activity: Arc<ActivityStore>,
  store: Arc<StateStore>,
  registry: McpClientRegistry,
  /// アクティビティ閲覧範囲の権威発行者。テストでは持たない場合がある。
  authority: Option<ActivityAuthority>,
  reads: BTreeMap<String, ProjectRead>,
  /// 前周期に解決したプロジェクトごとの読み取り経路（HTTP / stdio）。
  /// 初回起動時の HTTP ハンドル新規生成と、稼働中の stdio → HTTP 切替を区別する（issue #181）。
  read_transports: BTreeMap<String, ReadTransport>,
  /// このプロセスが最後に SQLite へ永続化したプロジェクトの `(server_id, authority_scope)`。
  snapshot_scopes: BTreeMap<String, (String, String)>,
  previous: BTreeMap<String, ProjectSnapshot>,
  /// 前の周期に解決したプロジェクトの所属。所属が切り替わった周期に、旧世代の
  /// 差分基準・集計・公開別名を捨てるために使います。
  hosts: BTreeMap<String, ServerHost>,
  /// 最後に出来事の記録へ成功した接続状態。接続断・復帰の再検出を防ぐ比較基準。
  notified: BTreeMap<String, ConnectionState>,
  /// 記録済みの切断から基準化したプロジェクトについて、その切断を記録した時刻。
  /// 復帰の出来事へ切断していた時間を入れるとき、状態ストアの起点が再起動で
  /// 消えている代わりに、この時刻から数えます。
  seeded_outages: BTreeMap<String, DateTime<Utc>>,
  /// 記録済みの接続の出来事への照会がまだ成功していないプロジェクト。
  /// 照会が一時的に失敗したサイクルでは接続状態の比較基準を確定せず、
  /// 照会が成功するまでサイクルのたびに照会を試し直します。確定を保留している
  /// 間は、読み取りの成否で比較基準を進めません。
  seed_pending: BTreeSet<String>,
  /// 照会の保留中に状態ストアが応答なしへ跨いだプロジェクトについて、その跨ぎの
  /// 遷移と時刻。保留中は接続の出来事を記録しないため、このままでは跨ぎが失われ、
  /// 照会が成功した後に比較基準だけが応答なしとして確定して、回復したときに
  /// 切断の無い復帰だけが残ります。照会が成功した時点で、履歴に未対応の切断が
  /// 無ければこの切断を1件だけ記録して調整します（`seed_connection_baseline`）。
  deferred_lost: BTreeMap<String, (DateTime<Utc>, ConnectionTransition)>,
  /// 検出したが記録に失敗した接続断の出来事。比較基準（`notified`）は記録に成功するまで
  /// 進めないため、読み取りの失敗が続く間は同じ差分を再検出できます。しかし記録より先に
  /// 読み取りが回復すると、基準も今回の状態も接続中になり、差分からは接続断を再検出
  /// できません。検出した出来事そのものをここへ残し、記録に成功するまで周期のたびに
  /// 同じ1件を記録し直します。
  unrecorded_lost: BTreeMap<String, ActivityEvent>,
  /// まだ記録に成功していない backend の起動の出来事。記録に成功するまで周期のたびに
  /// 同じ1件を記録し直し、成功したら捨てます。
  pending_start: Option<ActivityEvent>,
  changes: broadcast::Sender<()>,
  last_signature: Option<StoreSignature>,
  #[cfg(test)]
  read_barrier: Option<rebuild_tests::ReadBarrier>,
  /// プロジェクトごとの run の集計と、その集計を作ったときの cwd。周期をまたいで持ち、
  /// run の本体ログを前回の続きから読むために使います。
  run_logs: RunLogHandles<String>,
  /// PR の状態確認に使う gh の実行ファイルのパス。本番は PATH 上の `gh`、テストは偽の gh を
  /// 指します（[`Poller::with_gh_program`]）。
  gh_program: PathBuf,
  /// 画面が求める更新間隔の登録簿。gRPC サービスと共有します（[`Poller::with_refresh_demand`]）。
  refresh_demand: RefreshDemand,
  /// 最後に設定から解決した読み取り間隔。周期の待ちを `effective` で計算し直すときに使います。
  config_interval: Duration,
  /// 全プロジェクトがアイドルかつ異常が無いときに使う読み取り間隔（`idleIntervalSeconds`）。
  idle_interval: Duration,
  /// 直前のサイクル終了時点でアイドル待機条件を満たしたか。
  idle_wait: bool,
  /// 採用した全部読みの記録（開始時刻と、その開始時の書き込みの通し番号）。
  /// 速い段にするかの決め方（[`read_scope`]）に使います。
  full_reads: BTreeMap<String, FullRead>,
  /// ローカルの写しの鍵を使えるプロジェクトか（最後の段つき読みの結果）。
  keys_usable: BTreeMap<String, bool>,
  /// 接続先ごとの読みの許可（URL → プロジェクト数とセマフォ）。
  read_permits: BTreeMap<String, (usize, Arc<tokio::sync::Semaphore>)>,
  /// 試験が差し替えた接続先ごとの許可。
  permit_overrides: BTreeMap<String, Arc<tokio::sync::Semaphore>>,
  /// ゴール・PR 番号ごとに最後に `gh` で確かめた周期の開始時刻（確かめの間引き）。
  gh_last_probe: BTreeMap<(String, GoalId, PullRequestNumber), Instant>,
  /// プロジェクトごとに最後に `gh api graphql` でマージ可能 PR を確認した時刻（issue #135）。
  pr_readiness_last_probe: BTreeMap<String, Instant>,
  /// GraphQL レート制限残量下限を下回った際のバックオフ終了時刻（issue #135）。
  pr_readiness_backoff_until: Option<DateTime<Utc>>,
  /// マージ可能 PR 照会の間引き間隔の試験用上書き（issue #135）。
  pr_readiness_interval_override: Option<Duration>,
  /// プロジェクトごとの workflow の覚え（速い段だけ周期をまたいで持ちます）。
  workflows_cache: BTreeMap<String, WorkflowCache>,
  /// workflow の覚えを最後に読み直した周期の開始時刻（覚えの期限の起点）。
  workflows_cached_at: BTreeMap<String, Instant>,
  /// 時間切れのあった周期が続いた数（詰まりの後の待ちに使います）。
  stall_count: u32,
  /// 最後の周期の開始と終了（`run_until_stopped` の待ちに使います）。
  last_cycle_started: Option<Instant>,
  last_cycle_ended: Option<Instant>,
  /// 今の周期の開始時刻（試験の口で渡したもの。gh の確かめの間引きに使います）。
  cycle_instant: Instant,
  /// HTTP 読みの期限（試験の口 `with_read_timeout`）。
  read_timeout: Duration,
  /// 詰まりの後の待ちの基数（試験の口 `with_stall_backoff_base`）。
  stall_backoff_base: Duration,
  /// 鍵が落ち着くまでの時間（試験の口 `with_key_settle`）。
  key_settle: Duration,
  /// tasks.yaml の鍵で `takt_list_tasks` を省くか（試験の口 `with_tasks_skip`）。
  tasks_skip: bool,
  /// stat の 5 成分の取り方（試験の口 `with_file_key`）。
  file_key_fn: read_keys::FileKeyFn,
  /// backend が動作するローカルホストの負荷採取器（issue #192）。
  host_load: HostLoadCollector,
}

/// プロジェクトごとの workflow の覚え。
type WorkflowCache = HashMap<String, Option<Vec<String>>>;

/// 周期の始めに取り出した workflow の覚えと、その期限の起点（読みに失敗した周期で戻す）。
type WorkflowBackup = Option<(WorkflowCache, Option<Instant>)>;

/// 採用した全部読みの記録。
#[derive(Debug, Clone, Copy)]
struct FullRead {
  started:        Instant,
  write_sequence: u64,
}

/// 1 周期の始めに、プロジェクトの読みの種類を決める純粋関数（#40 の設計 1）。
///
/// 次のどれかなら全部読み（`Full`）、どれでもなければ速い段（`Fast`）です：
/// 前回の snapshot が無い、全部読みの記録が無い、要求が無い
/// （`effective == config_interval`）、前の全部読みの開始から `config_interval`
/// 以上たった、書き込みの通し番号が違う、鍵を使えない。
pub fn read_scope(
  has_snapshot: bool,
  last_full: Option<(Instant, u64)>,
  effective: Duration,
  config_interval: Duration,
  now: Instant,
  write_sequence: u64,
  usable_keys: bool,
) -> ReadScope {
  let fast = has_snapshot
    && usable_keys
    && effective < config_interval
    && match last_full {
      | Some((started, sequence)) => {
        sequence == write_sequence && now.saturating_duration_since(started) < config_interval
      },
      | None => false,
    };
  if fast {
    ReadScope::Fast
  } else {
    ReadScope::Full
  }
}

/// プロジェクトの読み取り経路（HTTP 常駐サーバーか stdio 子プロセスか）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReadTransport {
  Http,
  Stdio,
}

/// 1 プロジェクトの読み取りハンドルと、そのハンドルを作った接続先。接続先が変わったら
/// ハンドルを作り直し、セッションと差分基準をリセットします。
struct ProjectRead {
  server_id: String,
  server:    HttpMcpServer,
  cwd:       PathBuf,
  handle:    Arc<tokio::sync::Mutex<HttpReadHandle>>,
}

/// 1サイクルで読み取った件数と、記録した出来事の件数、次の待機に使う間隔。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CycleReport {
  pub projects_read:   usize,
  pub projects_failed: usize,
  pub events_recorded: usize,
  /// このサイクルで解決した読み取り間隔。次のサイクル待機にそのまま使います。
  pub interval:        Duration,
  /// このサイクルで時間切れになった道具呼び出しの数。詰まりの後の待ちに使います。
  pub tool_timeouts:   usize,
}

impl Poller {
  /// 設定ファイルのパスと記録先から調整役を作る。
  ///
  /// `changes` は、状態が変わったサイクルの末尾で1回だけ通知を送るチャネルです。
  /// WatchState はこの通知を購読して、状態を組み立て直してストリームへ送ります。
  pub fn new(
    config_path: PathBuf,
    activity: Arc<ActivityStore>,
    store: Arc<StateStore>,
    changes: broadcast::Sender<()>,
    registry: McpClientRegistry,
  ) -> Self {
    Poller {
      config_path,
      activity,
      store,
      registry,
      authority: None,
      reads: BTreeMap::new(),
      read_transports: BTreeMap::new(),
      snapshot_scopes: BTreeMap::new(),
      previous: BTreeMap::new(),
      hosts: BTreeMap::new(),
      notified: BTreeMap::new(),
      seeded_outages: BTreeMap::new(),
      seed_pending: BTreeSet::new(),
      deferred_lost: BTreeMap::new(),
      unrecorded_lost: BTreeMap::new(),
      pending_start: None,
      changes,
      last_signature: None,
      #[cfg(test)]
      read_barrier: None,
      run_logs: RunLogHandles::default(),
      gh_program: PathBuf::from("gh"),
      refresh_demand: RefreshDemand::new(),
      config_interval: Duration::from_secs(DEFAULT_INTERVAL_SECONDS),
      idle_interval: Duration::from_secs(DEFAULT_INTERVAL_SECONDS),
      idle_wait: false,
      full_reads: BTreeMap::new(),
      keys_usable: BTreeMap::new(),
      read_permits: BTreeMap::new(),
      permit_overrides: BTreeMap::new(),
      gh_last_probe: BTreeMap::new(),
      pr_readiness_last_probe: BTreeMap::new(),
      pr_readiness_backoff_until: None,
      pr_readiness_interval_override: None,
      workflows_cache: BTreeMap::new(),
      workflows_cached_at: BTreeMap::new(),
      stall_count: 0,
      last_cycle_started: None,
      last_cycle_ended: None,
      cycle_instant: Instant::now(),
      read_timeout: Duration::from_secs(READ_TIMEOUT_SECONDS),
      stall_backoff_base: Duration::from_secs(5),
      key_settle: Duration::from_secs(2),
      tasks_skip: true,
      file_key_fn: read_keys::default_file_key,
      host_load: HostLoadCollector::default(),
    }
  }

  /// ホスト負荷の採取口を差し替える（テスト用）。
  pub fn with_host_load_sampler(mut self, sampler: Box<dyn HostLoadSampler>) -> Self {
    self.host_load = HostLoadCollector::new(sampler);
    self
  }

  /// HTTP 読みの期限を差し替える（テスト用）。
  pub fn with_read_timeout(mut self, timeout: Duration) -> Self {
    self.read_timeout = timeout;
    self
  }

  /// 詰まりの後の待ちの基数を差し替える（テスト用）。
  pub fn with_stall_backoff_base(mut self, base: Duration) -> Self {
    self.stall_backoff_base = base;
    self
  }

  /// 鍵が落ち着くまでの時間を差し替える（テスト用）。
  pub fn with_key_settle(mut self, settle: Duration) -> Self {
    self.key_settle = settle;
    self
  }

  /// tasks.yaml の鍵で `takt_list_tasks` を省くかを差し替える（テスト用）。
  pub fn with_tasks_skip(mut self, skip: bool) -> Self {
    self.tasks_skip = skip;
    self
  }

  /// stat の 5 成分の取り方を差し替える（テスト用）。返す順は
  /// `dev, ino, size, mtime_ns, ctime_ns` です。
  pub fn with_file_key(mut self, file_key: read_keys::FileKeyFn) -> Self {
    self.file_key_fn = file_key;
    self
  }

  /// HTTP 接続先の URL ごとの読みの許可を差し替える（テスト用）。
  pub fn with_read_permits(mut self, url: &str, permits: Arc<tokio::sync::Semaphore>) -> Self {
    self.permit_overrides.insert(url.to_owned(), permits);
    self
  }

  /// backend の起動を、アクティビティへ1回記録する出来事として持たせる。
  ///
  /// 記録は最初の周期の先頭で行います。記録に失敗した周期は出来事を持ち越し、
  /// 記録に成功した周期で1回だけ記録します。
  pub fn with_start_recorded(mut self, started_at: DateTime<Utc>) -> Self {
    self.pending_start = Some(backend_started(started_at));
    self
  }

  /// アクティビティ閲覧範囲の権威発行者を渡す。起動時に確定したフィンガープリントを
  /// 引き継ぎ、無変更の周期では世代を進めない。
  pub fn with_authority(mut self, authority: ActivityAuthority) -> Self {
    self.authority = Some(authority);
    self
  }

  /// PR の状態確認に使う gh の実行ファイルを差し替える（テスト用）。
  ///
  /// 本番は PATH 上の `gh` を使います。テストは偽の gh を指して、各状態と各失敗を
  /// 決定的に再現します。
  pub fn with_gh_program(mut self, program: PathBuf) -> Self {
    self.gh_program = program;
    self
  }

  /// マージ可能 PR 照会の間引き間隔を差し替える（テスト用、issue #135）。
  pub fn with_pr_readiness_interval(mut self, interval: Duration) -> Self {
    self.pr_readiness_interval_override = Some(interval);
    self
  }

  /// 画面が求める更新間隔の登録簿を gRPC サービスと共有する。
  ///
  /// 周期ごとに設定の下限を登録簿へ渡し、周期の間隔は登録簿の `effective` で決めます。
  /// 呼ばない場合は要求なしの登録簿を持ち、今と同じ間隔で読みます。
  pub fn with_refresh_demand(mut self, demand: RefreshDemand) -> Self {
    self.refresh_demand = demand;
    self
  }

  /// 採用した snapshot の run ごとに、読み取りで得た検証済み bundle と観測履歴から
  /// 進行図を作り、状態ストアへ置く（issue #280）。保存場所は読み直しません。
  /// 実行中でなくなった run の項目は残さず、長く動く backend でも増え続けません。
  fn record_workflow_progress(
    &self,
    project: &Project,
    snapshot: &ProjectSnapshot,
    data: &BTreeMap<RunSlug, crate::workflow_progress::WorkflowProgressData>,
  ) {
    let mut running = Vec::with_capacity(snapshot.runs.len());
    for run in &snapshot.runs {
      let Ok(run_slug) = RunSlug::try_from(run.run_slug.as_str()) else {
        continue;
      };
      let progress = data.get(&run_slug).and_then(|data| {
        crate::workflow_progress::build_workflow_progress_from(&project.server, &project.name, run_slug.as_str(), data)
      });
      self.store.record_workflow_progress(&project.server, &project.name, run_slug.as_str(), progress);
      running.push(run_slug);
    }
    self.store.retain_workflow_progress(&project.server, &project.name, &running);
  }

  /// 1 プロジェクトの読み取り失敗を、設定順でストア・前回値・出来事へ反映する。
  ///
  /// 接続断の記録に失敗したサイクルは接続状態の比較基準を据え置き、次サイクルで同じ
  /// 差分を再検出します。前回の状態を持たない初回は再検出する差分がないため、現行どおり
  /// 接続状態を偽として記録します。
  fn apply_failure(
    &mut self,
    project: &Project,
    error: &ToolError,
    prev: Option<&ProjectSnapshot>,
    read_at: DateTime<Utc>,
    report: &mut CycleReport,
    record_error: &mut Option<crate::config::ConfigError>,
  ) {
    // 接続状態は失敗のたびに進め、表示へ反映します。一方で接続断の出来事の比較基準は
    // 記録に成功するまで進めないため、記録に失敗した接続断は回復後に1回だけ記録されます。
    let failure = self.store.record_failure(&project.name, read_at);
    let next = failure.and_then(|transition| transition.next);
    // 比較基準がまだ無い場合は、状態ストア側の遷移前を比較基準に使います。基準が無いまま
    // 応答なしへ跨ぐと切断を記録できず、回復したときに復帰だけが残ってしまいます。
    // ただし、状態ストア側にも遷移前が無い初回接触は基準化のみとし、切断を出しません。
    // 記録済みの接続の出来事への照会がまだ成功していないプロジェクトは、
    // 未対応の切断が残っているか分からないため、接続の出来事を記録しません。
    let transition = if self.seed_pending.contains(&project.name) {
      // 保留中は接続の出来事を記録しませんが、応答なしへ跨いだ事実は失わずに
      // 残し、照会が成功した時点で調整します。初回接触（遷移前が無い場合）は
      // 通常の経路と同じく基準化のみとし、対象にしません。
      if let Some(store_transition) = failure {
        let crossed = store_transition.previous.is_some()
          && store_transition.previous != Some(ConnectionState::Unresponsive)
          && store_transition.next == Some(ConnectionState::Unresponsive);
        if crossed {
          self.deferred_lost.entry(project.name.clone()).or_insert((read_at, store_transition));
        }
      }
      None
    } else {
      next.and_then(|next| {
        self.notified_transition(&project.name, next, None).or_else(|| {
          failure.filter(|store| store.previous.is_some()).map(|store| ConnectionTransition {
            previous: store.previous,
            next:     Some(next),
            outage:   None,
          })
        })
      })
    };
    let empty = ProjectSnapshot::empty();
    let next_snapshot = prev.unwrap_or(&empty);
    let mut events = detect(&project.server, &project.name, prev, next_snapshot, transition, read_at);
    // 記録に失敗した接続断を保持している場合は、再検出した接続断の代わりに保持している
    // 1件を記録し、最初に検出した時刻を保ちます。
    if let Some(lost) = self.unrecorded_lost.get(&project.name) {
      events.retain(|event| event.kind != EventKind::ConnectionLost);
      events.insert(0, lost.clone());
    }
    match self.record_events(&events) {
      | Ok(()) => {
        self.unrecorded_lost.remove(&project.name);
        if let Some(next) = next {
          // 記録済みの切断から基準化したプロジェクトは、応答なしの基準を弱い状態で
          // 上書きしません。上書きすると、しきい値を跨いだときに記録済みの切断を
          // 二重に記録してしまいます。基準は読み取りの成功でだけ閉じます。
          let seeded_open = self.seeded_outages.contains_key(&project.name);
          if !self.seed_pending.contains(&project.name) && (!seeded_open || next == ConnectionState::Unresponsive) {
            self.notified.insert(project.name.clone(), next);
          }
        }
        report.events_recorded += events.len();
      },
      | Err(record_failure) => {
        if let Some(lost) = events.into_iter().find(|event| event.kind == EventKind::ConnectionLost) {
          self.unrecorded_lost.entry(project.name.clone()).or_insert(lost);
        }
        record_error.get_or_insert(record_failure);
      },
    }
    report.projects_failed += 1;
    tracing::warn!(project = %project.name, error = %error, "プロジェクトの読み取りに失敗しました。");
  }

  /// 持ち越している backend の起動の出来事を記録する。記録したら true、持ち越しが無ければ false。
  fn record_pending_start(&mut self) -> Result<bool, crate::config::ConfigError> {
    let Some(start) = &self.pending_start else {
      return Ok(false);
    };
    self.record_events(std::slice::from_ref(start))?;
    self.pending_start = None;
    Ok(true)
  }

  fn record_events(&self, events: &[crate::model::ActivityEvent]) -> Result<(), crate::config::ConfigError> {
    self
      .activity
      .record_all(events)
      .map_err(|error| crate::config::ConfigError::Invalid(format!("出来事を記録できませんでした: {error}")))
  }

  /// 最後に記録へ成功した接続状態から今回の状態への遷移を返す。
  ///
  /// まだ一度も記録に成功していないプロジェクトは、比較基準が無いため `None`（基準化のみ）です。
  fn notified_transition(
    &self,
    project: &str,
    next: ConnectionState,
    outage: Option<chrono::Duration>,
  ) -> Option<ConnectionTransition> {
    self.notified.get(project).map(|previous| ConnectionTransition {
      previous: Some(*previous),
      next: Some(next),
      outage,
    })
  }

  /// 接続状態の比較基準がまだ無いプロジェクトについて、記録済みの接続の出来事から基準を作る。
  ///
  /// プロセスの再起動やクライアントの作り直しでメモリ上の基準が消えても、記録済みで
  /// まだ復帰が対応していない切断があれば「応答なし」として基準化します。これにより、
  /// 読み取りの失敗が続く間は切断を二重に記録せず、回復したときは切断へ対応する
  /// 復帰を記録できます。記録の読み取りに失敗した場合は「履歴なし」と区別して
  /// 基準の確定を保留し（`seed_pending`）、照会が成功するまでサイクルのたびに
  /// 照会を試し直します。保留の間は、読み取りの成否で比較基準を進めません。
  /// 保留の間に状態ストアが応答なしへ跨いだ場合は、その跨ぎを `deferred_lost` へ
  /// 残し、照会が成功した時点で、履歴に未対応の切断が無ければその切断を1件だけ
  /// 記録して調整します。
  fn seed_connection_baseline(&mut self, project: &Project) {
    if self.notified.contains_key(&project.name) && !self.seed_pending.contains(&project.name) {
      return;
    }
    match self.activity.last_connection_event(&project.server, &project.name) {
      | Ok(last) => {
        self.seed_pending.remove(&project.name);
        if let Some((EventKind::ConnectionLost, lost_at)) = last {
          // 履歴の未対応の切断が、保留中に跨いだ分も含めてこの障害の記録です。
          // 二重に記録しないよう、保留中の跨ぎは破棄します。
          self.deferred_lost.remove(&project.name);
          self.notified.insert(project.name.clone(), ConnectionState::Unresponsive);
          self.seeded_outages.insert(project.name.clone(), lost_at);
        } else if let Some((crossed_at, crossing)) = self.deferred_lost.get(&project.name).copied() {
          // 履歴に未対応の切断が無く、保留中に応答なしへ跨いでいた場合は、その
          // 切断をこの時点で1件だけ記録し、比較基準を応答なしとして確定します。
          // 記録に失敗した場合は保留へ戻し、次のサイクルで照会から試し直します。
          // 保留へ戻すことで、通常の経路が記録の無いまま基準だけを確定することも
          // 防ぎます。
          let empty = ProjectSnapshot::empty();
          let events = detect(&project.server, &project.name, None, &empty, Some(crossing), crossed_at);
          match self.record_events(&events) {
            | Ok(()) => {
              self.deferred_lost.remove(&project.name);
              self.notified.insert(project.name.clone(), ConnectionState::Unresponsive);
              self.seeded_outages.insert(project.name.clone(), crossed_at);
            },
            | Err(_) => {
              self.seed_pending.insert(project.name.clone());
            },
          }
        }
      },
      | Err(_) => {
        self.seed_pending.insert(project.name.clone());
      },
    }
  }

  /// すべてのプロジェクトの子プロセスを終了し、常駐 HTTP サーバーに作ったセッションを閉じる。
  ///
  /// レジストリの接続と、プロジェクトごとの読み取りハンドルを同時に閉じ、
  /// [`SHUTDOWN_DEADLINE`] で打ち切ります。
  pub async fn shutdown(&mut self) {
    let reads = std::mem::take(&mut self.reads).into_values().map(|read| read.handle).collect();
    self.registry.shutdown_within(SHUTDOWN_DEADLINE, reads).await;
  }

  fn sync_clients(&self, config: &Config) {
    // レジストリは、読み取りと書き込みが使う stdio の子プロセスに加えて、書き込みゲートと
    // 書き込みの通し番号も（サーバー、プロジェクト）の組ごとに管理する。保持対象は
    // 接続方法によらず、設定にあるプロジェクトの読み取り先（`server`）と書き込み先
    // （`write_server`、未設定なら `server`）の組すべてにする。書き込み先が HTTP 接続先の
    // プロジェクトで保持対象から外すと、定期読み取りのたびに書き込みゲートと通し番号が
    // 消え、書き込み前の読み取り結果が書き込み後の状態を上書きする事故を防げなくなる。
    // 子プロセスの保持と用意は stdio の組だけに行う。読み取り先と書き込み先が
    // 異なる stdio エントリを指す場合は、双方へレーンを用意する。書き込み先だけを残すと、
    // 読み取りが「子プロセスがありません」で毎回失敗する。読み取りが HTTP 接続先の
    // プロジェクトでは、読み取り用の子プロセスは起動しない。
    let mut wanted = BTreeSet::new();
    for project in &config.projects {
      for server_id in [&project.server, &project.write_server] {
        wanted.insert((server_id.clone(), project.name.clone()));
      }
      // manager 用エントリは終了依頼の投函先で、プロジェクトごとに manager レーンの
      // 子プロセスを持ちます。対象プロジェクトのキーを保持対象に加えます。
      // 子プロセスの起動は終了依頼のときまで遅延させます。
      if let Some(manager_server) = &config.manager_server {
        if matches!(config.servers.get(manager_server), Some(McpServer::Stdio(_))) {
          wanted.insert((manager_server.clone(), project.name.clone()));
        }
      }
    }
    let http_servers = config
      .servers
      .iter()
      .filter_map(|(id, server)| match server {
        | McpServer::Http(http) => Some((id.clone(), http.clone())),
        | McpServer::Stdio(_) => None,
      })
      .collect();
    self.registry.retain_configured(&wanted, http_servers);
    for project in &config.projects {
      let mut warmed: Vec<&String> = Vec::new();
      for server_id in [&project.server, &project.write_server] {
        if warmed.contains(&server_id) {
          continue;
        }
        warmed.push(server_id);
        let Some(McpServer::Stdio(server)) = config.servers.get(server_id) else {
          continue;
        };
        let spawn_origin = (!config.host_for_project(project).is_local()).then(crate::mcp::non_local_spawn_origin);
        let (write_handle, write_created) = self.registry.ensure_lanes_with_origin(
          server_id,
          &project.name,
          config.screen_read_lanes,
          || client_config(server, &project.cwd),
          spawn_origin,
        );
        // 書き込みレーンを温めるのは、読み取りも stdio のプロジェクトだけです。
        // 読み取りが HTTP のプロジェクトでは、読み取りの周期で子プロセスを起動しません。
        let reads_over_stdio = matches!(config.servers.get(&project.server), Some(McpServer::Stdio(_)));
        if write_created && server_id == &project.write_server && reads_over_stdio {
          // 書き込みレーンは起動時に温めます。最初の書き込みが利用者の操作の裏で
          // 子プロセスの起動と初期化を待たないようにするためです。温めは裏で進め、
          // サイクルの進行は止めません。失敗した場合は、最初の書き込みのときに
          // 通常の再試行の経路で扱います。
          let project_name = project.name.clone();
          tokio::spawn(async move {
            let mut client = write_handle.lock().await;
            if let Err(error) = client.warm_up().await {
              tracing::warn!(
                project = %project_name,
                error = %error,
                "書き込みレーンの子プロセスを温められませんでした。最初の書き込みで再試行します。"
              );
            }
          });
        }
      }
    }
  }

  /// HTTP 接続先のプロジェクトの読み取りハンドルを、設定に追随させる。
  ///
  /// 接続先（URL とトークン）とプロジェクトの cwd が変わらないプロジェクトはハンドルを
  /// 使い回します。どちらかが変わったプロジェクトはハンドルを作り直し、セッションと
  /// 差分基準をリセットします。HTTP から stdio へ切り替わってハンドルを失った
  /// プロジェクトも、旧接続先の差分基準を新しい読み取り元へ投影しないようリセット
  /// します。stdio 接続先のプロジェクトは読み取りハンドルを持ちません。
  fn sync_reads(&mut self, config: &Config, authority_scope: &str) {
    let mut rebuilt = Vec::new();
    let mut next = BTreeMap::new();
    for project in &config.projects {
      let Some(McpServer::Http(server)) = config.servers.get(&project.server) else {
        continue;
      };
      match self.reads.remove(&project.name) {
        | Some(read) if read.server_id == project.server && &read.server == server && read.cwd == project.cwd => {
          next.insert(project.name.clone(), read);
        },
        | existing => {
          let handle = HttpReadHandle::new(McpServer::Http(server.clone()).connection(), self.read_timeout);
          next.insert(project.name.clone(), ProjectRead {
            server_id: project.server.clone(),
            server:    server.clone(),
            cwd:       project.cwd.clone(),
            handle:    Arc::new(tokio::sync::Mutex::new(handle)),
          });
          // 既存 HTTP ハンドルからの再構築、または稼働中の stdio → HTTP 切替だけを
          // 真の rebuild として基準をリセットする。初回起動時に初めてハンドルを作るだけでは
          // 復元済みキャッシュおよび永続化スナップショットを消去しない（issue #181）。
          let switched_from_stdio = self.read_transports.get(&project.name) == Some(&ReadTransport::Stdio);
          if let Some(old) = existing {
            rebuilt.push((old.server_id, project.name.clone()));
          } else if switched_from_stdio {
            rebuilt.push((project.server.clone(), project.name.clone()));
          }
        },
      }
    }
    // 接続先ごとの許可（その接続先を HTTP で読むプロジェクトの数）を用意します。
    // 数が変わった接続先だけセマフォを作り直します。
    let mut permit_counts: BTreeMap<String, usize> = BTreeMap::new();
    for project in &config.projects {
      if let Some(McpServer::Http(server)) = config.servers.get(&project.server) {
        *permit_counts.entry(server.endpoint.url()).or_default() += 1;
      }
    }
    self.read_permits.retain(|url, _| permit_counts.contains_key(url));
    for (url, count) in permit_counts {
      let stale = self.read_permits.get(&url).is_none_or(|(existing, _)| *existing != count);
      if stale {
        self.read_permits.insert(url, (count, Arc::new(tokio::sync::Semaphore::new(count.max(1)))));
      }
    }
    let dropped: Vec<(String, String)> = self
      .reads
      .iter()
      .filter(|(name, _)| !next.contains_key(*name))
      .map(|(name, read)| (read.server_id.clone(), name.clone()))
      .collect();
    self.reads = next;
    let mut next_transports = BTreeMap::new();
    for project in &config.projects {
      let transport = match config.servers.get(&project.server) {
        | Some(McpServer::Http(_)) => ReadTransport::Http,
        | Some(McpServer::Stdio(_)) | None => ReadTransport::Stdio,
      };
      next_transports.insert(project.name.clone(), transport);
    }
    self.read_transports = next_transports;
    for (server_id, project) in rebuilt.into_iter().chain(dropped) {
      self.reset_project_baseline(&server_id, &project, authority_scope);
    }
  }

  /// stdio の読み取り先で、設定の置き換えにより `rebuilt` が立ったプロジェクトの
  /// 旧基準を破棄する。レーンの取得自体は取り消さず、次の周期の読み取りで再利用する。
  fn discard_rebuilt_stdio_baselines(&mut self, config: &Config, authority_scope: &str) {
    for project in &config.projects {
      if !matches!(config.servers.get(&project.server), Some(McpServer::Stdio(_))) {
        continue;
      }
      let rebuilt = self
        .registry
        .take_for_read(&project.server, &project.name, &project.write_server)
        .is_some_and(|read| read.rebuilt);
      if rebuilt {
        self.reset_project_baseline(&project.server, &project.name, authority_scope);
      }
    }
  }

  /// 問い合わせへの回答が成功したゴールを、前回の snapshot の「終端で質問を読めた」ゴールから外す。
  ///
  /// 外したゴールは、状態が変わらない終端のゴールでもこの周期で質問を読み直します。読み直せれば
  /// 再び載り、次の周期からは従来どおり読み取りを省きます。
  fn forget_answered_terminal_questions(&mut self, project: &str) {
    let answered = self.store.take_invalidated_goal_questions(project);
    if answered.is_empty() {
      return;
    }
    if let Some(previous) = self.previous.get_mut(project) {
      previous.terminal_reads.questions.retain(|goal_id| !answered.contains(goal_id));
    }
  }

  /// プロジェクトの正常読み取りスナップショットを SQLite へ永続化する（issue #181）。
  ///
  /// 書き込み失敗時は警告ログのみに留め、メモリ上の状態更新と画面配信は止めない。
  pub(super) fn persist_project_snapshot(
    &mut self,
    config: &Config,
    project: &Project,
    snapshot: &ProjectSnapshot,
    read_at: DateTime<Utc>,
  ) {
    let file_host = config.host_for_project(project).generation_key();
    let authority_scope = ActivityAuthority::scope_for(config);
    let meta = crate::snapshot_store::SnapshotMeta::for_project(project, &file_host, &authority_scope);
    let terminations = self.store.terminations(&project.name);
    match crate::snapshot_store::save_project_snapshot(
      &self.activity,
      &meta,
      snapshot,
      terminations.as_ref(),
      read_at,
      Utc::now(),
    ) {
      | Ok(()) => {
        self.snapshot_scopes.insert(project.name.clone(), (project.server.clone(), authority_scope));
      },
      | Err(error) => {
        tracing::warn!(
          project = %project.name,
          error = %error,
          "プロジェクトの状態スナップショットを SQLite へ保存できませんでした。"
        );
      },
    }
  }

  /// クライアントを作り直したプロジェクトの差分基準と状態をリセットする。
  ///
  /// 旧接続先の snapshot と接続状態を新接続先の所属で投影しないよう、スロットを未読へ戻し、
  /// 前サイクルの差分基準と run の集計も捨てます。永続化スナップショットの削除は
  /// `(server_id, authority_scope, project_name)` で絞り、他サーバーや別 scope の同名プロジェクトを
  /// 誤って消さないようにします。
  fn reset_project_baseline(&mut self, server_id: &str, project: &str, authority_scope: &str) {
    let restored_scope = self.store.restored_authority_scope(project);
    let saved_scope = self.snapshot_scopes.remove(project);
    self.full_reads.remove(project);
    self.keys_usable.remove(project);
    self.workflows_cache.remove(project);
    self.workflows_cached_at.remove(project);
    self.gh_last_probe.retain(|(name, _, _), _| name != project);
    self.pr_readiness_last_probe.remove(project);
    self.store.clear_mergeable_prs(project);
    self.previous.remove(project);
    self.run_logs.remove(project);
    self.notified.remove(project);
    self.seeded_outages.remove(project);
    self.seed_pending.remove(project);
    self.deferred_lost.remove(project);
    self.unrecorded_lost.remove(project);
    self.store.reset_project(project);
    let mut targets: Vec<(&str, &str)> = vec![(server_id, authority_scope)];
    if let Some((ref prev_server, ref prev_scope)) = saved_scope {
      if (prev_server.as_str(), prev_scope.as_str()) != (server_id, authority_scope) {
        targets.push((prev_server.as_str(), prev_scope.as_str()));
      }
    }
    if let Some(ref prev_scope) = restored_scope {
      if !targets.iter().any(|&(s, sc)| s == server_id && sc == prev_scope.as_str()) {
        targets.push((server_id, prev_scope.as_str()));
      }
    }
    for (target_server, target_scope) in targets {
      if let Err(error) =
        crate::snapshot_store::delete_project_snapshot_scoped(&self.activity, target_server, target_scope, project)
      {
        tracing::warn!(
          server_id = %target_server,
          project = %project,
          error = %error,
          "リセット対象プロジェクトの永続化スナップショットを削除できませんでした。"
        );
      }
    }
  }
}

#[path = "poller_cycle.rs"]
mod cycle;

#[path = "poller_gh.rs"]
mod gh;

#[path = "poller_signature.rs"]
mod signature;

#[path = "poller_stop.rs"]
mod stop;

use signature::StoreSignature;
use stop::ReadTask;
pub use stop::{
  next_cycle_at, run_until_stop_deadline, run_until_stopped, CYCLE_GRACE, LAUNCHD_EXIT_TIMEOUT,
  RUNTIME_SHUTDOWN_TIMEOUT, STOP_DEADLINE,
};

/// 読み取り結果が古いかどうかを、書き込みの通し番号で判定する。
///
/// 読み取り開始時点の番号より現在の番号が進んでいたら、読み取りの途中で書き込みが
/// 成功しており、結果は書き込み前の状態を映している可能性があるため古いと判定します。
fn read_result_is_stale(write_sequence_at_start: u64, write_sequence_now: u64) -> bool {
  write_sequence_now > write_sequence_at_start
}

#[cfg(test)]
#[cfg(test)]
#[path = "poller_write_gate_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "poller_rebuild_tests.rs"]
mod rebuild_tests;
