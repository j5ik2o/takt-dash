//! 試作（#40。マージしない）：2 段の読み（全部読み・速い段）と、`.takt/tasks.yaml` の鍵で
//! `takt_list_tasks` を省く読み。
//!
//! - 速い段は前回のゴールの一覧・通知・`awaiting_merge_at` を使い、`takt_list_goals` と 通知の
//!   `takt_get_goal` を呼ばない。ゴールに属すタスクが変わった周期は、同じ周期で
//!   全部読みに上げる（#485 の設計の 1）。
//! - 鍵を使う読みは、速い段のときだけ、前回の snapshot の鍵と今の鍵が同じで、前回の鍵が
//!   「落ち着いていた」（読みの前の stat の時刻が mtime から 2 秒以上たっていた）ときに、
//!   `takt_list_tasks` を呼ばず前回のタスクを使う。全部読み（`intervalSeconds` ごと）は 必ず
//!   `takt_list_tasks` を呼ぶので、それが逃げ道になる。

use std::{
  os::unix::fs::MetadataExt,
  path::Path,
  time::{Duration, SystemTime, UNIX_EPOCH},
};

use chrono::Utc;

use super::{resolve_awaiting_merge_at, ToolError, ToolSetCore};
use crate::{
  model::{GoalEntry, ProjectSnapshot, TaskEntry, TaskStatus, TerminalReads},
  run_progress::RunLogHandle,
};

/// 鍵が落ち着いたとみなす、mtime から stat までの最短の間。git の racy-clean と同じ考えで、
/// mtime の粒度（HFS+ の 1 秒、FAT の 2 秒）の中で同じ大きさの上書きが続く場合を外す。
const SETTLE: Duration = Duration::from_secs(2);

/// 1 周期の読みの種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadScope {
  Full,
  Fast,
}

/// `.takt/tasks.yaml` の stat から作る鍵。takt は一時ファイルへ書いて rename で置き換える
/// （`writeAtomic`）ので、書くたびに inode が変わる。同じ inode への上書き（エディタなど）は
/// mtime・ctime・大きさで見る。ctime は mtime を戻す書き方（`cp -p`・`touch -r`）も拾う。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TasksFileKey {
  dev:      u64,
  ino:      u64,
  size:     u64,
  mtime_ns: i128,
  ctime_ns: i128,
}

/// snapshot と一緒に持つ鍵の記録。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TasksKeyRecord {
  key:     TasksFileKey,
  /// 読みの前の stat の時刻が、mtime から [`SETTLE`] 以上たっていたか。
  settled: bool,
}

/// tasks.yaml の鍵を読む。ファイルが無い・通常のファイルでない・読めないときは `None`
/// （そのときは省かない）。
pub fn capture_tasks_key(cwd: &Path) -> Option<TasksKeyRecord> {
  let path = cwd.join(".takt").join("tasks.yaml");
  let captured_at = SystemTime::now();
  let metadata = std::fs::symlink_metadata(&path).ok()?;
  if !metadata.file_type().is_file() {
    return None;
  }
  let mtime_ns = i128::from(metadata.mtime()) * 1_000_000_000 + i128::from(metadata.mtime_nsec());
  let ctime_ns = i128::from(metadata.ctime()) * 1_000_000_000 + i128::from(metadata.ctime_nsec());
  let now_ns = captured_at.duration_since(UNIX_EPOCH).ok()?.as_nanos() as i128;
  let newest_ns = mtime_ns.max(ctime_ns);
  let settled = now_ns - newest_ns >= SETTLE.as_nanos() as i128;
  Some(TasksKeyRecord {
    key: TasksFileKey { dev: metadata.dev(), ino: metadata.ino(), size: metadata.size(), mtime_ns, ctime_ns },
    settled,
  })
}

/// 試作の読みの結果。
#[derive(Debug)]
pub struct ScopedRead {
  pub snapshot:      ProjectSnapshot,
  /// 実際に読んだ種類。速い段から上げた周期は `Full`。
  pub read:          ReadScope,
  /// 速い段から全部読みに上げたか。
  pub upgraded:      bool,
  /// `takt_list_tasks` を鍵で省いたか。
  pub tasks_skipped: bool,
}

/// 速い段でゴールの一覧を読み直す要るか：ゴールに属すタスクが増えた・消えた・変わった、
/// または前回のゴールの一覧に無いゴールを指すタスクがある。`current_step` は run の進みで
/// 変わるので比べない。
fn goal_tasks_changed(prev: &ProjectSnapshot, tasks: &[TaskEntry]) -> bool {
  let shape = |list: &[TaskEntry]| {
    list
      .iter()
      .filter(|task| task.goal_id.is_some())
      .map(|task| {
        (
          task.name.clone(),
          task.goal_id.clone(),
          task.status,
          task.merge_task,
          task.started_at,
          task.completed_at,
          task.run_slug.clone(),
        )
      })
      .collect::<Vec<_>>()
  };
  if shape(&prev.tasks) != shape(tasks) {
    return true;
  }
  tasks
    .iter()
    .filter_map(|task| task.goal_id.as_ref())
    .any(|goal_id| !prev.goals.iter().any(|goal| &goal.goal_id == goal_id))
}

