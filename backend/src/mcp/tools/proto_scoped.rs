//! 試作（#40。マージしない）：2 段の読み（全部読み・速い段）と、`.takt/tasks.yaml`・
//! `.takt/goals/*/goal.json` の鍵で読みを省く・上げる読み。
//!
//! - 速い段は前回のゴールの一覧・通知・`awaiting_merge_at` を使い、`takt_list_goals` と通知の
//!   `takt_get_goal` を呼ばない。ゴールに属すタスクが変わった周期と、goal.json
//!   の鍵が変わった周期は、 同じ周期で全部読みに上げる。
//! - tasks.yaml は、stat の鍵が前回と同じで落ち着いていれば中身を読まずに省く。stat が違えば中身を
//!   読み、前回の中身とバイト列で同じなら省く（takt の空の claim は同じ中身を書き直す）。どちらでも
//!   なければ `takt_list_tasks` を呼ぶ。全部読みは必ず `takt_list_tasks` を呼ぶ（逃げ道）。

use std::{
  collections::BTreeMap,
  os::unix::fs::MetadataExt,
  path::Path,
  sync::Arc,
  time::{Duration, SystemTime, UNIX_EPOCH},
};

use chrono::Utc;

use super::{resolve_awaiting_merge_at, ToolError, ToolSetCore};
use crate::{
  model::{GoalEntry, ProjectSnapshot, TaskEntry, TaskStatus, TerminalReads},
  run_progress::RunLogHandle,
};

/// 鍵が落ち着いたとみなす、mtime・ctime から stat までの最短の間（git の racy-clean と同じ考え）。
const SETTLE: Duration = Duration::from_secs(2);

/// 1 周期の読みの種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadScope {
  Full,
  Fast,
}

/// ファイルの stat から作る鍵。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileKey {
  dev:      u64,
  ino:      u64,
  size:     u64,
  mtime_ns: i128,
  ctime_ns: i128,
}

fn capture_file_key(path: &Path, now_ns: i128) -> Option<(FileKey, bool)> {
  let metadata = std::fs::symlink_metadata(path).ok()?;
  if !metadata.file_type().is_file() {
    return None;
  }
  let mtime_ns = i128::from(metadata.mtime()) * 1_000_000_000 + i128::from(metadata.mtime_nsec());
  let ctime_ns = i128::from(metadata.ctime()) * 1_000_000_000 + i128::from(metadata.ctime_nsec());
  let settled = now_ns - mtime_ns.max(ctime_ns) >= SETTLE.as_nanos() as i128;
  Some((FileKey { dev: metadata.dev(), ino: metadata.ino(), size: metadata.size(), mtime_ns, ctime_ns }, settled))
}

fn now_ns() -> Option<i128> {
  Some(SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_nanos() as i128)
}

/// tasks.yaml の鍵の記録：stat の鍵と、そのときの中身。
#[derive(Clone, PartialEq, Eq)]
pub struct TasksKeyRecord {
  key:     FileKey,
  settled: bool,
  content: Arc<[u8]>,
}

impl std::fmt::Debug for TasksKeyRecord {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    f.debug_struct("TasksKeyRecord")
      .field("key", &self.key)
      .field("settled", &self.settled)
      .field("content_len", &self.content.len())
      .finish()
  }
}

/// stat を取ってから中身を読む。stat の後に置き換わっても、中身は rename
/// の前か後のどちらかの完全な版。
fn capture_tasks(cwd: &Path) -> Option<TasksKeyRecord> {
  let path = cwd.join(".takt").join("tasks.yaml");
  let (key, settled) = capture_file_key(&path, now_ns()?)?;
  let content: Arc<[u8]> = std::fs::read(&path).ok()?.into();
  Some(TasksKeyRecord { key, settled, content })
}

/// goal.json の鍵の記録：ゴールの ID ごとの stat の鍵。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoalsKeyRecord {
  keys:    BTreeMap<String, Option<FileKey>>,
  settled: bool,
}

/// `.takt/goals` の下のゴールの ID と goal.json の stat を集める。ディレクトリが無ければ空。
fn capture_goals(cwd: &Path) -> Option<GoalsKeyRecord> {
  let root = cwd.join(".takt").join("goals");
  let now = now_ns()?;
  let mut keys = BTreeMap::new();
  let mut settled = true;
  match std::fs::read_dir(&root) {
    | Err(error) if error.kind() == std::io::ErrorKind::NotFound => {},
    | Err(_) => return None,
    | Ok(entries) => {
      for entry in entries {
        let entry = entry.ok()?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let key = capture_file_key(&entry.path().join("goal.json"), now);
        settled &= key.as_ref().is_none_or(|(_, s)| *s);
        keys.insert(name, key.map(|(key, _)| key));
      }
    },
  }
  Some(GoalsKeyRecord { keys, settled })
}

