//! `.takt` 配下の run を保存場所から直接読む。
//!
//! `.takt/tasks.yaml` の対応表から run のディレクトリを解決し、`meta.json` と
//! 本体ログ（`logs/*.jsonl`）とレポートの一覧（`reports/`）を読み取ります。レポートの本文と、
//! プロジェクト側の `interventions.jsonl` に記録された指示書も読みます。
//! run の識別子からパスを組み立てず、解決したパスが worktree の置き場か
//! プロジェクトの `.takt/runs` の下にあることを確認してから読みます。
//!
//! 本体ログは最後の改行までを追記読みし、読んだ位置を reader の中だけで保持します。読み位置を
//! まだ持たないファイルを先頭から読むか、末尾の一定量から読むかは [`InitialRead`] で決めます。
//! プロンプト本文（`systemPrompt` などの項目）は結果へ含めず、残す文字列は長さの上限で
//! 要約します。ログ群の最新更新時刻はファイルの更新時刻だけで決め、レコードの
//! `timestamp` は使いません。保存先が無い場合はエラーにせず、残っていないことを
//! 結果として返します。
//!
//! `meta.json`、`logs`、`logs/phase1-execution` は実パスへ正規化し、run の
//! ディレクトリの下にあることを確かめてから読みます。シンボリックリンクで外を指すものは
//! 無いものとして扱います。
//!
//! セッションログ（`logs/phase1-execution/*.jsonl`）は、道具の呼び出しの件数と直近の道具名だけを
//! 追記読みで数えます。セッションログのレコードには時刻が無いため、新しさはファイルの更新時刻で
//! 決めます。プロンプトや本文は結果へ含めません。
//!
//! 前提:
//! - 読み取り層は同期の関数として提供し、非同期の処理の中から直接呼びません。呼ぶ側は
//!   `spawn_blocking` などで別スレッドから呼びます。
//! - offset は永続化しません。run 詳細の読み取りは [`InitialRead::Tail`] で、読み位置を持たない
//!   本体ログを末尾の一定量だけ読みます。

use std::{
  collections::BTreeMap,
  fs::{self, File},
  io::{self, BufRead, BufReader, Read, Seek, SeekFrom},
  os::unix::fs::MetadataExt,
  path::{Component, Path, PathBuf},
};

use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::Value;

use crate::domain::{InstructionId, ReportFilename, RunSlug};

const META_FILE: &str = "meta.json";
const LOGS_DIRECTORY: &str = "logs";
const BODY_LOG_EXTENSION: &str = "jsonl";
/// takt の付随の JSONL の名前の接尾辞（takt 0.77.0 の `SESSION_LOG_SIDECAR_SUFFIXES` と同じ一覧）。
/// これらで終わるファイルは本体ログではないため、`body_log_files` から外します。
const SESSION_LOG_SIDECAR_SUFFIXES: [&str; 5] = [
  "-prompts.jsonl",
  "-provider-events.jsonl",
  "-usage-events.jsonl",
  "-usage-events.phase.jsonl",
  "-otel-session-shadow.jsonl",
];
const PHASE1_DIRECTORY: &str = "phase1-execution";
const REPORTS_DIRECTORY: &str = "reports";
/// takt の summary が一覧に載せるレポートの名前の接尾辞（takt の `isMarkdownReport` と同じ判定）。
const REPORT_FILE_SUFFIX: &str = ".md";
const MAX_SUMMARY_CHARS: usize = 512;
/// セッションログの行のうち、JSON として解釈する前に道具の呼び出しの候補を絞る文字列。長い本文を
/// 持つ行（`content_chunk` など）を毎回解釈しないために使います。
const TOOL_USE_MARKER: &[u8] = b"\"tool_use\"";
/// takt の LiveInterventionFileStore が指示書のイベントを書くファイル名。
const INTERVENTIONS_FILE: &str = "interventions.jsonl";

/// 読み位置をまだ持たない本体ログを、どこから読み始めるか。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InitialRead {
  /// 先頭から読む。定期読み取りが使います。
  Start,
  /// 末尾の指定バイト数だけを読む。範囲の先頭にかかった書きかけの行は捨てます。
  Tail(u64),
}

/// run の場所の解決結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunLocation {
  /// 対応表から解決でき、run データ（`meta.json` または本体ログ）が残っている run。
  Found(PathBuf),
  /// 対応表にはあるが、run データを持つディレクトリが残っていない run。
  Missing,
  /// 対応表に対応する project と run の組が無い。
  NotListed,
  /// 対応表を読めなかった。呼び出し側は前回の値を使える。
  Unreadable(String),
  /// 解決したパスが許可された置き場の外にある。
  Rejected(String),
}

/// `meta.json` から読む run の状態。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunMeta {
  pub workflow:          Option<String>,
  pub start_time:        Option<String>,
  pub status:            Option<String>,
  pub current_step:      Option<String>,
  pub current_iteration: Option<i64>,
  pub phase:             Option<i64>,
  pub updated_at:        Option<String>,
  /// タスクの本文。
  pub task:              Option<String>,
}

/// `meta.json` の読み取り結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MetaRead {
  Found(RunMeta),
  Missing,
  Unreadable(String),
}

/// 本体ログの追記読みの結果。
#[derive(Debug, Clone, PartialEq)]
pub struct BodyLogRead {
  /// 4 キーを除去し長さの上限を適用したレコード。
  pub records:      Vec<Value>,
  /// `records` と同じ順序の、run ディレクトリからの相対ファイル名。
  pub record_files: Vec<String>,
  /// 解釈できずに飛ばした行の件数。
  pub skipped:      usize,
  /// 本体ログの置き場が残っていない。
  pub missing:      bool,
  /// この呼び出しで読んだ本体ログのバイト数の合計。末尾から読み始めるときに、範囲の直前が行の
  /// 区切りかを確かめるために読む1バイトは含めません。
  pub bytes_read:   u64,
  /// 末尾の範囲から読み始め、範囲より前の記録を読んでいないファイルがあった。
  pub skipped_head: bool,
  /// 読み位置を使わずに読み始めたファイル（初めて読む、縮小した、置き換わった）があった。
  pub restarted:    bool,
}

/// run の `reports/` の下にある1件のレポート。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReportFile {
  /// `reports/` からの `/` 区切りの相対パス。
  pub filename:   String,
  pub size_bytes: u64,
}

/// セッションログからの活動の印。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SessionActivity {
  /// `tool_use` を持つファイルのうち更新時刻が最も新しいファイルの、最後の道具名。
  pub latest_tool:    Option<String>,
  /// 現存するセッションログの道具の呼び出しの件数の合計。
  pub tool_use_count: u64,
  /// セッションログのファイルの更新時刻の最大値。
  pub updated_at:     Option<DateTime<Utc>>,
}

/// セッションログの1ファイルについて、読んだ位置と数えた結果。
#[derive(Debug, Clone)]
struct SessionFileState {
  offset:    u64,
  inode:     u64,
  tool_uses: u64,
  last_tool: Option<String>,
}

#[derive(Debug, Clone, Copy)]
struct Cursor {
  offset: u64,
  inode:  u64,
}

#[derive(Debug, Clone, Default)]
struct TaskEntry {
  run_slug:        Option<String>,
  source_run_slug: Option<String>,
  worktree_path:   Option<PathBuf>,
}

