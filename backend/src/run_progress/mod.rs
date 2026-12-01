//! run の保存場所（[`crate::run_log`]）から読んだ記録を、run ごとに集計して保持する。
//!
//! 定期読み取りと run 詳細は、同じ run を何度も読みます。本体ログは読み取り層が前回の続きだけを
//! 返すため、step の記録と現在ステップの開始はこのモジュールの集計に積み上げ、読むたびに
//! 先頭から数え直しません。集計の規則は takt_get_run（takt の `readSessionPage`）と同じです。
//!
//! 読み取り層は同期の関数なので、非同期の文脈からは [`read_run`] などを通して `spawn_blocking`
//! の中で呼びます。
//!
//! 定期読み取りの取っ手は本体ログを先頭から読みます。run 詳細の取っ手は
//! [`InitialRead::Tail`] で末尾の一定量から読み始めます。そのため、本体ログが上限より大きい run を
//! 初めて開いたときは、ステップの記録と現在ステップの実行回数が末尾の範囲に含まれる分だけに
//! なります。読み位置を持った後は、どちらの取っ手も追記分だけを読みます。
//!
//! run 詳細の追記の配信（[`read_run_updates`]）のため、ログの行には通し番号を付け、行を初期化する
//! たびに世代（epoch）を変えます。取っ手はプロジェクトで1つを共有するため、読み位置ではなく、
//! 利用者が送る世代と番号で「前回の続き」を選びます。

use std::{
  sync::{
    atomic::{AtomicU64, Ordering},
    OnceLock,
  },
  time::{SystemTime, UNIX_EPOCH},
};

/// takt が既定で worktree を置く、プロジェクトの親ディレクトリの下の名前。
const WORKTREES_DIRECTORY: &str = "takt-worktrees";
/// 1プロジェクトで集計を保持する run の上限。takt の並列度（サーバーあたり数件）に対して十分に
/// 大きく、run 詳細を開いた run が増え続けても保持量が上限で止まるようにします。
const MAX_TRACKED_RUNS: usize = 32;
/// 一覧の run の要約に使う、タスクの本文の1行目の文字数の上限（takt と同じ）。
const TASK_SUMMARY_CHARS: usize = 80;
/// ログの末尾として保持する記録の件数。
const LOG_TAIL_RECORDS: usize = 20;
/// run 詳細の追記の配信のために、番号付きで保持する行の上限。画面が保持する行の上限と同じです。
/// 利用者の位置がこれより古い行を指すときは、続きを示せないため全体を置き換えます。
const LOG_UPDATE_BUFFER_RECORDS: usize = 200;

/// 世代の初期値はプロセスの開始時刻（ミリ秒）から作り、backend を起動し直しても前のプロセスの
/// 世代と重ならないようにします。
static EPOCH_BASE: OnceLock<u64> = OnceLock::new();
static NEXT_EPOCH: AtomicU64 = AtomicU64::new(0);

/// プロセスの中で重ならない新しい世代を返す。
fn fresh_epoch() -> u64 {
  let base = *EPOCH_BASE.get_or_init(|| {
    SystemTime::now()
      .duration_since(UNIX_EPOCH)
      .map(|elapsed| u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX))
      .unwrap_or_default()
  });
  base.saturating_add(NEXT_EPOCH.fetch_add(1, Ordering::Relaxed))
}

mod progress;
mod projects;
mod types;

pub(crate) use projects::worktrees_root;
pub use projects::ProjectRunLogs;
pub(crate) use types::{task_summary, varint_len};
pub use types::{
  LogCursor, LogLine, PublicRecord, PublicSource, PublicStepLog, RunLogView, RunReadFailure, RunUpdates, RunUpdatesV1,
};

pub use crate::run_log_handles::{
  forget_run_updates_v1, read_instruction_body, read_report_content, read_run, read_run_instructions, read_run_updates,
  read_run_updates_v1, retain_runs, run_log_handle, RunLogHandle, RunLogHandles,
};
