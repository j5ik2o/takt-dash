//! 集計の取っ手と、非同期の処理から読み取り層を呼ぶ入口。
//!
//! 取っ手はプロジェクトごとに集計（[`ProjectRunLogs`]）を共有し、読み取りは
//! `spawn_blocking` で別スレッドへ移してから行います。

use std::{
  borrow::Borrow,
  collections::{BTreeMap, HashSet},
  path::{Path, PathBuf},
  sync::{Arc, Mutex},
};

use crate::{
  domain::{InstructionId, ReportFilename, RunSlug, ServerHost},
  run_log::{self, ContentRead, InitialRead, Instruction, InstructionsRead, RunLocation, RunLogReader},
  run_progress::{worktrees_root, LogCursor, ProjectRunLogs, RunLogView, RunReadFailure, RunUpdates, RunUpdatesV1},
};

/// 非同期の処理から共有する、1プロジェクトの集計の取っ手。
pub type RunLogHandle = Arc<Mutex<ProjectRunLogs>>;

/// プロジェクトの cwd から取っ手を作る。
pub fn run_log_handle(project_cwd: PathBuf) -> RunLogHandle {
  Arc::new(Mutex::new(ProjectRunLogs::new(project_cwd)))
}

/// プロジェクトごとの集計の取っ手と、それぞれを作ったときの cwd。
///
/// 取っ手は作ったときの cwd の保存場所だけを読むため、cwd が変わったプロジェクトは作り直します。
/// Poller と GetRunDetail のサービスは、それぞれ自分の表を持ちます。既定の表は本体ログを先頭から
/// 読み、run 詳細の表は [`RunLogHandles::with_initial_read`] で末尾から読みます。
#[derive(Debug)]
pub struct RunLogHandles<K> {
  handles:      BTreeMap<K, (PathBuf, ServerHost, u64, RunLogHandle)>,
  initial_read: InitialRead,
}

impl<K> Default for RunLogHandles<K> {
  fn default() -> Self {
    Self::with_initial_read(InitialRead::Start)
  }
}

impl<K> RunLogHandles<K> {
  /// 作る取っ手が、読み位置を持たない本体ログを `initial_read` に従って読む表を作る。
  pub fn with_initial_read(initial_read: InitialRead) -> Self {
    RunLogHandles { handles: BTreeMap::new(), initial_read }
  }
}

impl<K: Ord + Clone> RunLogHandles<K> {
  /// プロジェクトの取っ手を返す。初めてのプロジェクトと、cwd が変わったプロジェクトは作り直します。
  pub fn handle_for(&mut self, key: &K, cwd: &Path) -> RunLogHandle {
    self.handle_for_host(key, cwd, &ServerHost::Local)
  }

  /// 所属を指定してプロジェクトの取っ手を返す。所属が変わったプロジェクトは作り直し、
  /// Remote / Unknown ではローカルのファイルを読まない取っ手にします。
  pub fn handle_for_host(&mut self, key: &K, cwd: &Path, host: &ServerHost) -> RunLogHandle {
    self.handle_for_host_generation(key, cwd, host, 0)
  }

  /// 所属と世代番号を指定してプロジェクトの取っ手を返す。`Local → Remote → Local` の
  /// 往復でも世代番号の違いで旧取っ手を破棄します（issue #281 設計書 §3.3）。
  pub fn handle_for_host_generation(
    &mut self,
    key: &K,
    cwd: &Path,
    host: &ServerHost,
    generation: u64,
  ) -> RunLogHandle {
    match self.handles.get(key) {
      | Some((known_cwd, known_host, known_generation, handle))
        if known_cwd == cwd && known_host == host && *known_generation == generation =>
      {
        handle.clone()
      },
      | _ => {
        let logs = if host.is_local() {
          ProjectRunLogs::with_initial_read(cwd.to_path_buf(), self.initial_read)
        } else {
          ProjectRunLogs::unsupported(cwd.to_path_buf(), self.initial_read, host)
        };
        let handle = Arc::new(Mutex::new(logs));
        self.handles.insert(key.clone(), (cwd.to_path_buf(), host.clone(), generation, handle.clone()));
        handle
      },
    }
  }