/// `.takt` 配下の run を読む読み取り。読んだ位置はこのインスタンスの中だけで保持する。
#[derive(Debug, Clone)]
pub struct RunLogReader {
  project_cwd:            PathBuf,
  worktrees_root:         PathBuf,
  cursors:                BTreeMap<PathBuf, Cursor>,
  initial_read:           InitialRead,
  sessions:               BTreeMap<PathBuf, SessionFileState>,
  session_record_cursors: BTreeMap<PathBuf, Cursor>,
}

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
  /// プロジェクトの作業ディレクトリと worktree の置き場を指定して、本体ログを先頭から読む読み取りを
  /// 作る。
  pub fn new(project_cwd: PathBuf, worktrees_root: PathBuf) -> Self {
    Self::with_initial_read(project_cwd, worktrees_root, InitialRead::Start)
  }

  /// 読み位置を持たない本体ログの読み始めを指定して読み取りを作る。
  pub fn with_initial_read(project_cwd: PathBuf, worktrees_root: PathBuf, initial_read: InitialRead) -> Self {
    RunLogReader {
      project_cwd: normalize(&project_cwd),
      worktrees_root: normalize(&worktrees_root),
      cursors: BTreeMap::new(),
      initial_read,
      sessions: BTreeMap::new(),
      session_record_cursors: BTreeMap::new(),
    }
  }

  /// 検証済みの run の識別子を、対応表と許可ルート検査を通して run のディレクトリへ解決する。
  pub fn resolve(&self, run_slug: &RunSlug) -> RunLocation {
    let run_slug = run_slug.as_str();
    let entries = match self.read_task_entries() {
      | Ok(entries) => entries,
      | Err(reason) => return RunLocation::Unreadable(reason),
    };
    let entry = entries
      .iter()
      .find(|entry| entry.run_slug.as_deref() == Some(run_slug))
      .or_else(|| entries.iter().find(|entry| entry.source_run_slug.as_deref() == Some(run_slug)));
    let Some(entry) = entry else {
      return RunLocation::NotListed;
    };
    let candidates = match self.run_candidates(entry, run_slug) {
      | Ok(candidates) => candidates,
      | Err(reason) => return RunLocation::Rejected(reason),
    };
    match candidates.into_iter().find(|candidate| has_run_data(candidate)) {
      | Some(run_dir) => RunLocation::Found(run_dir),
      | None => RunLocation::Missing,
    }
  }

  /// `meta.json` から status、currentStep、currentIteration、phase、updatedAt を読む。
  pub fn read_meta(&self, run_dir: &Path) -> MetaRead {
    let path = match contained_path(run_dir, Path::new(META_FILE)) {
      | Ok(Some(path)) => path,
      | Ok(None) => return MetaRead::Missing,
      | Err(error) if error.kind() == io::ErrorKind::NotFound => return MetaRead::Missing,
      | Err(error) => return MetaRead::Unreadable(format!("meta.json を読めません: {error}")),
    };
    let text = match fs::read_to_string(&path) {
      | Ok(text) => text,
      | Err(error) if error.kind() == std::io::ErrorKind::NotFound => return MetaRead::Missing,
      | Err(error) => return MetaRead::Unreadable(format!("meta.json を読めません: {error}")),
    };
    let raw: RawMeta = match serde_json::from_str(&text) {
      | Ok(raw) => raw,
      | Err(error) => return MetaRead::Unreadable(format!("meta.json を解釈できません: {error}")),
    };
    MetaRead::Found(RunMeta {
      workflow:          raw.workflow,
      start_time:        raw.start_time,
      status:            raw.status,
      current_step:      raw.current_step,
      current_iteration: raw.current_iteration,
      phase:             raw.phase,
      updated_at:        raw.updated_at,
      task:              raw.task,
    })
  }

  /// 本体ログの追記分を読む。書きかけの最終行は消費せず、位置を行の先頭に残す。
  ///
  /// 読み位置を持たないファイル（初めて読む、縮小した、置き換わった）は [`InitialRead`] に従って
  /// 読み始めます。末尾から読み始めた場合は、範囲の直前の1バイトで行の区切りかを確かめ、範囲の
  /// 先頭が行の途中なら、その書きかけの行を解釈せずに捨てます。範囲の先頭が行頭なら捨てません。
  pub fn read_body_log(&mut self, run_dir: &Path) -> BodyLogRead {
    let logs_dir = contained_dir(run_dir, Path::new(LOGS_DIRECTORY));
    let missing = logs_dir.is_none();
    let mut records = Vec::new();
    let mut record_files = Vec::new();
    let mut skipped = 0;
    let mut bytes_read = 0;
    let mut skipped_head = false;
    let mut restarted = false;

    for path in logs_dir.as_deref().map(body_log_files).unwrap_or_default() {
      let Ok(metadata) = fs::metadata(&path) else {
        continue;
      };
      let size = metadata.len();
      let inode = metadata.ino();
      let (start, from_tail) = match self.cursors.get(&path) {
        | Some(cursor) if cursor.inode == inode && size >= cursor.offset => (cursor.offset, false),
        | _ => {
          restarted = true;
          match self.initial_read {
            | InitialRead::Tail(limit) if size > limit => (size - limit, true),
            | InitialRead::Tail(_) | InitialRead::Start => (0, false),
          }
        },
      };
      // 末尾から読むときは、範囲の直前の1バイトも読み、範囲の先頭が行頭かを確かめる。
      let read_from = if from_tail { start - 1 } else { start };
      let Ok(mut file) = File::open(&path) else {
        continue;
      };
      if file.seek(SeekFrom::Start(read_from)).is_err() {
        continue;
      }
      let mut chunk = Vec::new();
      if file.read_to_end(&mut chunk).is_err() {
        continue;
      }
      let line_start = if from_tail {
        let Some((boundary, range)) = chunk.split_first() else {
          continue;
        };
        bytes_read += range.len() as u64;
        if *boundary == b'\n' {
          1
        } else {
          // 改行が無ければ完結した行が無いため、読み位置を持たずに次回も末尾から読み直す。
          let Some(first_newline) = range.iter().position(|byte| *byte == b'\n') else {
            continue;
          };
          1 + first_newline + 1
        }
      } else {
        bytes_read += chunk.len() as u64;
        0
      };
      if from_tail {
        skipped_head = true;
      }
      let body = &chunk[line_start..];
      let consumed_len = body.iter().rposition(|byte| *byte == b'\n').map_or(0, |last_newline| last_newline + 1);

      for line in body[..consumed_len].split(|byte| *byte == b'\n') {
        if line.is_empty() {
          continue;
        }
        let Ok(text) = std::str::from_utf8(line) else {
          skipped += 1;
          continue;
        };
        let Ok(mut record) = serde_json::from_str::<Value>(text) else {
          skipped += 1;
          continue;
        };
        if !record.is_object() {
          skipped += 1;
          continue;
        }
        sanitize(&mut record);
        records.push(record);
        record_files.push(
          path
            .strip_prefix(run_dir)
            .map(|relative| relative.to_string_lossy().replace('\\', "/"))
            .unwrap_or_else(|_| path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default()),
        );
      }

      self.cursors.insert(path, Cursor { offset: read_from + (line_start + consumed_len) as u64, inode });
    }

    BodyLogRead { records, record_files, skipped, missing, bytes_read, skipped_head, restarted }
  }

  /// 本体ログの読み位置を1つでも持っているか。
  pub fn has_body_log_positions(&self) -> bool {
    !self.cursors.is_empty()
  }

  /// 本体ログの読み位置をすべて捨てる。次の [`RunLogReader::read_body_log`] は、全ファイルを
  /// [`InitialRead`] に従って読み直します。
  pub fn forget_body_log_positions(&mut self) {
    self.cursors.clear();
  }

  /// 本体ログと `logs/phase1-execution/` のファイル更新時刻の最大値を返す。
  pub fn latest_log_update(&self, run_dir: &Path) -> Option<DateTime<Utc>> {
    let body_logs =
      contained_dir(run_dir, Path::new(LOGS_DIRECTORY)).as_deref().map(body_log_files).unwrap_or_default();
    let phase1_logs = contained_dir(run_dir, &Path::new(LOGS_DIRECTORY).join(PHASE1_DIRECTORY))
      .as_deref()
      .map(regular_files)
      .unwrap_or_default();
    let mut latest: Option<DateTime<Utc>> = None;
    let paths = body_logs.into_iter().chain(phase1_logs);
    for path in paths {
      let Ok(metadata) = fs::metadata(&path) else {
        continue;
      };
      let Ok(modified) = metadata.modified() else {
        continue;
      };
      let modified = DateTime::<Utc>::from(modified);
      latest = Some(match latest {
        | Some(current) if current > modified => current,
        | _ => modified,
      });
    }
    latest
  }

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

  /// `reports/` の下にある、名前が `.md` で終わる通常ファイルを、相対パスの昇順で返す。
  /// シンボリックリンクはたどらない。
  pub fn list_reports(&self, run_dir: &Path) -> Vec<ReportFile> {
    let Some(reports_dir) = contained_dir(run_dir, Path::new(REPORTS_DIRECTORY)) else {
      return Vec::new();
    };
    let mut reports = Vec::new();
    collect_reports(&reports_dir, "", &mut reports);
    reports.sort_by(|left, right| left.filename.cmp(&right.filename));
    reports
  }

  fn project_runs_root(&self) -> PathBuf {
    self.project_cwd.join(".takt").join("runs")
  }

  fn read_task_entries(&self) -> Result<Vec<TaskEntry>, String> {
    let path = self.project_cwd.join(".takt").join("tasks.yaml");
    let text = fs::read_to_string(&path).map_err(|error| format!("tasks.yaml を読めません: {error}"))?;
    parse_task_entries(&text)
  }

  /// 対応表の項目から run の候補を、worktree 側・プロジェクト側の順に組み立てる。
  fn run_candidates(&self, entry: &TaskEntry, run_slug: &str) -> Result<Vec<PathBuf>, String> {
    let mut bases = Vec::new();
    if let Some(worktree_path) = &entry.worktree_path {
      if !worktree_path.is_absolute() {
        return Err(format!("worktree_path {} は絶対パスではありません", worktree_path.display()));
      }
      bases.push(normalize(worktree_path));
    }
    bases.push(self.project_cwd.clone());

    let mut candidates = Vec::with_capacity(bases.len());
    for base in bases {
      let run_dir = normalize(&base.join(".takt").join("runs").join(run_slug));
      let allowed = run_dir.starts_with(&self.worktrees_root) || run_dir.starts_with(self.project_runs_root());
      if !allowed {
        return Err(format!("解決したパス {} は許可された置き場の外にあります", run_dir.display()));
      }
      candidates.push(run_dir);
    }
    Ok(candidates)
  }
}

