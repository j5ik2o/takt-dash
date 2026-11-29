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

fn key_of(metadata: &std::fs::Metadata, now_ns: i128) -> (FileKey, bool) {
  let mtime_ns = i128::from(metadata.mtime()) * 1_000_000_000 + i128::from(metadata.mtime_nsec());
  let ctime_ns = i128::from(metadata.ctime()) * 1_000_000_000 + i128::from(metadata.ctime_nsec());
  let settled = now_ns - mtime_ns.max(ctime_ns) >= SETTLE.as_nanos() as i128;
  (FileKey { dev: metadata.dev(), ino: metadata.ino(), size: metadata.size(), mtime_ns, ctime_ns }, settled)
}

fn capture_file_key(path: &Path, now_ns: i128) -> Option<(FileKey, bool)> {
  let metadata = std::fs::symlink_metadata(path).ok()?;
  if !metadata.file_type().is_file() {
    return None;
  }
  Some(key_of(&metadata, now_ns))
}

/// 開いた fd を fstat してから同じ fd を読む（stat と中身が同じ inode
/// のもの。中5）。シンボリックリンクは lstat で外し、開いた後の inode が lstat
/// と違えば（その間に置き換わった）読まない。
fn read_file_with_key(path: &Path) -> Option<(FileKey, bool, Vec<u8>)> {
  use std::io::Read;
  let link = std::fs::symlink_metadata(path).ok()?;
  if !link.file_type().is_file() {
    return None;
  }
  let mut file = std::fs::File::open(path).ok()?;
  let metadata = file.metadata().ok()?;
  if metadata.ino() != link.ino() {
    return None;
  }
  let (key, settled) = key_of(&metadata, now_ns()?);
  let mut content = Vec::with_capacity(metadata.size() as usize);
  file.read_to_end(&mut content).ok()?;
  Some((key, settled, content))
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
  let (key, settled, content) = read_file_with_key(&cwd.join(".takt").join("tasks.yaml"))?;
  Some(TasksKeyRecord { key, settled, content: content.into() })
}

/// goal.json の鍵の記録：ゴールの ID ごとの stat の鍵と、落ち着く前に取った goal.json の中身。
#[derive(Clone, PartialEq, Eq)]
pub struct GoalsKeyRecord {
  keys:      BTreeMap<String, Option<FileKey>>,
  /// 落ち着く前に取った goal.json の中身（次の周期は stat
  /// が同じなら中身を比べ、上げ直さない。軽3）。
  unsettled: BTreeMap<String, Arc<[u8]>>,
}

impl std::fmt::Debug for GoalsKeyRecord {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    f.debug_struct("GoalsKeyRecord").field("keys", &self.keys.len()).field("unsettled", &self.unsettled.len()).finish()
  }
}

/// `.takt/goals` の下のゴールの ID と goal.json の stat を集める。ディレクトリが無ければ空（takt の
/// `GoalStore.list` と同じ。軽1）。落ち着く前の goal.json は中身も読む。
fn capture_goals(cwd: &Path) -> Option<GoalsKeyRecord> {
  let root = cwd.join(".takt").join("goals");
  let now = now_ns()?;
  let mut keys = BTreeMap::new();
  let mut unsettled = BTreeMap::new();
  match std::fs::read_dir(&root) {
    | Err(error) if error.kind() == std::io::ErrorKind::NotFound => {},
    | Err(_) => return None,
    | Ok(entries) => {
      for entry in entries {
        let entry = entry.ok()?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = entry.path().join("goal.json");
        match capture_file_key(&path, now) {
          | Some((key, true)) => {
            keys.insert(name, Some(key));
          },
          | Some((_, false)) => {
            let (key, _, content) = read_file_with_key(&path)?;
            keys.insert(name.clone(), Some(key));
            unsettled.insert(name, content.into());
          },
          | None => {
            keys.insert(name, None);
          },
        }
      }
    },
  }
  Some(GoalsKeyRecord { keys, unsettled })
}