  /// プロジェクトの取っ手を捨てる。
  pub fn remove<Q>(&mut self, key: &Q)
  where
    K: Borrow<Q>,
    Q: Ord + ?Sized, {
    self.handles.remove(key);
  }

  /// `keep` が真のプロジェクトの取っ手だけを残す。
  pub fn retain(&mut self, mut keep: impl FnMut(&K) -> bool) {
    self.handles.retain(|key, _| keep(key));
  }
}

/// 読み取り層を別スレッドで呼び、run を読む。
pub async fn read_run(handle: &RunLogHandle, run_slug: RunSlug) -> Result<RunLogView, RunReadFailure> {
  let handle = handle.clone();
  tokio::task::spawn_blocking(move || {
    let mut logs =
      handle.lock().map_err(|error| RunReadFailure::Unreadable(format!("集計を取得できません: {error}")))?;
    logs.read(&run_slug)
  })
  .await
  .map_err(|error| RunReadFailure::Unreadable(format!("読み取りのスレッドが終了しました: {error}")))?
}

/// 読み取り層を別スレッドで呼び、run 詳細の追記分を読む。
pub async fn read_run_updates(
  handle: &RunLogHandle,
  run_slug: RunSlug,
  after: Option<LogCursor>,
) -> Result<RunUpdates, RunReadFailure> {
  let handle = handle.clone();
  tokio::task::spawn_blocking(move || {
    let mut logs =
      handle.lock().map_err(|error| RunReadFailure::Unreadable(format!("集計を取得できません: {error}")))?;
    logs.read_updates(&run_slug, after)
  })
  .await
  .map_err(|error| RunReadFailure::Unreadable(format!("読み取りのスレッドが終了しました: {error}")))?
}

/// 読み取り層を別スレッドで呼び、run の v1 の窓を読む。閲覧保護の集合があれば、
/// 集計へ取り付けてから読みます。待ち手の印が渡され、それが消えていたら、読みは
/// 実行の順番が来ても集計へ触れずに終わります（最後の待ち手が離れた後の読みと
/// 採用を抑止します）。退避の判定が渡されたら、集計の鍵の中で、読み始める前に
/// 退避の鍵を受け取り、退避が決まっていた集計を捨ててから読みます。同時に再入場
/// した読みは、退避後の同じ集計を共有します。
pub async fn read_run_updates_v1(
  handle: &RunLogHandle,
  run_slug: RunSlug,
  after: Option<LogCursor>,
  protected: Option<Arc<Mutex<HashSet<RunSlug>>>>,
  guard: Option<Arc<std::sync::atomic::AtomicBool>>,
  retirement: Option<Box<dyn FnOnce() -> bool + Send>>,
) -> Result<RunUpdatesV1, RunReadFailure> {
  let handle = handle.clone();
  tokio::task::spawn_blocking(move || {
    if guard.as_ref().is_some_and(|active| !active.load(std::sync::atomic::Ordering::SeqCst)) {
      return Err(RunReadFailure::Unreadable("待ち手が離れたため読みを取りやめました".to_owned()));
    }
    let mut logs =
      handle.lock().map_err(|error| RunReadFailure::Unreadable(format!("集計を取得できません: {error}")))?;
    // ロックの待ちの間に最後の待ち手が離れた場合は、退避の消費も保護の
    // 取り付けも読みもせずに終わります。期限の経過も、入場の印が要求の
    // 打ち切りと連動して消えるため、この確認に含まれます。
    if guard.as_ref().is_some_and(|active| !active.load(std::sync::atomic::Ordering::SeqCst)) {
      return Err(RunReadFailure::Unreadable("待ち手が離れたため読みを取りやめました".to_owned()));
    }
    if retirement.is_some_and(|take| take()) {
      logs.forget_v1(&run_slug);
    }
    if let Some(protected) = protected {
      logs.install_v1_protected(protected);
    }
    logs.read_updates_v1(&run_slug, after, guard)
  })
  .await
  .map_err(|error| RunReadFailure::Unreadable(format!("読み取りのスレッドが終了しました: {error}")))?
}

