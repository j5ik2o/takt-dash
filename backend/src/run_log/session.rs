//! セッションログの読み取り。
//!
//! `logs/` の付随ファイルと `logs/phase1-execution/` のセッションログを追記読みし、
//! 活動の印と、v1 の窓へ取り込む記録を返します。読み位置は reader の中だけで保持します。

use std::{
  fs::{self, File},
  io::{BufRead, BufReader, Seek, SeekFrom},
  os::unix::fs::MetadataExt,
  path::{Path, PathBuf},
};

use chrono::{DateTime, Utc};
use serde_json::Value;

use super::{
  contained_dir, public_tool_name, regular_files, sanitize, Cursor, RunLogReader, SessionActivity, SessionFileState,
  LOGS_DIRECTORY, PHASE1_DIRECTORY, SESSION_LOG_SIDECAR_SUFFIXES, TOOL_USE_MARKER,
};

/// 付随・セッションの入口から読んだ公開記録1件（issue #80 A1）。
#[derive(Debug, Clone)]
pub struct SessionRecord {
  /// 公開射影済みの記録。
  pub record:   Value,
  /// 入口（付随は `body`、phase1-execution は `session`）。
  pub source:   &'static str,
  /// run ディレクトリからの相対名。
  pub filename: String,
}

/// 付随・セッション記録の追記読み1回分（issue #80 A1）。
#[derive(Debug, Clone)]
pub struct SessionRecordBatch {
  /// 公開射影済みの記録。
  pub records: Vec<SessionRecord>,
  /// 解釈できずに飛ばした行の件数。
  pub skipped: usize,
}

/// 付随・セッション記録の1回の読みで消費する行バイトの総上限（issue #80 A1）。
/// 超える分は読み位置を残して次回へ回します。
const SESSION_BATCH_MAX_BYTES: u64 = 1024 * 1024;

/// 解釈する1行の上限（issue #80 A1）。これより長い行は解釈せずに飛ばします。
const SESSION_LINE_MAX_BYTES: usize = 1024 * 1024;

impl RunLogReader {
  /// `logs/phase1-execution/` のセッションログを追記読みし、活動の印を返す。
  ///
  /// ファイルごとに読んだ位置と件数を持ち、追記分だけを数えます。書きかけの最終行は数えず、
  /// 置き換わったか縮小したファイルは先頭から数え直します。消えたファイルの件数は捨てます。
  /// 本体ログの読み位置には触れません。
  pub fn read_session_activity(&mut self, run_dir: &Path) -> SessionActivity {
    let phase1_dir = contained_dir(run_dir, &Path::new(LOGS_DIRECTORY).join(PHASE1_DIRECTORY));
    let files = phase1_dir.as_deref().map(regular_files).unwrap_or_default();
    if let Ok(root) = fs::canonicalize(run_dir) {
      self.sessions.retain(|path, _| !path.starts_with(&root) || files.contains(path));
    }

    let mut activity = SessionActivity::default();
    let mut latest_tool_modified: Option<DateTime<Utc>> = None;
    for path in files {
      let Ok(metadata) = fs::metadata(&path) else {
        continue;
      };
      let modified = metadata.modified().ok().map(DateTime::<Utc>::from);
      let state = match self.sessions.remove(&path) {
        | Some(state) if state.inode == metadata.ino() && metadata.len() >= state.offset => state,
        | _ => SessionFileState { offset: 0, inode: metadata.ino(), tool_uses: 0, last_tool: None },
      };
      let state = read_session_file(&path, state);
      activity.tool_use_count += state.tool_uses;
      if let Some(modified) = modified {
        activity.updated_at = Some(activity.updated_at.map_or(modified, |current| current.max(modified)));
      }
      if let Some(tool) = &state.last_tool {
        let newer = match (latest_tool_modified, modified) {
          | (None, _) => true,
          | (Some(current), Some(modified)) => modified >= current,
          | (Some(_), None) => false,
        };
        if newer {
          activity.latest_tool = Some(tool.clone());
          latest_tool_modified = modified;
        }
      }
      self.sessions.insert(path, state);
    }
    activity
  }