/// tasks.yaml の項目の `name` の並び。takt の `stringifyYaml` の形（`tasks:` の下、2 字下げの `- `
/// で 項目が始まり、項目の直下の鍵は 4 字下げ。ブロックスカラーの本文は読み飛ばす）だけを読む。
fn local_task_names(content: &[u8]) -> Vec<String> {
  let text = String::from_utf8_lossy(content);
  let mut names = Vec::new();
  let mut current: Option<String> = None;
  let mut in_entry = false;
  let mut block: Option<usize> = None;
  for line in text.lines() {
    let indent = line.len() - line.trim_start().len();
    let trimmed = line.trim();
    if let Some(column) = block {
      if trimmed.is_empty() || indent > column {
        continue;
      }
      block = None;
    }
    let body = if indent == 2 && trimmed.starts_with("- ") {
      if in_entry {
        names.push(current.take().unwrap_or_default());
      }
      in_entry = true;
      &trimmed[2..]
    } else if in_entry && indent == 4 {
      trimmed
    } else {
      continue;
    };
    let Some((key, value)) = body.split_once(':') else {
      continue;
    };
    let value = value.trim();
    if matches!(value, "|" | "|-" | "|+" | ">" | ">-" | ">+") {
      block = Some(4);
      continue;
    }
    if key.trim() == "name" {
      current = Some(value.trim_matches('"').trim_matches('\'').to_owned());
    }
  }
  if in_entry {
    names.push(current.unwrap_or_default());
  }
  names
}

/// 試作の読みの結果。
#[derive(Debug)]
pub struct ScopedRead {
  pub snapshot:       ProjectSnapshot,
  /// 実際に読んだ種類。速い段から上げた周期は `Full`。
  pub read:           ReadScope,
  /// 速い段から全部読みに上げたか（ゴールに属すタスクの変化か goal.json の鍵の変化）。
  pub upgraded:       bool,
  /// そのうち goal.json の鍵で上げたか。
  pub goals_upgraded: bool,
  /// `takt_list_tasks` を省いたか。
  pub tasks_skipped:  bool,
  /// 省いたうち、stat は違ったが中身が同じだったか。
  pub content_skip:   bool,
  /// 省いた周期で補助の読みが時間切れになり、`takt_list_tasks` を読み直したか。
  pub forced_tasks:   bool,
  /// ローカルの tasks.yaml と takt の答えのタスク名が合わず、鍵を記録しなかったか。
  pub local_mismatch: bool,
}

