//! #40「読みを減らす PR」10：`.takt/tasks.yaml` と `.takt/goals/*/goal.json` の鍵。
//!
//! 鍵は stat の 5 成分（dev・ino・size・mtime_ns・ctime_ns）と中身のバイト列です。
//! stat を取ってから中身を読むときは、開いた fd を fstat して同じ fd から読み、
//! stat と中身が同じ inode のものになるようにします（設計 10 の規則 4・5）。

use std::{
  collections::BTreeMap,
  os::unix::fs::MetadataExt,
  path::Path,
  sync::Arc,
  time::{Duration, SystemTime, UNIX_EPOCH},
};

use crate::model::TaskStatus;

/// stat の 5 成分を取り出す関数。試験は粗い刻みを作るために差し替えます
/// （`Poller::with_file_key`）。返す順は `dev, ino, size, mtime_ns, ctime_ns` です。
pub type FileKeyFn = fn(&std::fs::Metadata) -> (u64, u64, u64, i128, i128);

/// 実際の stat から 5 成分を取り出す既定の関数。
pub fn default_file_key(metadata: &std::fs::Metadata) -> (u64, u64, u64, i128, i128) {
  let mtime_ns = i128::from(metadata.mtime()) * 1_000_000_000 + i128::from(metadata.mtime_nsec());
  let ctime_ns = i128::from(metadata.ctime()) * 1_000_000_000 + i128::from(metadata.ctime_nsec());
  (metadata.dev(), metadata.ino(), metadata.size(), mtime_ns, ctime_ns)
}

/// ファイルの stat から作る鍵。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileKey {
  pub dev:      u64,
  pub ino:      u64,
  pub size:     u64,
  pub mtime_ns: i128,
  pub ctime_ns: i128,
}

fn now_ns() -> Option<i128> {
  Some(SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_nanos() as i128)
}

fn key_and_settled(metadata: &std::fs::Metadata, file_key: FileKeyFn, settle: Duration) -> (FileKey, bool) {
  let (dev, ino, size, mtime_ns, ctime_ns) = file_key(metadata);
  let key = FileKey { dev, ino, size, mtime_ns, ctime_ns };
  let settled = now_ns().is_some_and(|now| now - mtime_ns.max(ctime_ns) >= settle.as_nanos() as i128);
  (key, settled)
}

/// パスの stat の鍵を取る。通常のファイルでない・無い・読めないときは `None` です。
pub fn capture_file_key(path: &Path, file_key: FileKeyFn, settle: Duration) -> Option<(FileKey, bool)> {
  let metadata = std::fs::symlink_metadata(path).ok()?;
  if !metadata.file_type().is_file() {
    return None;
  }
  Some(key_and_settled(&metadata, file_key, settle))
}

/// 開いた fd を fstat してから同じ fd を読む。シンボリックリンクは lstat で外し、
/// 開いた後の inode が lstat と違えば（その間に置き換わった）読まない。
pub fn read_file_with_key(path: &Path, file_key: FileKeyFn, settle: Duration) -> Option<(FileKey, bool, Vec<u8>)> {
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
  let (key, settled) = key_and_settled(&metadata, file_key, settle);
  let mut content = Vec::with_capacity(metadata.size() as usize);
  file.read_to_end(&mut content).ok()?;
  Some((key, settled, content))
}

/// tasks.yaml の鍵の記録：stat の鍵・落ち着いたか・そのときの中身。
#[derive(Clone, PartialEq, Eq)]
pub struct TasksKeyRecord {
  pub key:     FileKey,
  pub settled: bool,
  pub content: Arc<[u8]>,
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

/// `.takt/tasks.yaml` の鍵と中身を取る。
pub fn capture_tasks(cwd: &Path, file_key: FileKeyFn, settle: Duration) -> Option<TasksKeyRecord> {
  let (key, settled, content) = read_file_with_key(&cwd.join(".takt").join("tasks.yaml"), file_key, settle)?;
  Some(TasksKeyRecord { key, settled, content: content.into() })
}

/// goal.json の鍵の記録：ゴールの ID ごとの stat の鍵と、落ち着く前に取った goal.json の中身。
#[derive(Clone, PartialEq, Eq)]
pub struct GoalsKeyRecord {
  pub keys:      BTreeMap<String, Option<FileKey>>,
  /// 落ち着く前に取った goal.json の中身（次の周期は stat が同じなら中身を比べ、
  /// 同じなら上げ直さない）。
  pub unsettled: BTreeMap<String, Arc<[u8]>>,
}

impl std::fmt::Debug for GoalsKeyRecord {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    f.debug_struct("GoalsKeyRecord").field("keys", &self.keys.len()).field("unsettled", &self.unsettled.len()).finish()
  }
}

/// `.takt/goals` の下のゴールの ID と goal.json の stat を集める。ディレクトリが
/// 無ければ空（takt の `GoalStore.list` と同じ）。ディレクトリはあるが読めないときは
/// `None` です。落ち着く前の goal.json は中身も読む。
pub fn capture_goals(cwd: &Path, file_key: FileKeyFn, settle: Duration) -> Option<GoalsKeyRecord> {
  let root = cwd.join(".takt").join("goals");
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
        match capture_file_key(&path, file_key, settle) {
          | Some((key, true)) => {
            keys.insert(name, Some(key));
          },
          | Some((_, false)) => {
            let (key, _, content) = read_file_with_key(&path, file_key, settle)?;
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

/// 記録と今の goal.json が同じか：stat の鍵がすべて同じで、落ち着く前に記録した
/// ものは中身も同じ。
pub fn goals_unchanged(
  recorded: &GoalsKeyRecord,
  now: &GoalsKeyRecord,
  cwd: &Path,
  file_key: FileKeyFn,
  settle: Duration,
) -> bool {
  recorded.keys == now.keys
    && recorded.unsettled.iter().all(|(id, content)| {
      now.unsettled.get(id).map(|current| current == content).unwrap_or_else(|| {
        read_file_with_key(&cwd.join(".takt").join("goals").join(id).join("goal.json"), file_key, settle)
          .is_some_and(|(_, _, current)| *current == **content)
      })
    })
}

/// tasks.yaml の項目の `(name, status)` の並び。takt の `stringifyYaml` の形
/// （`tasks:` の下、2 字下げの `- ` で項目が始まり、項目の直下の鍵は 4 字下げ。
/// ブロックスカラーの本文は読み飛ばす）だけを読む。
pub fn local_task_names(content: &[u8]) -> Vec<(String, String)> {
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

/// タスクの状態を tasks.yaml の文字列へ写す。
pub fn task_status_name(status: TaskStatus) -> &'static str {
  match status {
    | TaskStatus::Pending => "pending",
    | TaskStatus::Running => "running",
    | TaskStatus::Completed => "completed",
    | TaskStatus::Failed => "failed",
    | TaskStatus::Exceeded => "exceeded",
    | TaskStatus::PrFailed => "pr_failed",
  }
}
