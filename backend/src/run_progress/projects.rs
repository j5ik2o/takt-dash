//! プロジェクト単位の集計の表。用途ごとに run の集計を保持し、保持の上限と
//! 閲覧保護を管理します。

use std::{
  collections::{BTreeMap, HashSet},
  path::{Path, PathBuf},
  sync::{atomic::AtomicBool, Arc, Mutex},
};

use super::{
  progress::RunProgress,
  types::{LogCursor, RunLogView, RunReadFailure, RunUpdates, RunUpdatesV1},
  MAX_TRACKED_RUNS, WORKTREES_DIRECTORY,
};
use crate::{
  domain::{RunSlug, ServerHost},
  run_files::unsupported::UnsupportedRunFileSource,
  run_log::InitialRead,
};

/// 1プロジェクトの run の集計。プロジェクトの cwd と、run ごとの集計を持ちます。
///
/// v0 と詳細が使う従来の集計と、v1（記録の窓）の集計は別の表で持ちます（issue #80 A1）。
/// 保持の上限は用途ごとに32件で、片方の読みがもう片方の窓を追い出すことはありません。
/// v1 の入場と lease は grpc 側が用途別の表に合わせて管理し、その保護対象を共有の
/// 集合で受け取って、追い出しと整理でも保護します。
#[derive(Debug)]
pub struct ProjectRunLogs {
  project_cwd:    PathBuf,
  worktrees_root: PathBuf,
  initial_read:   InitialRead,
  /// ローカルのファイルを読まない所属の直接読み元。`Local` なら `None` で、Remote /
  /// Unknown ではローカル I/O を行わず未対応を返して MCP 経路へ委ねます。
  unsupported:    Option<UnsupportedRunFileSource>,
  runs:           BTreeMap<RunSlug, RunProgress>,
  v1_runs:        BTreeMap<RunSlug, RunProgress>,
  read_sequence:  u64,
  /// v1 の閲覧保護の対象（grpc 側の入場・lease と共有する集合）。入っている run の
  /// v1 集計は、追い出しと整理の対象にしません。
  v1_protected:   Option<Arc<Mutex<HashSet<RunSlug>>>>,
}

/// takt が既定で worktree を置く場所（`<cwd>/../takt-worktrees`）。
pub(crate) fn worktrees_root(project_cwd: &Path) -> PathBuf {
  project_cwd.join("..").join(WORKTREES_DIRECTORY)
}

impl ProjectRunLogs {
  /// プロジェクトの cwd から、本体ログを先頭から読む集計を作る。worktree の置き場は takt
  /// の既定（`<cwd>/../takt-worktrees`）です。
  pub fn new(project_cwd: PathBuf) -> Self {
    Self::with_initial_read(project_cwd, InitialRead::Start)
  }

  /// 読み位置を持たない本体ログの読み始めを指定して集計を作る。
  pub fn with_initial_read(project_cwd: PathBuf, initial_read: InitialRead) -> Self {
    Self::with_local_readable(project_cwd, initial_read, true)
  }

  /// ローカルのファイルを読まない集計を作る。Remote / Unknown の所属で使い、
  /// どの読みもローカル I/O を行わず未対応（`Unsupported`）を返します。
  pub(crate) fn unsupported(project_cwd: PathBuf, initial_read: InitialRead, host: &ServerHost) -> Self {
    let mut logs = Self::with_local_readable(project_cwd, initial_read, false);
    logs.unsupported = Some(UnsupportedRunFileSource::new(host.clone()));
    logs
  }

  fn with_local_readable(project_cwd: PathBuf, initial_read: InitialRead, local_readable: bool) -> Self {
    let worktrees_root = worktrees_root(&project_cwd);
    ProjectRunLogs {
      project_cwd,
      worktrees_root,
      initial_read,
      unsupported: if local_readable { None } else { Some(UnsupportedRunFileSource::new(ServerHost::Unknown)) },
      runs: BTreeMap::new(),
      v1_runs: BTreeMap::new(),
      read_sequence: 0,
      v1_protected: None,
    }
  }

  /// 直接読みを断る所属のときの失敗。ローカルで読める所属では `None` です。
  fn unsupported_failure(&self) -> Option<RunReadFailure> {
    self.unsupported.as_ref().map(UnsupportedRunFileSource::read_failure)
  }

  /// v1 の閲覧保護の集合を取り付ける。既に取り付けてある場合はそのままにします。
  pub fn install_v1_protected(&mut self, protected: Arc<Mutex<HashSet<RunSlug>>>) {
    if self.v1_protected.is_none() {
      self.v1_protected = Some(protected);
    }
  }