/// レポートか指示書の本文の読み取り結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContentRead {
  Found(RunContent),
  /// 対象が無い。レポートでは `reports/` の外を指す場合と `.md` の通常ファイルでない場合も含む。
  Missing,
  Unreadable(String),
}

/// レポートか指示書の本文。上限を超えた分は、読み取り層が文字の境界で切り詰めます。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunContent {
  pub content:    String,
  /// 本文全体の大きさ（バイト）。
  pub size_bytes: u64,
  /// 本文全体の大きさが上限を超え、切り詰めた。
  pub truncated:  bool,
}

/// 本文の先頭 `max_bytes` までを、文字の境界で切り詰めた本文にする。`size_bytes` は本文全体の
/// 大きさです。レポートと指示書の本文は、どちらもこの規則で切り詰めます。
fn bounded_content(mut bytes: Vec<u8>, size_bytes: u64, max_bytes: u64) -> RunContent {
  let limit = usize::try_from(max_bytes).unwrap_or(usize::MAX);
  bytes.truncate(limit);
  RunContent { content: utf8_prefix(bytes), size_bytes, truncated: size_bytes > max_bytes }
}

/// run の `reports/` の下にあるレポートの本文を、先頭から `max_bytes` まで読む。
///
/// `reports/` と対象を実パスへ正規化し、対象が `reports/` の下にある `.md` の通常ファイルの
/// ときだけ読みます。シンボリックリンクで外を指すものは無いものとして扱います。
pub fn read_report(run_dir: &Path, filename: &ReportFilename, max_bytes: u64) -> ContentRead {
  let Some(reports_dir) = contained_dir(run_dir, Path::new(REPORTS_DIRECTORY)) else {
    return ContentRead::Missing;
  };
  let path = match fs::canonicalize(reports_dir.join(filename.as_str())) {
    | Ok(path) => path,
    | Err(error) if error.kind() == io::ErrorKind::NotFound => return ContentRead::Missing,
    | Err(error) => return ContentRead::Unreadable(format!("レポートを解決できません: {error}")),
  };
  let is_report =
    path.file_name().and_then(|name| name.to_str()).is_some_and(|name| name.ends_with(REPORT_FILE_SUFFIX));
  if !path.starts_with(&reports_dir) || !is_report || !path.is_file() {
    return ContentRead::Missing;
  }
  let file = match File::open(&path) {
    | Ok(file) => file,
    | Err(error) => return ContentRead::Unreadable(format!("レポートを開けません: {error}")),
  };
  let size_bytes = match file.metadata() {
    | Ok(metadata) => metadata.len(),
    | Err(error) => return ContentRead::Unreadable(format!("レポートの大きさを読めません: {error}")),
  };
  let mut bytes = Vec::new();
  if let Err(error) = file.take(max_bytes).read_to_end(&mut bytes) {
    return ContentRead::Unreadable(format!("レポートを読めません: {error}"));
  }
  ContentRead::Found(bounded_content(bytes, size_bytes, max_bytes))
}

/// 切り詰めで途中に残った不完全な文字を落とし、残りを文字列にする。不正な UTF-8
/// は置換文字にします。
fn utf8_prefix(bytes: Vec<u8>) -> String {
  match String::from_utf8(bytes) {
    | Ok(text) => text,
    | Err(error) => {
      let utf8_error = error.utf8_error();
      let bytes = error.into_bytes();
      match utf8_error.error_len() {
        | None => String::from_utf8_lossy(&bytes[..utf8_error.valid_up_to()]).into_owned(),
        | Some(_) => String::from_utf8_lossy(&bytes).into_owned(),
      }
    },
  }
}

/// 指示書の状態。takt の live intervention の状態と同じ4種類です。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstructionState {
  Pending,
  DeliveredSameSession,
  DeliveredNextStep,
  UnconsumedWarned,
}

impl InstructionState {
  /// takt が使う状態の名前を返す。
  pub fn as_str(self) -> &'static str {
    match self {
      | InstructionState::Pending => "pending",
      | InstructionState::DeliveredSameSession => "deliveredSameSession",
      | InstructionState::DeliveredNextStep => "deliveredNextStep",
      | InstructionState::UnconsumedWarned => "unconsumedWarned",
    }
  }
}

/// run への1件の指示書。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Instruction {
  pub instruction_id: InstructionId,
  pub issued_at:      DateTime<Utc>,
  pub state:          InstructionState,
  pub content:        String,
}

/// 指示書の読み取り結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstructionsRead {
  /// 記録が無い run は空の一覧です。
  Found(Vec<Instruction>),
  Unreadable(String),
}

/// プロジェクト側の `.takt/runs/<run_slug>/interventions.jsonl` を読み、takt と同じ規則で
/// イベント（issued / delivered / terminal）を指示書の状態へ畳み込む。
///
/// takt の LiveInterventionFileStore は worktree で動く run でもプロジェクトの cwd 側へ書くため、
/// worktree 側は読みません。ファイルが run のディレクトリの外を指す場合は読みません。
pub fn read_instructions(project_cwd: &Path, run_slug: &RunSlug) -> InstructionsRead {
  let run_dir = project_cwd.join(".takt").join("runs").join(run_slug.as_str());
  let path = match contained_path(&run_dir, Path::new(INTERVENTIONS_FILE)) {
    | Ok(Some(path)) => path,
    | Ok(None) => {
      return InstructionsRead::Unreadable(format!("{INTERVENTIONS_FILE} が run のディレクトリの外を指しています"))
    },
    | Err(error) if error.kind() == io::ErrorKind::NotFound => return InstructionsRead::Found(Vec::new()),
    | Err(error) => return InstructionsRead::Unreadable(format!("{INTERVENTIONS_FILE} を解決できません: {error}")),
  };
  let text = match fs::read_to_string(&path) {
    | Ok(text) => text,
    | Err(error) if error.kind() == io::ErrorKind::NotFound => return InstructionsRead::Found(Vec::new()),
    | Err(error) => return InstructionsRead::Unreadable(format!("{INTERVENTIONS_FILE} を読めません: {error}")),
  };
  match fold_interventions(&text) {
    | Ok(instructions) => InstructionsRead::Found(instructions),
    | Err(reason) => InstructionsRead::Unreadable(format!("{INTERVENTIONS_FILE} を解釈できません: {reason}")),
  }
}