/// 記録と今の goal.json が同じか：stat の鍵がすべて同じで、落ち着く前に記録したものは中身も同じ。
fn goals_unchanged(recorded: &GoalsKeyRecord, now: &GoalsKeyRecord, cwd: &Path) -> bool {
  recorded.keys == now.keys
    && recorded.unsettled.iter().all(|(id, content)| {
      now.unsettled.get(id).map(|now| now == content).unwrap_or_else(|| {
        read_file_with_key(&cwd.join(".takt").join("goals").join(id).join("goal.json"))
          .is_some_and(|(_, _, now)| *now == **content)
      })
    })
}

/// tasks.yaml の項目の `name` の並び。takt の `stringifyYaml` の形（`tasks:` の下、2 字下げの `- `
/// で 項目が始まり、項目の直下の鍵は 4 字下げ。ブロックスカラーの本文は読み飛ばす）だけを読む。
fn local_task_names(content: &[u8]) -> Vec<(String, String)> {
  let text = String::from_utf8_lossy(content);
  let mut names = Vec::new();
  let mut current: (String, String) = Default::default();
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
        names.push(std::mem::take(&mut current));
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
    let value = value.trim_matches('"').trim_matches('\'').to_owned();
    match key.trim() {
      | "name" => current.0 = value,
      | "status" => current.1 = value,
      | _ => {},
    }
  }
  if in_entry {
    names.push(current);
  }
  names
}

fn task_status_name(status: TaskStatus) -> &'static str {
  match status {
    | TaskStatus::Pending => "pending",
    | TaskStatus::Running => "running",
    | TaskStatus::Completed => "completed",
    | TaskStatus::Failed => "failed",
    | TaskStatus::Exceeded => "exceeded",
    | TaskStatus::PrFailed => "pr_failed",
  }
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
  /// ローカルの写しと takt の答え（タスクの (name, status) の並び、ゴールの ID
  /// の集まり）が合わなかったか。
  pub local_mismatch: bool,
  /// 鍵を使えるか（ローカルの写しが読めて、合っている）。使えなければ poller
  /// は次の周期から全部読みにする。
  pub keys_usable:    bool,
  /// goal.json の鍵が変わったゴールの ID（gh の確かめを絞るため。中2）。
  pub changed_goals:  Vec<String>,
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
    let names: Vec<(String, String)> =
      tasks.iter().map(|task| (task.name.as_str().to_owned(), task_status_name(task.status).to_owned())).collect();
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
        | (Some(recorded), Some(now)) => goals_unchanged(recorded, now, &self.cwd),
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
          let (key, settled, content) = read_file_with_key(&path).or(Some((key, settled, Vec::new())))?;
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
    let previous_goals_key = prev.and_then(|snapshot| snapshot.terminal_reads.goals_key.clone());
    let changed_goals: Vec<String> = match (&previous_goals_key, &goals_before) {
      | (Some(recorded), Some(now)) => {
        now.keys.iter().filter(|(id, key)| recorded.keys.get(*id) != Some(*key)).map(|(id, _)| id.clone()).collect()
      },
      | _ => Vec::new(),
    };
    let goals_key = match prev_fast {
      // 速い段：変わっていない今の鍵に替える（落ち着く前の記録を、落ち着いた今の鍵で置き換える）。
      | Some(snapshot) => goals_before.clone().or_else(|| snapshot.terminal_reads.goals_key.clone()),
      | None => {
        let after = if use_keys { capture_goals(&self.cwd) } else { None };
        match (goals_before.clone(), after) {
          | (Some(before), Some(after)) if before.keys == after.keys => {
            // ゴールの ID の集まりが takt の答えと同じか（ローカルの写しの確かめ。軽2）。
            let local: std::collections::BTreeSet<&str> = after.keys.keys().map(String::as_str).collect();
            let answered: std::collections::BTreeSet<&str> = goals.iter().map(|goal| goal.goal_id.as_str()).collect();
            if local != answered {
              tracing::warn!(cwd = %self.cwd.display(), "試作：ローカルの goal.json の集まりと takt の答えのゴールが合いません。");
              local_mismatch = true;
              None
            } else {
              Some(after)
            }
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
      keys_usable: use_keys
        && !local_mismatch
        && goals_before.is_some()
        && std::fs::symlink_metadata(self.cwd.join(".takt").join("tasks.yaml")).is_ok_and(|m| m.file_type().is_file()),
      changed_goals,
    })
  }
}