  /// 付随ファイル（`logs/` の provider・usage）と `logs/phase1-execution/` のセッション
  /// ファイルから、前回読んだ位置より後の記録を公開射影済みで返す（issue #80 A1）。
  ///
  /// 活動の読み取り（[`RunLogReader::read_session_activity`]）とは別の読み位置を持ち、
  /// 互いの読み進みには影響しません。書きかけの最終行は次回へ残し、置き換わったか
  /// 縮小したファイルは先頭から読み直します。消えたファイルの読み位置は捨てます。
  /// 1回の読みで消費する行バイトには総上限があり、超える分は読み位置を残して次回へ
  /// 回します。解釈できない行と上限より長い行は、飛ばした件数として数えます。
  pub fn read_session_records(&mut self, run_dir: &Path) -> SessionRecordBatch {
    let mut targets: Vec<(PathBuf, &'static str)> = Vec::new();
    if let Some(logs_dir) = contained_dir(run_dir, Path::new(LOGS_DIRECTORY)) {
      for path in regular_files(&logs_dir) {
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
          continue;
        };
        let sidecar = SESSION_LOG_SIDECAR_SUFFIXES
          .iter()
          .any(|suffix| name.ends_with(suffix) && *suffix != "-otel-session-shadow.jsonl");
        if sidecar {
          targets.push((path, "body"));
        }
      }
      if let Some(phase1_dir) = contained_dir(run_dir, &Path::new(LOGS_DIRECTORY).join(PHASE1_DIRECTORY)) {
        for path in regular_files(&phase1_dir) {
          targets.push((path, "session"));
        }
      }
    }
    if let Ok(root) = fs::canonicalize(run_dir) {
      let live: std::collections::BTreeSet<&PathBuf> = targets.iter().map(|(path, _)| path).collect();
      self.session_record_cursors.retain(|path, _| !path.starts_with(&root) || live.contains(path));
    }
    let mut records = Vec::new();
    let mut skipped = 0usize;
    let mut consumed = 0u64;
    let mut exhausted = false;
    for (path, source) in targets {
      if exhausted {
        break;
      }
      let Ok(metadata) = fs::metadata(&path) else {
        continue;
      };
      let inode = metadata.ino();
      let mut cursor = match self.session_record_cursors.get(&path) {
        | Some(cursor) if cursor.inode == inode && metadata.len() >= cursor.offset => *cursor,
        | _ => Cursor { offset: 0, inode },
      };
      let Ok(mut file) = File::open(&path) else {
        continue;
      };
      if file.seek(SeekFrom::Start(cursor.offset)).is_err() {
        continue;
      }
      let filename = path
        .strip_prefix(run_dir)
        .map(|relative| relative.to_string_lossy().replace('\\', "/"))
        .unwrap_or_else(|_| path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default());
      let mut reader = BufReader::new(file);
      let mut line = Vec::new();
      loop {
        line.clear();
        let Ok(read) = reader.read_until(b'\n', &mut line) else {
          break;
        };
        // 改行で終わらない行は書きかけなので、位置を進めずに次回へ残す。
        if read == 0 || line.last() != Some(&b'\n') {
          break;
        }
        // 1回の総上限を超える行は消費せず、位置を残して次回へ回す。まだ何も
        // 消費していないときは、その1行だけは進めて止まらないようにします。
        if consumed > 0 && consumed + read as u64 > SESSION_BATCH_MAX_BYTES {
          exhausted = true;
          break;
        }
        consumed += read as u64;
        cursor.offset += read as u64;
        if line.len() > SESSION_LINE_MAX_BYTES {
          skipped += 1;
          continue;
        }
        let Ok(mut record) = serde_json::from_slice::<Value>(&line) else {
          skipped += 1;
          continue;
        };
        if !record.is_object() {
          skipped += 1;
          continue;
        }
        sanitize(&mut record);
        records.push(SessionRecord { record, source, filename: filename.clone() });
      }
      self.session_record_cursors.insert(path, cursor);
    }
    SessionRecordBatch { records, skipped }
  }
}

fn read_session_file(path: &Path, mut state: SessionFileState) -> SessionFileState {
  let Ok(mut file) = File::open(path) else {
    return state;
  };
  if file.seek(SeekFrom::Start(state.offset)).is_err() {
    return state;
  }
  let mut reader = BufReader::new(file);
  let mut line = Vec::new();
  loop {
    line.clear();
    let Ok(read) = reader.read_until(b'\n', &mut line) else {
      return state;
    };
    // 改行で終わらない行は書きかけなので、位置を進めずに次回へ残す。
    if read == 0 || line.last() != Some(&b'\n') {
      return state;
    }
    state.offset += read as u64;
    if let Some(tool) = tool_use_name(&line) {
      state.tool_uses += 1;
      state.last_tool = Some(tool);
    }
  }
}

/// セッションログの1行が道具の呼び出し（`provider_event` の `tool_use`）なら、上限で切り詰めた
/// 道具名を返す。
fn tool_use_name(line: &[u8]) -> Option<String> {
  if !line.windows(TOOL_USE_MARKER.len()).any(|window| window == TOOL_USE_MARKER) {
    return None;
  }
  let record: Value = serde_json::from_slice(line).ok()?;
  if record.get("kind").and_then(Value::as_str) != Some("provider_event") {
    return None;
  }
  let event = record.get("event")?;
  if event.get("type").and_then(Value::as_str) != Some("tool_use") {
    return None;
  }
  let tool = event.get("data")?.get("tool")?.as_str()?;
  Some(public_tool_name(tool))
}
