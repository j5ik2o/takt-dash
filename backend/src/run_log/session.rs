//! セッションログの読み取り。
//!
//! `logs/` の付随ファイルと `logs/phase1-execution/` のセッションログを追記読みし、
//! 活動の印と、v1 の窓へ取り込む記録を返します。読み位置は reader の中だけで保持します。
//!
//! 読み取りは64 KiBずつ行い、1行は上限までだけを組み立てます（上限を超えた行は
//! 本文を読み捨て、改行を見た時点で欠落として数えます）。本体・付随・セッション・
//! 活動集計は、reader が持つ1バッチ分の入力予算（合計1 MiB）を分け合います。
//! ディレクトリの列挙はログ専用の巡回を使い、1バッチでは上限までのエントリだけを
//! 処理して、残りは次のバッチへ持ち越します。

use std::{
  fs::{self, File},
  io::{Seek, SeekFrom},
  os::unix::fs::MetadataExt,
  path::{Path, PathBuf},
};

use chrono::{DateTime, Utc};
use serde_json::Value;

use super::{
  contained_dir, public_tool_name, sanitize, Cursor, DirKind, LinePump, PumpedLine, RunLogReader, SessionActivity,
  SessionFileState, LOGS_DIRECTORY, PHASE1_DIRECTORY, SESSION_LOG_SIDECAR_SUFFIXES, TOOL_USE_MARKER,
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

impl RunLogReader {
  /// `logs/phase1-execution/` のセッションログを追記読みし、活動の印を返す。
  ///
  /// ファイルごとに読んだ位置と件数を持ち、追記分だけを数えます。書きかけの最終行は数えず、
  /// 置き換わったか縮小したファイルは先頭から数え直します。消えたファイルの件数は捨てます。
  /// 本体ログの読み位置には触れません。
  ///
  /// 列挙は巡回を使うため、ファイルが多い場合は1回で全ファイルを読まないことが
  /// あります。その場合も、今回読まなかったファイルの件数と印は前回までの保持値が
  /// そのまま残り、活動の印が後戻りすることはありません。
  pub fn read_session_activity(&mut self, run_dir: &Path) -> SessionActivity {
    let phase1_dir = contained_dir(run_dir, &Path::new(LOGS_DIRECTORY).join(PHASE1_DIRECTORY));
    // 活動の読みは、バッチの中では付随・セッションの記録読みの後で呼ばれるため、
    // 巡回ページはここで新しいページへ進めます。
    if let Some(dir) = &phase1_dir {
      self.batch_pages.remove(&(dir.clone(), DirKind::Regular));
    }
    let files = phase1_dir.as_deref().map(|dir| self.log_dir_page(dir, DirKind::Regular)).unwrap_or_default();
    if let Ok(root) = fs::canonicalize(run_dir) {
      if let Some(full) = phase1_dir.as_deref().and_then(|dir| self.dir_full_set(dir, DirKind::Regular)) {
        self.sessions.retain(|path, _| !path.starts_with(&root) || full.contains(path));
      }
    }

    for path in files {
      let Ok(metadata) = fs::metadata(&path) else {
        continue;
      };
      let modified = metadata.modified().ok().map(DateTime::<Utc>::from);
      let mut state = match self.sessions.remove(&path) {
        | Some(state) if state.inode == metadata.ino() && metadata.len() >= state.offset => state,
        | _ => SessionFileState {
          offset:     0,
          inode:      metadata.ino(),
          tool_uses:  0,
          last_tool:  None,
          modified:   None,
          discarding: false,
        },
      };
      state.modified = modified;
      if self.input_budget > 0 {
        read_session_file(&path, &mut state, &mut self.input_budget);
      }
      self.sessions.insert(path, state);
    }

    // 活動の印は、この run の全ファイルの保持状態から組み立てます。
    let mut activity = SessionActivity::default();
    if let Ok(root) = fs::canonicalize(run_dir) {
      let mut latest_tool_modified: Option<DateTime<Utc>> = None;
      for (_, state) in self.sessions.iter().filter(|(path, _)| path.starts_with(&root)) {
        activity.tool_use_count += state.tool_uses;
        if let Some(modified) = state.modified {
          activity.updated_at = Some(activity.updated_at.map_or(modified, |current| current.max(modified)));
        }
        if let Some(tool) = &state.last_tool {
          let newer = match (latest_tool_modified, state.modified) {
            | (None, _) => true,
            | (Some(current), Some(modified)) => modified >= current,
            | (Some(_), None) => false,
          };
          if newer {
            activity.latest_tool = Some(tool.clone());
            latest_tool_modified = state.modified;
          }
        }
      }
    }
    activity
  }

  /// 付随ファイル（`logs/` の provider・usage）と `logs/phase1-execution/` のセッション
  /// ファイルから、前回読んだ位置より後の記録を公開射影済みで返す（issue #80 A1）。
  ///
  /// 活動の読み取り（[`RunLogReader::read_session_activity`]）とは別の読み位置を持ち、
  /// 互いの読み進みには影響しません。書きかけの最終行は次回へ残し、置き換わったか
  /// 縮小したファイルは先頭から読み直します。消えたファイルの読み位置は、巡回が
  /// 1周して全ファイルを確認できた時点で捨てます。
  /// 読みは1バッチの入力予算（本体ログと活動集計とで共有する合計1 MiB）の範囲で
  /// 行い、予算を使い切った分は読み位置を残して次回へ回します。解釈できない行と
  /// 上限より長い行は、飛ばした件数として数えます。
  pub fn read_session_records(&mut self, run_dir: &Path) -> SessionRecordBatch {
    let mut targets: Vec<(PathBuf, &'static str)> = Vec::new();
    let mut logs_dir = None;
    let mut phase1_dir = None;
    if let Some(dir) = contained_dir(run_dir, Path::new(LOGS_DIRECTORY)) {
      for path in self.log_dir_page(&dir, DirKind::Regular) {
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
      logs_dir = Some(dir);
      if let Some(inner) = contained_dir(run_dir, &Path::new(LOGS_DIRECTORY).join(PHASE1_DIRECTORY)) {
        for path in self.log_dir_page(&inner, DirKind::Regular) {
          targets.push((path, "session"));
        }
        phase1_dir = Some(inner);
      }
    }
    if let Ok(root) = fs::canonicalize(run_dir) {
      let full_logs = match &logs_dir {
        | Some(dir) => self.dir_full_set(dir, DirKind::Regular),
        | None => Some(Default::default()),
      };
      let full_phase1 = match &phase1_dir {
        | Some(dir) => self.dir_full_set(dir, DirKind::Regular),
        | None => Some(Default::default()),
      };
      if let (Some(full_logs), Some(full_phase1)) = (full_logs, full_phase1) {
        let live: std::collections::BTreeSet<&PathBuf> = full_logs.iter().chain(full_phase1.iter()).collect();
        self.session_record_cursors.retain(|path, _| !path.starts_with(&root) || live.contains(path));
      }
    }
    let mut records = Vec::new();
    let mut skipped = 0usize;
    for (path, source) in targets {
      if self.input_budget == 0 {
        break;
      }
      let Ok(metadata) = fs::metadata(&path) else {
        continue;
      };
      let inode = metadata.ino();
      let mut cursor = match self.session_record_cursors.get(&path) {
        | Some(cursor) if cursor.inode == inode && metadata.len() >= cursor.offset => *cursor,
        | _ => Cursor { offset: 0, inode, discarding: false },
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
      let mut pump = LinePump::new(file, cursor.discarding);
      pump.run(&mut self.input_budget, &mut |line| match line {
        | PumpedLine::Oversized => skipped += 1,
        | PumpedLine::Complete(line) => {
          let Ok(mut record) = serde_json::from_slice::<Value>(line) else {
            skipped += 1;
            return;
          };
          if !record.is_object() {
            skipped += 1;
            return;
          }
          sanitize(&mut record);
          records.push(SessionRecord { record, source, filename: filename.clone() });
        },
      });
      cursor.offset += pump.consumed();
      cursor.discarding = pump.discarding();
      self.session_record_cursors.insert(path, cursor);
    }
    SessionRecordBatch { records, skipped }
  }
}

/// セッションログの1ファイルを、前回の位置から最後の改行まで読み、道具の呼び出しを数える。
/// 開けない・読めない場合は、前回までの結果を保ったまま返します。予算を使い切った
/// 場合は、完結した行の直後で止め、残りは次回へ回します。
fn read_session_file(path: &Path, state: &mut SessionFileState, budget: &mut u64) {
  let Ok(mut file) = File::open(path) else {
    return;
  };
  if file.seek(SeekFrom::Start(state.offset)).is_err() {
    return;
  }
  let mut pump = LinePump::new(file, state.discarding);
  pump.run(budget, &mut |line| {
    if let PumpedLine::Complete(line) = line {
      if let Some(tool) = tool_use_name(line) {
        state.tool_uses += 1;
        state.last_tool = Some(tool);
      }
    }
  });
  state.offset += pump.consumed();
  state.discarding = pump.discarding();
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