/// 指定した ID の指示書の本文を、先頭から `max_bytes` まで返す。指示書の読み方は
/// [`read_instructions`] と同じです。
pub fn read_instruction_content(
  project_cwd: &Path,
  run_slug: &RunSlug,
  instruction_id: InstructionId,
  max_bytes: u64,
) -> ContentRead {
  match read_instructions(project_cwd, run_slug) {
    | InstructionsRead::Found(instructions) => {
      match instructions.into_iter().find(|instruction| instruction.instruction_id == instruction_id) {
        | Some(instruction) => {
          let bytes = instruction.content.into_bytes();
          let size_bytes = bytes.len() as u64;
          ContentRead::Found(bounded_content(bytes, size_bytes, max_bytes))
        },
        | None => ContentRead::Missing,
      }
    },
    | InstructionsRead::Unreadable(reason) => ContentRead::Unreadable(reason),
  }
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
enum InterventionEvent {
  #[serde(rename_all = "camelCase")]
  Issued { instruction_id: i64, issued_at: String, content: String },
  #[serde(rename_all = "camelCase")]
  Delivered { instruction_ids: Vec<i64>, mode: String },
  #[serde(rename_all = "camelCase")]
  Terminal { unconsumed_instruction_ids: Vec<i64> },
}

fn fold_interventions(text: &str) -> Result<Vec<Instruction>, String> {
  let mut instructions: Vec<Instruction> = Vec::new();
  // 改行で終わらない最後の行は、takt が追記している途中の行かもしれない。解釈できなければ
  // 書きかけとして飛ばす。改行で終わる行は書き終えた行なので、解釈できなければ失敗にする。
  let partial_last_line = if text.ends_with('\n') { None } else { text.lines().count().checked_sub(1) };
  for (index, line) in text.lines().enumerate() {
    if line.trim().is_empty() {
      continue;
    }
    let event: InterventionEvent = match serde_json::from_str(line) {
      | Ok(event) => event,
      | Err(_) if Some(index) == partial_last_line => continue,
      | Err(error) => return Err(format!("{} 行目: {error}", index + 1)),
    };
    match event {
      | InterventionEvent::Issued { instruction_id, issued_at, content } => {
        let instruction_id = InstructionId::try_from(instruction_id)
          .map_err(|error| format!("{} 行目の instructionId: {error}", index + 1))?;
        let issued_at = DateTime::parse_from_rfc3339(&issued_at)
          .map_err(|error| format!("{} 行目の issuedAt {issued_at}: {error}", index + 1))?
          .with_timezone(&Utc);
        if instructions.iter().any(|instruction| instruction.instruction_id == instruction_id) {
          return Err(format!("{} 行目の instructionId {instruction_id} が重複しています", index + 1));
        }
        instructions.push(Instruction { instruction_id, issued_at, state: InstructionState::Pending, content });
      },
      | InterventionEvent::Delivered { instruction_ids, mode } => {
        let state = match mode.as_str() {
          | "same_session" => InstructionState::DeliveredSameSession,
          | "next_step" | "batch_boundary" => InstructionState::DeliveredNextStep,
          | other => return Err(format!("{} 行目の mode {other} は未知の値です", index + 1)),
        };
        set_state(&mut instructions, &instruction_ids, state, index)?;
      },
      | InterventionEvent::Terminal { unconsumed_instruction_ids } => {
        set_state(&mut instructions, &unconsumed_instruction_ids, InstructionState::UnconsumedWarned, index)?;
      },
    }
  }
  Ok(instructions)
}

fn set_state(
  instructions: &mut [Instruction],
  instruction_ids: &[i64],
  state: InstructionState,
  index: usize,
) -> Result<(), String> {
  for instruction_id in instruction_ids {
    let instruction = instructions
      .iter_mut()
      .find(|instruction| i64::from(instruction.instruction_id.get()) == *instruction_id)
      .ok_or_else(|| format!("{} 行目の instructionId {instruction_id} は発行されていません", index + 1))?;
    instruction.state = state;
  }
  Ok(())
}

/// セッションログの1ファイルを、前回の位置から最後の改行まで読み、道具の呼び出しを数える。
/// 開けない・読めない場合は、前回までの結果を保ったまま返します。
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

/// run のデータ（`meta.json` または本体ログ）を持つディレクトリかを返す。
fn has_run_data(run_dir: &Path) -> bool {
  if run_dir.join("meta.json").is_file() {
    return true;
  }
  !body_log_files(&run_dir.join("logs")).is_empty()
}

#[derive(Debug, Deserialize)]
struct RawMeta {
  workflow:          Option<String>,
  #[serde(rename = "startTime")]
  start_time:        Option<String>,
  status:            Option<String>,
  #[serde(rename = "currentStep")]
  current_step:      Option<String>,
  #[serde(rename = "currentIteration")]
  current_iteration: Option<i64>,
  phase:             Option<i64>,
  #[serde(rename = "updatedAt")]
  updated_at:        Option<String>,
  task:              Option<String>,
}

/// ブロックスカラーの印。値がこれなら、本文を読まずに値を空にする。
const BLOCK_SCALAR_INDICATORS: [&str; 6] = [">", ">-", ">+", "|", "|-", "|+"];

/// `tasks.yaml` の `tasks` の項目を、run の場所の解決に使うキーだけ読む。
///
/// `tools/project-status/task_context.py` の `parse_tasks_yaml`
/// と同じ手順で読む。手順を変えるときは 両方を直す（`run_log_tasks_yaml_tests.rs`
/// が、同じ入力で両方の結果を比べる）。
///
/// - 最初の `- ` 行（または `-` だけの行）の字下げを項目の境界の基準にし、同じ字下げのその行だけを
///   項目の先頭にする。
/// - 項目の中で、基準より深い行を同じ項目のキーとして読む。
/// - キーと値の前後の空白と引用符を外す。空、`~`、`null` の値は無いものとして扱う。
/// - 値がブロックスカラーの印なら、値を空にし、キーの桁より深い行を本文として読み飛ばす。
///
/// `tasks:` の行が無いときは、空のファイルや壊れたファイルを一覧に無い run と区別するため
/// `Err` を返す。
fn parse_task_entries(text: &str) -> Result<Vec<TaskEntry>, String> {
  let mut entries = Vec::new();
  let mut current: Option<TaskEntry> = None;
  let mut entry_indent: Option<usize> = None;
  let mut block_indent: Option<usize> = None;
  let mut saw_tasks = false;

  for line in python_lines(text) {
    let stripped = python_strip(line);
    if stripped == "tasks:" {
      saw_tasks = true;
    }
    let indent = indent_of(line);
    if let Some(block) = block_indent {
      if stripped.is_empty() || indent > block {
        continue;
      }
      block_indent = None;
    }
    if stripped.is_empty() || stripped.starts_with('#') || stripped == "tasks:" {
      continue;
    }
    let item = stripped.strip_prefix("- ").or((stripped == "-").then_some(""));
    let (body, key_column) = match item {
      | Some(body) if entry_indent.is_none_or(|base| base == indent) => {
        entries.extend(current.take());
        entry_indent.get_or_insert(indent);
        current = Some(TaskEntry::default());
        (body, indent + 2 + indent_of(body))
      },
      | _ if current.is_some() && entry_indent.is_some_and(|base| indent > base) => (stripped, indent),
      | _ => continue,
    };
    let Some(entry) = current.as_mut() else {
      continue;
    };
    let Some((key, value)) = body.split_once(':') else {
      continue;
    };
    let key = python_strip(key).trim_matches(['\'', '"']);
    let value = if BLOCK_SCALAR_INDICATORS.contains(&python_strip(value)) {
      block_indent = Some(key_column);
      ""
    } else {
      clean_value(value)
    };
    apply_field(entry, key, value);
  }
  entries.extend(current);
  if !saw_tasks {
    return Err("tasks の一覧がありません".to_owned());
  }
  Ok(entries)
}

/// Python の `str.splitlines` と同じ区切りで行に分ける。
fn python_lines(text: &str) -> Vec<&str> {
  let mut lines = Vec::new();
  let mut start = 0;
  let mut chars = text.char_indices().peekable();
  while let Some((index, character)) = chars.next() {
    if !matches!(
      character,
      '\n' | '\r' | '\u{0b}' | '\u{0c}' | '\u{1c}' | '\u{1d}' | '\u{1e}' | '\u{85}' | '\u{2028}' | '\u{2029}'
    ) {
      continue;
    }
    lines.push(&text[start..index]);
    start = index + character.len_utf8();
    if character == '\r' && chars.peek().is_some_and(|(_, next)| *next == '\n') {
      chars.next();
      start += 1;
    }
  }
  if start < text.len() {
    lines.push(&text[start..]);
  }
  lines
}

/// Python の `str.strip` と同じ空白（`char::is_whitespace` と `\x1c`〜`\x1f`）を前後から除く。
fn python_strip(text: &str) -> &str {
  text.trim_matches(|character: char| character.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&character))
}