/// 別スレッドで、指定した run の v1 の集計を捨てる。入場で退避が決まった窓の
/// 次の読みを、新しい世代で始めさせるために使います。
pub async fn forget_run_updates_v1(handle: &RunLogHandle, run_slug: RunSlug) {
  let handle = handle.clone();
  let result = tokio::task::spawn_blocking(move || {
    let mut logs = handle.lock().map_err(|error| format!("集計を取得できません: {error}"))?;
    logs.forget_v1(&run_slug);
    Ok::<(), String>(())
  })
  .await
  .map_err(|error| format!("整理のスレッドが終了しました: {error}"))
  .and_then(|result| result);
  if let Err(error) = result {
    tracing::warn!(error = %error, "run の v1 集計の破棄を完了できませんでした。");
  }
}

/// 別スレッドで、指定した run 以外の集計を捨てる。
pub async fn retain_runs(handle: &RunLogHandle, run_slugs: Vec<RunSlug>) {
  let handle = handle.clone();
  let result = tokio::task::spawn_blocking(move || {
    let mut logs = handle.lock().map_err(|error| format!("集計を取得できません: {error}"))?;
    logs.retain(&run_slugs);
    Ok::<(), String>(())
  })
  .await
  .map_err(|error| format!("整理のスレッドが終了しました: {error}"))
  .and_then(|result| result);
  if let Err(error) = result {
    tracing::warn!(error = %error, "run の集計の整理を完了できませんでした。");
  }
}

/// 別スレッドで run の場所を解決し、`reports/` の下のレポートの本文を先頭から `max_bytes`
/// まで読む。
pub async fn read_report_content(
  project_cwd: PathBuf,
  run_slug: RunSlug,
  filename: ReportFilename,
  max_bytes: u64,
) -> Result<ContentRead, RunReadFailure> {
  tokio::task::spawn_blocking(move || {
    let reader = RunLogReader::new(project_cwd.clone(), worktrees_root(&project_cwd));
    match reader.resolve(&run_slug) {
      | RunLocation::Found(run_dir) => Ok(run_log::read_report(&run_dir, &filename, max_bytes)),
      | RunLocation::Missing => Err(RunReadFailure::Missing),
      | RunLocation::NotListed => Err(RunReadFailure::NotListed),
      | RunLocation::Unreadable(reason) => Err(RunReadFailure::Unreadable(reason)),
      | RunLocation::Rejected(reason) => Err(RunReadFailure::Rejected(reason)),
    }
  })
  .await
  .map_err(|error| RunReadFailure::Unreadable(format!("読み取りのスレッドが終了しました: {error}")))?
}

/// 別スレッドで、プロジェクト側の `interventions.jsonl` から run の指示書を読む。
pub async fn read_run_instructions(
  project_cwd: PathBuf,
  run_slug: RunSlug,
) -> Result<Vec<Instruction>, RunReadFailure> {
  tokio::task::spawn_blocking(move || match run_log::read_instructions(&project_cwd, &run_slug) {
    | InstructionsRead::Found(instructions) => Ok(instructions),
    | InstructionsRead::Unreadable(reason) => Err(RunReadFailure::Unreadable(reason)),
  })
  .await
  .map_err(|error| RunReadFailure::Unreadable(format!("読み取りのスレッドが終了しました: {error}")))?
}

/// 別スレッドで、プロジェクト側の `interventions.jsonl` から指定した ID の指示書の本文を、先頭から
/// `max_bytes` まで読む。
///
/// レポートの読み取り（[`read_report_content`]）と同じく、run の保存場所を解決できない
/// （対応表に無い・対応表を読めない）場合は失敗として返し、呼び出し側が takt_get_run へ
/// 切り替えられるようにします。
pub async fn read_instruction_body(
  project_cwd: PathBuf,
  run_slug: RunSlug,
  instruction_id: InstructionId,
  max_bytes: u64,
) -> Result<ContentRead, RunReadFailure> {
  tokio::task::spawn_blocking(move || {
    let reader = RunLogReader::new(project_cwd.clone(), worktrees_root(&project_cwd));
    match reader.resolve(&run_slug) {
      | RunLocation::NotListed => Err(RunReadFailure::NotListed),
      | RunLocation::Unreadable(reason) => Err(RunReadFailure::Unreadable(reason)),
      | _ => Ok(run_log::read_instruction_content(&project_cwd, &run_slug, instruction_id, max_bytes)),
    }
  })
  .await
  .map_err(|error| RunReadFailure::Unreadable(format!("読み取りのスレッドが終了しました: {error}")))?
}