  /// 現在の閲覧保護の写しを返す。取り付けてなければ空です。
  fn v1_protected_snapshot(&self) -> HashSet<RunSlug> {
    self
      .v1_protected
      .as_ref()
      .and_then(|protected| protected.lock().ok())
      .map(|protected| protected.clone())
      .unwrap_or_default()
  }

  /// run を読み、前回の続きを集計へ足して現在の状態を返す。
  pub fn read(&mut self, run_slug: &RunSlug) -> Result<RunLogView, RunReadFailure> {
    if let Some(failure) = self.unsupported_failure() {
      return Err(failure);
    }
    self.with_progress(run_slug, |progress| progress.read(run_slug))
  }

  /// run の追記分を読み、`after` の続きの行と活動の印を返す。集計の取り出し方と追い出しは
  /// [`ProjectRunLogs::read`] と同じです。
  pub fn read_updates(&mut self, run_slug: &RunSlug, after: Option<LogCursor>) -> Result<RunUpdates, RunReadFailure> {
    if let Some(failure) = self.unsupported_failure() {
      return Err(failure);
    }
    self.with_progress(run_slug, |progress| progress.read_updates(run_slug, after))
  }

  /// run の v1 の窓を読む。集計は v0・詳細とは別の表（用途ごとに上限32件）で持ち、
  /// 従来の読みに追い出されることはありません。閲覧保護中の窓は追い出しません。
  pub fn read_updates_v1(
    &mut self,
    run_slug: &RunSlug,
    after: Option<LogCursor>,
    guard: Option<Arc<AtomicBool>>,
  ) -> Result<RunUpdatesV1, RunReadFailure> {
    if let Some(failure) = self.unsupported_failure() {
      return Err(failure);
    }
    let protected = self.v1_protected_snapshot();
    let runs = std::mem::take(&mut self.v1_runs);
    let (result, runs) =
      self.with_progress_in(runs, run_slug, &protected, |progress| progress.read_updates_v1(run_slug, after, guard));
    self.v1_runs = runs;
    result
  }

  /// run の v1 の集計を捨てる。入場で退避が決まった窓の、次の読みを新しい世代で
  /// 始めさせるために使います。v0 と詳細の集計には触れません。
  pub fn forget_v1(&mut self, run_slug: &RunSlug) {
    self.v1_runs.remove(run_slug);
  }

  /// run の集計を取り出すか作り、最後に読んだ順を記録して `read` を呼ぶ。呼んだ後に、保持する
  /// run の上限を超えた分を、最後に読んだのが古い順に捨てる。
  fn with_progress<T>(&mut self, run_slug: &RunSlug, read: impl FnOnce(&mut RunProgress) -> T) -> T {
    let runs = std::mem::take(&mut self.runs);
    let (result, runs) = self.with_progress_in(runs, run_slug, &HashSet::new(), read);
    self.runs = runs;
    result
  }

  /// 指定した表の中で集計を取り出して読み、表ごとに上限を超えた分を古い順に捨てる。
  /// `protected` に入っている run は捨てず、捨てられるものが無ければ上限を超えたままにします。
  fn with_progress_in<T>(
    &mut self,
    mut runs: BTreeMap<RunSlug, RunProgress>,
    run_slug: &RunSlug,
    protected: &HashSet<RunSlug>,
    read: impl FnOnce(&mut RunProgress) -> T,
  ) -> (T, BTreeMap<RunSlug, RunProgress>) {
    self.read_sequence += 1;
    let sequence = self.read_sequence;
    let progress = runs
      .entry(run_slug.clone())
      .or_insert_with(|| RunProgress::new(self.project_cwd.clone(), self.worktrees_root.clone(), self.initial_read));
    progress.last_read = sequence;
    let result = read(progress);
    while runs.len() > MAX_TRACKED_RUNS {
      let Some(oldest) = runs
        .iter()
        .filter(|(run_slug, _)| !protected.contains(*run_slug))
        .min_by_key(|(_, progress)| progress.last_read)
        .map(|(run_slug, _)| run_slug.clone())
      else {
        break;
      };
      runs.remove(&oldest);
    }
    (result, runs)
  }

  /// 指定した run 以外の集計を捨てる。v1 の表にも同じく適用し、閲覧保護中の v1 の
  /// 窓は一覧に無くても捨てません。
  pub fn retain(&mut self, run_slugs: &[RunSlug]) {
    self.runs.retain(|run_slug, _| run_slugs.contains(run_slug));
    let protected = self.v1_protected_snapshot();
    self.v1_runs.retain(|run_slug, _| run_slugs.contains(run_slug) || protected.contains(run_slug));
  }
}