/// 行の先頭の半角空白の数。
fn indent_of(line: &str) -> usize {
  line.len() - line.trim_start_matches(' ').len()
}

/// 値の前後の空白を除き、前後が同じ引用符なら外す。空、`~`、`null` は空にする。
fn clean_value(raw: &str) -> &str {
  let text = python_strip(raw);
  if matches!(text, "~" | "null" | "Null" | "NULL") {
    return "";
  }
  let mut characters = text.chars();
  match (characters.next(), characters.next_back()) {
    | (Some(first), Some(last)) if first == last && matches!(first, '\'' | '"') => characters.as_str(),
    | _ => text,
  }
}

fn apply_field(entry: &mut TaskEntry, key: &str, value: &str) {
  let value = (!value.is_empty()).then(|| value.to_owned());
  match key {
    | "run_slug" => entry.run_slug = value,
    | "source_run_slug" => entry.source_run_slug = value,
    | "worktree_path" => entry.worktree_path = value.map(PathBuf::from),
    | _ => {},
  }
}

/// 公開射影で置き換えた秘密の値の印。
const MASK: &str = "***";
/// 公開射影で辿る入れ子の深さの上限（issue #80 A1）。
const MAX_PROJECTION_DEPTH: usize = 8;
/// 公開射影で残す配列の要素数の上限（issue #80 A1）。
const MAX_PROJECTION_ITEMS: usize = 50;
/// 完了したステップの種類。本文（content）を残せるのはこの種類だけです。
const COMPLETION_KINDS: [&str; 2] = ["step_complete", "phase_complete"];
/// エラーの種類。本文や理由を持たず、分類だけを残します。
const ERROR_KINDS: [&str; 3] = ["error", "assistant_error", "tool_result"];
/// 名前（小文字化し `_` と `-` を除いた形）にこれらを含むキーは、値ごと除去します。
const SENSITIVE_KEY_PARTS: [&str; 10] = [
  "authorization",
  "token",
  "secret",
  "password",
  "passwd",
  "cookie",
  "setcookie",
  "apikey",
  "privatekey",
  "credential",
];
/// プロンプト本文のキー（名前を正規化した形）。すべての種類で除去します。
const PROMPT_KEY_NAMES: [&str; 3] = ["systemprompt", "userinstruction", "instruction"];
/// usage の直下で数値として残せる6つのキー（issue #80 A1 の使用量の例外）。
const USAGE_KEYS: [&str; 6] = [
  "input_tokens",
  "output_tokens",
  "total_tokens",
  "cached_input_tokens",
  "cache_creation_input_tokens",
  "cache_read_input_tokens",
];
/// 公開記録の JSON に残す既知のキー（issue #80 A1）。公開記録は [`project_known_fields`] で
/// このキーだけを残して組み直します。読み取りの射影（[`sanitize`]）は別の契約で、
/// 無害な未知の項目を保ちます。
const KNOWN_KEYS: [&str; 42] = [
  "type",
  "event",
  "event_type",
  "kind",
  "data",
  "timestamp",
  "step",
  "persona",
  "iteration",
  "status",
  "model",
  "provider",
  "stack",
  "parallel",
  "isError",
  "content",
  "usage",
  "success",
  "usage_missing",
  "reason",
  "tool",
  "name",
  "value",
  "headers",
  "argv",
  "phase",
  "phase_name",
  "stage",
  "method",
  "rule",
  "result",
  "text",
  "items",
  "index",
  "id",
  "role",
  "next_step",
  "attempt",
  "exit_code",
  "duration_ms",
  "started_at",
  "ended_at",
];

/// エラーの種類のオブジェクトに残すキー。
const ERROR_OBJECT_KEYS: [&str; 15] = [
  "type",
  "kind",
  "event",
  "event_type",
  "data",
  "timestamp",
  "step",
  "persona",
  "iteration",
  "status",
  "model",
  "workflow",
  "stack",
  "parallel",
  "isError",
];

/// 公開記録の JSON を、既知のキーだけで組み直す（issue #80 A1）。
///
/// 読み取りの射影（[`sanitize`]）は無害な未知の項目を保ちますが、公開する記録の JSON は
/// 型付きの公開構築として、既知のキーだけを残します。`usage` の直下は6つのキーだけです。
/// 値そのものには触れません（文字列の印付けは [`sanitize`] の担当です）。
pub(crate) fn project_known_fields(value: &mut Value) {
  project_known_fields_at(value, None);
}

fn project_known_fields_at(value: &mut Value, parent_key: Option<&str>) {
  match value {
    | Value::Object(map) => {
      map.retain(|key, item| {
        if parent_key == Some("usage") {
          return USAGE_KEYS.contains(&key.as_str())
            && (item.as_u64().is_some() || item.as_i64().is_some_and(|number| number >= 0));
        }
        KNOWN_KEYS.contains(&key.as_str())
      });
      let keys: Vec<String> = map.keys().cloned().collect();
      for key in keys {
        if let Some(item) = map.get_mut(&key) {
          project_known_fields_at(item, Some(key.as_str()));
        }
      }
    },
    | Value::Array(items) => {
      for item in items.iter_mut() {
        project_known_fields_at(item, parent_key);
      }
    },
    | _ => {},
  }
}

/// キーの名前を照合用に正規化する（小文字化し、`_` と `-` を除く）。
fn normalize_key(key: &str) -> String {
  key.chars().filter(|character| *character != '_' && *character != '-').flat_map(char::to_lowercase).collect()
}

/// 正規化した名前が秘密を表す部分を含むか。
fn is_sensitive_name(normalized: &str) -> bool {
  SENSITIVE_KEY_PARTS.iter().any(|part| normalized.contains(part))
}

/// キーが平らな項目名か（空白や引用符を含む動的なキーは公開しません）。
fn is_plain_key(key: &str) -> bool {
  !key.is_empty()
    && key.len() <= 128
    && key.chars().all(|character| character.is_alphanumeric() || matches!(character, '_' | '-' | '.'))
    && !key.chars().next().is_some_and(|first| first.is_ascii_digit())
}