impl<'a> ToolSetCore<'a> {
  /// 試作の読み。`use_tasks_key` が真のとき、速い段で tasks.yaml の鍵が前回と同じなら
  /// `takt_list_tasks` を省く。
  pub async fn read_snapshot_scoped(
    &mut self,
    prev: Option<&ProjectSnapshot>,
    runs: &RunLogHandle,
    scope: ReadScope,
    use_tasks_key: bool,
  ) -> Result<ScopedRead, ToolError> {
    let observed_at = Utc::now();
    let prev_fast = match (scope, prev) {
      | (ReadScope::Fast, Some(snapshot)) => Some(snapshot),
      | _ => None,
    };
    let mut goals: Vec<GoalEntry> = match prev_fast {
      | Some(snapshot) => snapshot.goals.clone(),
      | None => self.list_goals().await?,
    };
    // 鍵は takt_list_tasks の前に取る。読みの途中で書かれたら、次の周期で鍵が違って読み直す。
    let before = if use_tasks_key { capture_tasks_key(&self.cwd) } else { None };
    let reusable = match (prev_fast, &before) {
      | (Some(snapshot), Some(now)) => snapshot
        .terminal_reads
        .tasks_key
        .as_ref()
        .filter(|recorded| recorded.settled && recorded.key == now.key)
        .map(|recorded| (snapshot.tasks.clone(), recorded.clone())),
      | _ => None,
    };
    let (mut tasks, tasks_key, tasks_skipped) = match reusable {
      | Some((tasks, recorded)) => (tasks, Some(recorded), true),
      | None => {
        let tasks = self.list_tasks().await?;
        let after = if use_tasks_key { capture_tasks_key(&self.cwd) } else { None };
        let key = match (before, after) {
          | (Some(before), Some(after)) if before.key == after.key => Some(before),
          | _ => None,
        };
        (tasks, key, false)
      },
    };
    let tasks_read_at = Utc::now();
    let mut read = scope;
    let mut upgraded = false;
    if let Some(snapshot) = prev_fast {
      if goal_tasks_changed(snapshot, &tasks) {
        goals = self.list_goals().await?;
        read = ReadScope::Full;
        upgraded = true;
      }
    }
    let (inquiries, questions_read) = self.list_all_inquiries(&goals, prev, observed_at).await?;
    let (notifications, notifications_read) = match (read, prev_fast) {
      | (ReadScope::Fast, Some(snapshot)) => {
        (snapshot.notifications.clone(), snapshot.terminal_reads.notifications.clone())
      },
      | _ => {
        let (notifications, awaiting_merge_at, notifications_read) = self.list_notifications(&goals, prev).await?;
        for goal in &mut goals {
          goal.awaiting_merge_at =
            resolve_awaiting_merge_at(goal, awaiting_merge_at.get(&goal.goal_id).copied(), &tasks, prev, tasks_read_at);
        }
        (notifications, notifications_read)
      },
    };
    let runs = self.get_running_runs(&tasks, prev, runs).await?;
    if tasks_skipped {
      // currentStep は run の meta.json から来る（tasks.yaml の外）。省いた周期は、この周期に
      // backend が保存場所から読んだ run の値で埋める。
      for task in tasks.iter_mut().filter(|task| task.status == TaskStatus::Running) {
        if let Some(run) =
          runs.iter().find(|run| Some(run.run_slug.as_str()) == task.run_slug.as_ref().map(|slug| slug.as_str()))
        {
          task.current_step = run.current_step.clone();
        }
      }
    }
    let known = prev.map(|snapshot| snapshot.proposals.as_slice()).unwrap_or_default();
    let proposals = match self.list_goal_registration_proposals(known).await {
      | Ok(entries) => entries,
      | Err(error) if matches!(error, ToolError::Parse(_)) || super::degrades_to_previous(&error) => {
        prev.map(|snapshot| snapshot.proposals.clone()).unwrap_or_default()
      },
      | Err(error) => return Err(error),
    };
    // 省いた周期は一覧の読みが無いので、補助の読みが時間切れになったら（takt-mcp が詰まって
    // いるかもしれない）成功として採らず、プロジェクトの失敗にする。
    if tasks_skipped && self.metrics.total_timeouts() > 0 {
      return Err(ToolError::Parse("試作：takt_list_tasks を省いた周期で補助の読みが時間切れになりました".to_owned()));
    }
    let terminal_reads = TerminalReads { questions: questions_read, notifications: notifications_read, tasks_key };
    Ok(ScopedRead {
      snapshot: ProjectSnapshot { goals, tasks, inquiries, runs, notifications, proposals, terminal_reads },
      read,
      upgraded,
      tasks_skipped,
    })
  }
}