/// 速い段でゴールの一覧を読み直す要るか：ゴールに属すタスクが増えた・消えた・変わった、
/// または前回のゴールの一覧に無いゴールを指すタスクがある。`current_step` は比べない。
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
  /// tasks.yaml を `takt_list_tasks`
  /// で読み、前後の中身が同じでタスク名がローカルの写しと合うときだけ 記録を返す。
  async fn read_tasks_recording(
    &mut self,
    use_keys: bool,
  ) -> Result<(Vec<TaskEntry>, Option<TasksKeyRecord>, bool), ToolError> {
    let before = if use_keys { capture_tasks(&self.cwd) } else { None };
    let tasks = self.list_tasks().await?;
    let after = if use_keys { capture_tasks(&self.cwd) } else { None };
    let Some((before, after)) = before.zip(after) else {
      return Ok((tasks, None, false));
    };
    if before.content != after.content {
      return Ok((tasks, None, false));
    }
    let names: Vec<String> = tasks.iter().map(|task| task.name.as_str().to_owned()).collect();
    if local_task_names(&after.content) != names {
      tracing::warn!(cwd = %self.cwd.display(), "試作：ローカルの tasks.yaml と takt の答えのタスク名が合いません。鍵を記録しません。");
      return Ok((tasks, None, true));
    }
    Ok((tasks, Some(after), false))
  }

  /// 試作の読み。`use_keys` が真のとき、tasks.yaml の鍵で省き、goal.json の鍵で上げる。
  pub async fn read_snapshot_scoped(
    &mut self,
    prev: Option<&ProjectSnapshot>,
    run_logs: &RunLogHandle,
    scope: ReadScope,
    use_keys: bool,
  ) -> Result<ScopedRead, ToolError> {
    let observed_at = Utc::now();
    let goals_before = if use_keys { capture_goals(&self.cwd) } else { None };
    let mut goals_upgraded = false;
    let mut prev_fast = match (scope, prev) {
      | (ReadScope::Fast, Some(snapshot)) => Some(snapshot),
      | _ => None,
    };
    if let (Some(snapshot), true) = (prev_fast, use_keys) {
      let same = match (&snapshot.terminal_reads.goals_key, &goals_before) {
        | (Some(recorded), Some(now)) => recorded.settled && recorded.keys == now.keys,
        | _ => false,
      };
      if !same {
        prev_fast = None;
        goals_upgraded = true;
      }
    }
    let mut goals: Vec<GoalEntry> = match prev_fast {
      | Some(snapshot) => snapshot.goals.clone(),
      | None => self.list_goals().await?,
    };
    // tasks.yaml：stat が同じで落ち着いていれば中身を読まずに、中身が同じなら takt を呼ばずに省く。
    let reusable = match (prev_fast.or(if goals_upgraded { prev } else { None }), use_keys) {
      | (Some(snapshot), true) if scope == ReadScope::Fast => {
        snapshot.terminal_reads.tasks_key.as_ref().and_then(|recorded| {
          let path = self.cwd.join(".takt").join("tasks.yaml");
          let (key, settled) = capture_file_key(&path, now_ns()?)?;
          if recorded.settled && recorded.key == key {
            return Some((snapshot.tasks.clone(), recorded.clone(), false));
          }
          let content = std::fs::read(&path).ok()?;
          (*recorded.content == *content)
            .then(|| (snapshot.tasks.clone(), TasksKeyRecord { key, settled, content: recorded.content.clone() }, true))
        })
      },
      | _ => None,
    };
    let mut local_mismatch = false;
    let (mut tasks, mut tasks_key, mut tasks_skipped, content_skip) = match reusable {
      | Some((tasks, recorded, by_content)) => (tasks, Some(recorded), true, by_content),
      | None => {
        let (tasks, key, mismatch) = self.read_tasks_recording(use_keys).await?;
        local_mismatch = mismatch;
        (tasks, key, false, false)
      },
    };
    let tasks_read_at = Utc::now();
    let mut read = if prev_fast.is_some() { ReadScope::Fast } else { ReadScope::Full };
    let mut upgraded = goals_upgraded && scope == ReadScope::Fast;
    if let Some(snapshot) = prev_fast {
      if goal_tasks_changed(snapshot, &tasks) {
        goals = self.list_goals().await?;
        read = ReadScope::Full;
        upgraded = true;
        prev_fast = None;
      }
    }
    let (inquiries, questions_read) = self.list_all_inquiries(&goals, prev, observed_at).await?;
    let (notifications, notifications_read) = match prev_fast {
      | Some(snapshot) => (snapshot.notifications.clone(), snapshot.terminal_reads.notifications.clone()),
      | None => {
        let (notifications, awaiting_merge_at, notifications_read) = self.list_notifications(&goals, prev).await?;
        for goal in &mut goals {
          goal.awaiting_merge_at =
            resolve_awaiting_merge_at(goal, awaiting_merge_at.get(&goal.goal_id).copied(), &tasks, prev, tasks_read_at);
        }
        (notifications, notifications_read)
      },
    };
    // goal.json の鍵：全部読みの前後で同じなら記録する。速い段は前回の記録を持ち越す。
    let goals_key = match prev_fast {
      | Some(snapshot) => snapshot.terminal_reads.goals_key.clone(),
      | None => {
        let after = if use_keys { capture_goals(&self.cwd) } else { None };
        match (goals_before, after) {
          | (Some(before), Some(after)) if before.keys == after.keys => {
            Some(GoalsKeyRecord { settled: before.settled && after.settled, ..after })
          },
          | _ => None,
        }
      },
    };
    let mut runs = self.get_running_runs(&tasks, prev, run_logs).await?;
    let known = prev.map(|snapshot| snapshot.proposals.as_slice()).unwrap_or_default();
    let proposals = match self.list_goal_registration_proposals(known).await {
      | Ok(entries) => entries,
      | Err(error) if matches!(error, ToolError::Parse(_)) || super::degrades_to_previous(&error) => {
        prev.map(|snapshot| snapshot.proposals.clone()).unwrap_or_default()
      },
      | Err(error) => return Err(error),
    };
    // 省いた周期で補助の読みが時間切れになったら、takt_list_tasks をこの周期に読む。読めれば
    // 省かなかった周期と同じく縮退して採用し、読めなければ今と同じくプロジェクトの失敗。
    let mut forced_tasks = false;
    if tasks_skipped && self.metrics.total_timeouts() > 0 {
      tasks = self.list_tasks().await?;
      tasks_key = None;
      tasks_skipped = false;
      forced_tasks = true;
      runs = self.get_running_runs(&tasks, prev, run_logs).await?;
    }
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
    let terminal_reads =
      TerminalReads { questions: questions_read, notifications: notifications_read, tasks_key, goals_key };
    Ok(ScopedRead {
      snapshot: ProjectSnapshot { goals, tasks, inquiries, runs, notifications, proposals, terminal_reads },
      read,
      upgraded,
      goals_upgraded: goals_upgraded && scope == ReadScope::Fast,
      tasks_skipped,
      content_skip: content_skip && tasks_skipped,
      forced_tasks,
      local_mismatch,
    })
  }
}