/// 生成された印のように見えるキー（長い桁の並びを含む）は動的なキーとして除去します。
fn looks_generated_key(key: &str) -> bool {
  let mut run = 0_usize;
  for character in key.chars() {
    if character.is_ascii_digit() {
      run += 1;
      if run >= 6 {
        return true;
      }
    } else {
      run = 0;
    }
  }
  false
}

/// 記録の種類。`type`、包んだ出来事の `event.type`、`event_type`、`kind` の順に見ます。
fn record_kind(record: &Value) -> Option<&str> {
  record
    .get("type")
    .and_then(Value::as_str)
    .or_else(|| record.get("event").and_then(|event| event.get("type")).and_then(Value::as_str))
    .or_else(|| record.get("event_type").and_then(Value::as_str))
    .or_else(|| record.get("kind").and_then(Value::as_str))
}

/// 開始の種類か（`task` と本文の別名を落とす対象）。
fn is_start_kind(kind: Option<&str>) -> bool {
  kind.is_some_and(|kind| kind.ends_with("_start"))
}

/// 記録へ公開射影を適用する（issue #80 A1）。
///
/// 入口で読み取った記録を、公開してよい形だけに作り替えます。プロンプト本文と秘密らしい名前の
/// 項目は値ごと除去し、残す文字列は秘密の形を印へ置き換えてから長さの上限で切ります。
/// 完了したステップの本文だけは、射影を通したうえで残します。エラーの種類は分類だけを残し、
/// 認識できない本文は残しません。射影は冪等です（射影済みの記録へ再適用しても変わりません）。
pub(crate) fn sanitize(value: &mut Value) {
  let root_kind = record_kind(value).map(str::to_owned);
  sanitize_value(value, 0, true, root_kind.as_deref(), None);
}

fn sanitize_value(value: &mut Value, depth: usize, root: bool, root_kind: Option<&str>, parent_key: Option<&str>) {
  match value {
    | Value::Object(map) => {
      if depth > MAX_PROJECTION_DEPTH {
        map.clear();
        return;
      }
      let own_kind = map
        .get("type")
        .and_then(Value::as_str)
        .or_else(|| map.get("event_type").and_then(Value::as_str))
        .map(str::to_owned);
      let is_error_object = own_kind.as_deref().is_some_and(|kind| ERROR_KINDS.contains(&kind));
      map.retain(|key, item| {
        let normalized = normalize_key(key);
        if PROMPT_KEY_NAMES.contains(&normalized.as_str()) {
          return false;
        }
        if key == "content" && !(root && root_kind.is_some_and(|kind| COMPLETION_KINDS.contains(&kind))) {
          return false;
        }
        if root && is_start_kind(root_kind) && key == "task" {
          return false;
        }
        if is_error_object && !ERROR_OBJECT_KEYS.contains(&key.as_str()) {
          return false;
        }
        if parent_key == Some("usage") {
          // 使用量の例外は、6つのキーの負でない整数の数値だけを残します。
          return USAGE_KEYS.contains(&key.as_str())
            && (item.as_u64().is_some() || item.as_i64().is_some_and(|number| number >= 0));
        }
        if is_sensitive_name(&normalized) {
          return false;
        }
        if !is_plain_key(key) || looks_generated_key(key) {
          return false;
        }
        true
      });
      if is_error_object {
        // エラーの data は分類（isError）だけを残します。
        let keep_data = match map.get_mut("data") {
          | Some(Value::Object(data)) => {
            let is_error = data.get("isError").cloned();
            data.clear();
            if let Some(is_error) = is_error {
              if is_error.is_boolean() {
                data.insert("isError".to_owned(), is_error);
              }
            }
            true
          },
          | Some(_) => false,
          | None => true,
        };
        if !keep_data {
          map.remove("data");
        }
      }
      let keys: Vec<String> = map.keys().cloned().collect();
      for key in keys {
        let normalized = normalize_key(&key);
        if let Some(item) = map.get_mut(&key) {
          sanitize_value(item, depth + 1, false, root_kind, Some(&normalized));
        }
      }
      project_pairs(map);
    },
    | Value::Array(items) => {
      if depth > MAX_PROJECTION_DEPTH {
        items.clear();
        return;
      }
      items.truncate(MAX_PROJECTION_ITEMS);
      for item in items.iter_mut() {
        sanitize_value(item, depth + 1, false, root_kind, parent_key);
      }
    },
    | Value::String(text) => {
      *text = mask_text(text);
      // 上限を超えて切った文字列だけ、末尾に省略記号を付けます（issue #230）。
      if text.chars().nth(MAX_SUMMARY_CHARS).is_some() {
        *text = crate::model::truncate_chars(text, MAX_SUMMARY_CHARS);
      }
    },
    | _ => {},
  }
}

/// headers の名前と値の組と、argv の引数と次の要素の組を、親の単位で判定します。
fn project_pairs(map: &mut serde_json::Map<String, Value>) {
  if let Some(Value::String(name)) = map.get("name") {
    if is_sensitive_name(&normalize_key(name)) && map.contains_key("value") {
      map.insert("value".to_owned(), Value::String(MASK.to_owned()));
    }
  }
  if let Some(Value::Array(argv)) = map.get_mut("argv") {
    let mut index = 0;
    while index < argv.len() {
      let flag = argv[index].as_str().and_then(sensitive_flag_name);
      if let Some(name) = flag {
        if name.1 {
          index += 1;
        } else if index + 1 < argv.len() && argv[index + 1].is_string() {
          argv[index + 1] = Value::String(MASK.to_owned());
          index += 2;
        } else {
          index += 1;
        }
      } else {
        index += 1;
      }
    }
  }
}

/// `--名前` か `--名前=値` の形で、名前が秘密を表す引数なら（名前, `=` 付きか）を返す。
fn sensitive_flag_name(argument: &str) -> Option<(&str, bool)> {
  let rest = argument.strip_prefix("--")?;
  let (name, has_value) = match rest.split_once('=') {
    | Some((name, _)) => (name, true),
    | None => (rest, false),
  };
  if !name.is_empty() && is_sensitive_name(&normalize_key(name)) {
    Some((name, has_value))
  } else {
    None
  }
}

/// 文字列の中の秘密の形を印へ置き換える。切り詰めはしません。
pub(crate) fn mask_text(text: &str) -> String {
  let text = mask_pem_blocks(text);
  let text = mask_jwt(&text);
  let text = mask_url_userinfo(&text);
  let text = mask_bearer(&text);
  let text = mask_known_tokens(&text);
  let text = mask_flag_values(&text);
  mask_env_values(&text)
}

/// 名前や短い表示へ使う公開射影（印への置き換えと長さの上限）。
pub(crate) fn public_text(text: &str) -> String {
  let masked = mask_text(text);
  if masked.chars().nth(MAX_SUMMARY_CHARS).is_some() {
    crate::model::truncate_chars(&masked, MAX_SUMMARY_CHARS)
  } else {
    masked
  }
}

/// PEM の秘密鍵ブロックを印へ置き換える。終わりの印が無いブロックは末尾まで置き換えます。
fn mask_pem_blocks(text: &str) -> String {
  let mut output = String::with_capacity(text.len());
  let mut rest = text;
  loop {
    let Some(begin) = rest.find("-----BEGIN ") else {
      output.push_str(rest);
      return output;
    };
    let header_end = rest[begin + 11..].find("-----").map(|offset| begin + 11 + offset + 5);
    let is_private = header_end.is_some_and(|end| rest[begin..end].contains("PRIVATE KEY"));
    if !is_private {
      let upto = header_end.unwrap_or(rest.len());
      output.push_str(&rest[..upto]);
      rest = &rest[upto..];
      continue;
    }
    output.push_str(&rest[..begin]);
    output.push_str(MASK);
    let after_header = &rest[header_end.expect("秘密鍵のヘッダには終わりがあります")..];
    rest = match after_header.find("-----END ") {
      | Some(end_begin) => {
        let tail = &after_header[end_begin + 9..];
        match tail.find("-----") {
          | Some(end_offset) => &tail[end_offset + 5..],
          | None => "",
        }
      },
      | None => "",
    };
  }
}

/// JWT の形（`eyJ` で始まる3つの区切り）を印へ置き換える。
fn mask_jwt(text: &str) -> String {
  let mut output = String::with_capacity(text.len());
  let mut rest = text;
  while let Some(start) = rest.find("eyJ") {
    let candidate = &rest[start..];
    let mut segments = candidate.splitn(4, '.');
    let first = segments.next().unwrap_or_default();
    let second = segments.next();
    let third = segments.next();
    let is_segment = |segment: &str| {
      !segment.is_empty() && segment.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '='))
    };
    let token_len = match (second, third) {
      | (Some(second), Some(third)) if is_segment(first) && is_segment(second) => {
        let third_len = third.chars().take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '=')).count();
        first.len() + 1 + second.len() + 1 + third_len
      },
      | _ => 0,
    };
    if token_len == 0 {
      output.push_str(&rest[..start + 3]);
      rest = &rest[start + 3..];
      continue;
    }
    output.push_str(&rest[..start]);
    output.push_str(MASK);
    rest = &rest[start + token_len..];
  }
  output.push_str(rest);
  output
}

/// URL の authority にあるユーザー情報を印へ置き換える。ホストは残します。
///
/// authority は空白・引用符・`/`・`?`・`#` で終わります。その中では、まず `;` や `,` の
/// 手前までを authority とみなしてホストを探し、見つからなければ区切りの先まで広げて
/// 探し直します（パスワードの中に `;` や `@` を含む形に対応するため）。どちらでも
/// ホストを特定できなければ、最後の `@` の手前をユーザー情報として置き換えます。
fn mask_url_userinfo(text: &str) -> String {
  let mut output = String::with_capacity(text.len());
  let mut rest = text;
  while let Some(scheme_end) = rest.find("://") {
    let authority_start = scheme_end + 3;
    let tail = &rest[authority_start..];
    let authority_len = tail
      .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '`' | '<' | '>' | '/' | '?' | '#'))
      .unwrap_or(tail.len());
    let authority = &tail[..authority_len];
    let masked = mask_authority(authority);
    output.push_str(&rest[..authority_start]);
    match masked {
      | Some(authority) => output.push_str(&authority),
      | None => output.push_str(authority),
    }
    rest = &tail[authority_len..];
  }
  output.push_str(rest);
  output
}

/// authority のユーザー情報を置き換えた文字列を返す。`@` が無ければ `None` です。
fn mask_authority(authority: &str) -> Option<String> {
  if !authority.contains('@') {
    return None;
  }
  let mut boundaries: Vec<usize> =
    authority.char_indices().filter(|(_, c)| matches!(c, ';' | ',')).map(|(index, _)| index).collect();
  boundaries.push(authority.len());
  for boundary in boundaries {
    let part = &authority[..boundary];
    if let Some(at) = valid_host_at(part) {
      return Some(format!("{}{}", mask_userinfo(&part[..at]), &authority[at..]));
    }
  }
  let at = authority.rfind('@')?;
  Some(format!("{}{}", mask_userinfo(&authority[..at]), &authority[at..]))
}

/// ユーザー情報を印へ置き換える。ユーザー名と区切りの `:` は残します。
fn mask_userinfo(userinfo: &str) -> String {
  match userinfo.find(':') {
    | Some(colon) => format!("{}:{}", &userinfo[..colon], MASK),
    | None => MASK.to_owned(),
  }
}

/// authority の中で、妥当なホストが続く最初の `@` の位置を返す。
fn valid_host_at(authority: &str) -> Option<usize> {
  for (at, _) in authority.match_indices('@') {
    let after = &authority[at + 1..];
    let host_len = after.find([';', ',', '/', '?', '#']).unwrap_or(after.len());
    if is_valid_host(&after[..host_len]) {
      return Some(at);
    }
  }
  None
}

/// ホスト名として妥当な形か（印や区切りを含まない）。長い16進文字列は印とみなします。
fn is_valid_host(host: &str) -> bool {
  if host.is_empty() || host.len() > 253 {
    return false;
  }
  let (name, _port) = match host.rsplit_once(':') {
    | Some((name, port)) if !port.is_empty() && port.chars().all(|c| c.is_ascii_digit()) => (name, port),
    | _ => (host, ""),
  };
  if name.len() >= 8 && name.chars().all(|c| c.is_ascii_hexdigit()) {
    return false;
  }
  !name.is_empty()
    && !name.starts_with('.')
    && !name.ends_with('.')
    && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
}

/// 値の範囲（バイト数）。引用符で始まる値は対応する引用符まで、無ければ空白や区切りまでです。
/// 閉じていない引用符の値は末尾までです。戻り値は (値の長さ, 引用符で囲まれていたか) です。
fn value_extent(text: &str) -> (usize, bool) {
  let mut chars = text.char_indices();
  match chars.next() {
    | Some((_, quote)) if quote == '"' || quote == '\'' => {
      for (index, character) in chars {
        if character == quote {
          return (index, true);
        }
      }
      (text.len(), true)
    },
    | _ => {
      let end =
        text.find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '`' | ';' | ',')).unwrap_or(text.len());
      (end, false)
    },
  }
}

/// `Bearer` の後に続く印を置き換える。
fn mask_bearer(text: &str) -> String {
  let bytes = text.as_bytes();
  let mut output = String::with_capacity(text.len());
  let mut copied = 0_usize;
  let mut search = 0_usize;
  while search + 6 <= bytes.len() {
    if !bytes[search..search + 6].eq_ignore_ascii_case(b"bearer") {
      search += 1;
      continue;
    }
    let before_ok = search == 0 || !bytes[search - 1].is_ascii_alphanumeric();
    let after = search + 6;
    let mut token_start = after;
    while token_start < text.len() && text.as_bytes()[token_start].is_ascii_whitespace() {
      token_start += 1;
    }
    if !before_ok || token_start == after || token_start >= text.len() {
      search = after;
      continue;
    }
    let (token_len, _) = value_extent(&text[token_start..]);
    if token_len == 0 {
      search = after;
      continue;
    }
    output.push_str(&text[copied..token_start]);
    output.push_str(MASK);
    copied = token_start + token_len;
    search = copied;
  }
  output.push_str(&text[copied..]);
  output
}

/// 既知の接頭辞を持つ印（API キーやアクセストークンの形）を印へ置き換える。
fn mask_known_tokens(text: &str) -> String {
  const PREFIXES: [&str; 10] =
    ["github_pat_", "ghp_", "gho_", "xoxb-", "xoxp-", "xoxa-", "xoxr-", "xoxs-", "sk-", "AKIA"];
  let mut output = String::with_capacity(text.len());
  let mut rest = text;
  loop {
    let mut earliest: Option<(usize, &str)> = None;
    for prefix in PREFIXES {
      let mut from = 0_usize;
      while let Some(found) = rest[from..].find(prefix) {
        let index = from + found;
        // 単語の途中にある接頭辞（task- の中の sk- など）は印とみなしません。
        let boundary_ok =
          index == 0 || !rest.as_bytes()[index - 1].is_ascii_alphanumeric() && rest.as_bytes()[index - 1] != b'_';
        if boundary_ok {
          if earliest.is_none_or(|(current, _)| index < current) {
            earliest = Some((index, prefix));
          }
          break;
        }
        from = index + 1;
      }
    }
    let Some((index, prefix)) = earliest else {
      output.push_str(rest);
      return output;
    };
    let token_start = index + prefix.len();
    let token_len = rest[token_start..]
      .chars()
      .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '~' | '+'))
      .map(char::len_utf8)
      .sum::<usize>();
    if token_len == 0 {
      output.push_str(&rest[..token_start]);
      rest = &rest[token_start..];
      continue;
    }
    output.push_str(&rest[..index]);
    output.push_str(MASK);
    rest = &rest[token_start + token_len..];
  }
}

/// `--名前=値` と `--名前 値` の値（名前が秘密を表すもの）を印へ置き換える。
fn mask_flag_values(text: &str) -> String {
  let mut output = String::with_capacity(text.len());
  let mut rest = text;
  while let Some(index) = rest.find("--") {
    let after = &rest[index + 2..];
    let name_len = after
      .chars()
      .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
      .map(char::len_utf8)
      .sum::<usize>();
    let name = &after[..name_len];
    if name.is_empty() || !is_sensitive_name(&normalize_key(name)) {
      output.push_str(&rest[..index + 2]);
      rest = after;
      continue;
    }
    let value_at = index + 2 + name_len;
    let tail = &rest[value_at..];
    if let Some(stripped) = tail.strip_prefix('=') {
      let (len, quoted) = value_extent(stripped);
      output.push_str(&rest[..value_at + 1]);
      rest = push_masked_value(&mut output, stripped, len, quoted);
      continue;
    }
    let skipped = tail.len() - tail.trim_start().len();
    if skipped == 0 || tail.trim_start().is_empty() {
      output.push_str(&rest[..value_at]);
      rest = tail;
      continue;
    }
    let value = &tail[skipped..];
    let (len, quoted) = value_extent(value);
    output.push_str(&rest[..value_at + skipped]);
    rest = push_masked_value(&mut output, value, len, quoted);
    if rest.is_empty() {
      break;
    }
  }
  output.push_str(rest);
  output
}

/// 値の範囲を印へ置き換えて出力へ足し、残りの文字列を返す。引用符は前後とも残します。
fn push_masked_value<'a>(output: &mut String, value: &'a str, len: usize, quoted: bool) -> &'a str {
  if quoted {
    if let Some(quote) = value.chars().next() {
      output.push(quote);
    }
    output.push_str(MASK);
    if len < value.len() {
      return &value[len..];
    }
    return "";
  }
  output.push_str(MASK);
  &value[len..]
}

/// `名前=値` の値（名前が秘密を表すもの）を印へ置き換える。
fn mask_env_values(text: &str) -> String {
  let bytes = text.as_bytes();
  let mut output = String::with_capacity(text.len());
  let mut copied = 0_usize;
  let mut search = 0_usize;
  while search < bytes.len() {
    let first = bytes[search];
    if !(first.is_ascii_alphabetic() || first == b'_') {
      search += 1;
      continue;
    }
    let mut end = search + 1;
    while end < bytes.len() && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_') {
      end += 1;
    }
    let name = &text[search..end];
    let boundary_ok = search == 0 || !(bytes[search - 1].is_ascii_alphanumeric() || bytes[search - 1] == b'_');
    if !boundary_ok || end >= bytes.len() || bytes[end] != b'=' || !is_sensitive_name(&normalize_key(name)) {
      search = end;
      continue;
    }
    let value_start = end + 1;
    let (len, quoted) = value_extent(&text[value_start..]);
    output.push_str(&text[copied..value_start]);
    if quoted {
      if let Some(quote) = text[value_start..].chars().next() {
        output.push(quote);
      }
    }
    output.push_str(MASK);
    copied = value_start + len;
    search = copied;
    if quoted && len >= text[value_start..].len() {
      break;
    }
  }
  output.push_str(&text[copied..]);
  output
}

/// 道具名の公開形。秘密の形を含む名前と、識別子の形でない自由文の名前は固定の名前にします。
/// どちらの疑いも無い名前は、従来どおり要約の上限で切り詰めて残します。
pub(crate) fn public_tool_name(name: &str) -> String {
  const KNOWN_TOOLS: [&str; 30] = [
    "Read",
    "Write",
    "Edit",
    "MultiEdit",
    "Bash",
    "BashOutput",
    "KillShell",
    "Grep",
    "Glob",
    "LS",
    "Task",
    "WebFetch",
    "WebSearch",
    "NotebookEdit",
    "NotebookRead",
    "TodoWrite",
    "ExitPlanMode",
    "EnterPlanMode",
    "Skill",
    "SlashCommand",
    "shell",
    "exec_command",
    "apply_patch",
    "update_plan",
    "view_image",
    "read_file",
    "write_file",
    "edit_file",
    "web_search",
    "spawn_agent",
  ];
  if KNOWN_TOOLS.contains(&name) {
    return name.to_owned();
  }
  let identifier_like =
    !name.is_empty() && name.chars().all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.'));
  if !identifier_like || mask_text(name) != name {
    return "その他の道具".to_owned();
  }
  public_text(name)
}

/// run_dir の下の `relative` を実パスへ正規化し、正規化した run_dir の下にあれば返す。
/// シンボリックリンクで外を指す場合は `Ok(None)`、正規化できない場合はそのエラーを返す。
fn contained_path(run_dir: &Path, relative: &Path) -> io::Result<Option<PathBuf>> {
  let root = fs::canonicalize(run_dir)?;
  let child = fs::canonicalize(run_dir.join(relative))?;
  Ok(child.starts_with(&root).then_some(child))
}

/// run_dir の下に収まるディレクトリとして `relative` の実パスを返す。外を指す、無い、
/// ディレクトリでない場合は `None` を返す。
fn contained_dir(run_dir: &Path, relative: &Path) -> Option<PathBuf> {
  contained_path(run_dir, relative).ok().flatten().filter(|path| path.is_dir())
}

fn body_log_files(directory: &Path) -> Vec<PathBuf> {
  let mut files = regular_files(directory);
  files.retain(|path| path.extension().and_then(|extension| extension.to_str()) == Some(BODY_LOG_EXTENSION));
  files.retain(|path| {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
      return false;
    };
    !SESSION_LOG_SIDECAR_SUFFIXES.iter().any(|suffix| name.ends_with(suffix))
  });
  files
}

fn collect_reports(directory: &Path, prefix: &str, reports: &mut Vec<ReportFile>) {
  let Ok(entries) = fs::read_dir(directory) else {
    return;
  };
  for entry in entries.flatten() {
    let Ok(file_type) = entry.file_type() else {
      continue;
    };
    let name = entry.file_name().to_string_lossy().into_owned();
    let is_report = name.ends_with(REPORT_FILE_SUFFIX);
    let relative = if prefix.is_empty() { name } else { format!("{prefix}/{name}") };
    if file_type.is_dir() {
      collect_reports(&entry.path(), &relative, reports);
    } else if file_type.is_file() && is_report {
      let Ok(metadata) = entry.metadata() else {
        continue;
      };
      reports.push(ReportFile { filename: relative, size_bytes: metadata.len() });
    }
  }
}

fn regular_files(directory: &Path) -> Vec<PathBuf> {
  let Ok(entries) = fs::read_dir(directory) else {
    return Vec::new();
  };
  let mut files = Vec::new();
  for entry in entries.flatten() {
    let path = entry.path();
    if entry.file_type().is_ok_and(|file_type| file_type.is_file()) {
      files.push(path);
    }
  }
  files.sort();
  files
}

fn normalize(path: &Path) -> PathBuf {
  fs::canonicalize(path).unwrap_or_else(|_| {
    let absolute = if path.is_absolute() {
      path.to_path_buf()
    } else {
      std::env::current_dir().map(|directory| directory.join(path)).unwrap_or_else(|_| path.to_path_buf())
    };
    lexical_normalize(&absolute)
  })
}

fn lexical_normalize(path: &Path) -> PathBuf {
  let mut normalized = PathBuf::new();
  for component in path.components() {
    match component {
      | Component::CurDir => {},
      | Component::ParentDir => {
        if !normalized.pop() {
          normalized.push(component.as_os_str());
        }
      },
      | other => normalized.push(other.as_os_str()),
    }
  }
  normalized
}

#[cfg(test)]
#[path = "run_log_tasks_yaml_tests.rs"]
mod tasks_yaml_tests;

#[cfg(test)]
#[path = "run_log_sanitize_tests.rs"]
mod sanitize_tests;
