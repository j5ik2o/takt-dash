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
  io::{self, Read, Seek, SeekFrom},
  os::unix::fs::MetadataExt,
  path::{Component, Path, PathBuf},
};

use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::Value;

use crate::domain::{InstructionId, ReportFilename, RunSlug};

mod projection;
mod session;

pub(crate) use projection::{project_known_fields, public_text, public_tool_name, sanitize};
pub use session::{SessionRecord, SessionRecordBatch};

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
/// ローカルの追記読み1バッチで読む入力バイトの総上限（本体・付随・セッション・
/// 活動集計の合算。issue #80 A1 の承認設計の入力側の予算）。
const BATCH_INPUT_MAX_BYTES: u64 = 1024 * 1024;
/// ファイルを読むときの1回の読み取りの大きさ（issue #80 A1）。
const READ_CHUNK_BYTES: usize = 64 * 1024;
/// 同時に組み立てる1行の上限（issue #80 A1）。超えた行は本文を読み捨て、
/// 改行を見た時点で欠落として数えます。
const LINE_MAX_BYTES: usize = 1024 * 1024;
/// ログ用ディレクトリの巡回で、1バッチに処理するエントリの上限（issue #80 A1）。
const DIR_PAGE_ENTRIES: usize = 64;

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
  offset:     u64,
  inode:      u64,
  tool_uses:  u64,
  last_tool:  Option<String>,
  /// 最後にこのファイルを確認したときの更新時刻。巡回で今回見ていないファイルの
  /// 活動の印を、前回までの値で保つために使います。
  modified:   Option<DateTime<Utc>>,
  /// 上限を超えた行を読み捨てている最中か。改行を見るまで本文を捨てます。
  discarding: bool,
}

#[derive(Debug, Clone, Copy)]
struct Cursor {
  offset:     u64,
  inode:      u64,
  /// 上限を超えた行を読み捨てている最中か。改行を見るまで本文を捨てます。
  discarding: bool,
}

/// ログ用ディレクトリの巡回の種類。同じディレクトリでも、本体ログの対象と
/// 通常ファイル全体では巡回を分けます。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum DirKind {
  /// 本体ログ（`.jsonl` で付随ファイルを除く）。
  Body,
  /// 通常ファイルすべて。
  Regular,
}

/// ログ用ディレクトリの巡回の状態。1バッチでは最大で [`DIR_PAGE_ENTRIES`] 件を
/// 処理し、残りは次のバッチへ持ち越します。持ち越すのは列挙の位置だけです。
#[derive(Debug, Clone, Default)]
struct DirWalk {
  /// 最後に処理したエントリの名前。次の巡回はこの名前より後から始めます。
  after: Option<String>,
  /// 今の周回で処理したファイル。周回が終わるまで保持します。
  seen:  std::collections::BTreeSet<PathBuf>,
  /// 最後に完了した周回のファイル全部。消えたファイルの状態を捨てる判定に使います。
  full:  Option<std::collections::BTreeSet<PathBuf>>,
}

/// 行のストリーミング読みが渡す1行。
pub(super) enum PumpedLine<'a> {
  /// 改行まで完結した行（末尾の改行を含む）。
  Complete(&'a [u8]),
  /// 1行の上限を超えたため本文を読み捨てた行。改行まで消費済みです。
  Oversized,
}

/// ファイルを64 KiBずつ読み、改行で完結した行だけを順に渡す読み取り。
///
/// 組み立て中の行は上限（[`LINE_MAX_BYTES`]）までだけを保持し、超えた分は改行まで
/// 読み捨てます。未終端の末尾は消費しません（読み位置は行の先頭に残ります）。
/// 読み捨ての最中であることは呼び出し側が位置と一緒に持ち越し、次の読みで
/// 続きを捨て続けます。予算（このバッチで読んでよい残りバイト数）を使い切ったら、
/// 組み立て中の行を消費せずに止まります。
pub(super) struct LinePump {
  reader:     std::io::BufReader<File>,
  line:       Vec<u8>,
  /// 読み捨て中かと、改行を見たときに Oversized として知らせるか。
  /// 先頭の部分行を捨てる場合は知らせません。
  discarding: Option<bool>,
  /// 消費が確定したバイト数（完結した行と読み捨てた分の合計）。
  consumed:   u64,
  /// 実際にファイルから読んだバイト数。
  pulled:     u64,
}

impl LinePump {
  /// `discarding` が真なら、上限を超えた行の続きとして読み捨てから始めます。
  pub(super) fn new(file: File, discarding: bool) -> Self {
    LinePump {
      reader:     std::io::BufReader::with_capacity(READ_CHUNK_BYTES, file),
      line:       Vec::new(),
      discarding: discarding.then_some(true),
      consumed:   0,
      pulled:     0,
    }
  }

  /// 先頭の部分行を、知らせずに読み捨ててから始めます（末尾から読む本体ログ用）。
  pub(super) fn discarding_prefix(file: File) -> Self {
    let mut pump = Self::new(file, false);
    pump.discarding = Some(false);
    pump
  }

  /// 消費が確定したバイト数。
  pub(super) fn consumed(&self) -> u64 {
    self.consumed
  }

  /// 実際にファイルから読んだバイト数。
  pub(super) fn pulled(&self) -> u64 {
    self.pulled
  }

  /// 読み捨て中のまま終わったか（上限を超えた行の改行をまだ見ていない）。
  pub(super) fn discarding(&self) -> bool {
    self.discarding.is_some()
  }

  /// 先頭の部分行の読み捨てが終わったか。
  pub(super) fn prefix_done(&self) -> bool {
    self.discarding != Some(false)
  }

  /// 予算の範囲で読み進め、完結した行をすべて `visit` へ渡します。
  pub(super) fn run(&mut self, budget: &mut u64, visit: &mut dyn FnMut(PumpedLine<'_>)) {
    use std::io::BufRead as _;
    loop {
      if *budget == 0 {
        return;
      }
      let available = match self.reader.fill_buf() {
        | Ok(buffer) => buffer,
        | Err(_) => return,
      };
      if available.is_empty() {
        return;
      }
      let take = usize::try_from((*budget).min(available.len() as u64)).unwrap_or(available.len());
      // fill_buf のバッファを消費する前に、処理する範囲を写しておきます。
      let chunk: Vec<u8> = available[..take].to_vec();
      self.reader.consume(take);
      *budget -= take as u64;
      self.pulled += take as u64;
      self.process(&chunk, visit);
    }
  }

  fn process(&mut self, chunk: &[u8], visit: &mut dyn FnMut(PumpedLine<'_>)) {
    let mut rest = chunk;
    while !rest.is_empty() {
      match self.discarding {
        | Some(notify) => match rest.iter().position(|byte| *byte == b'\n') {
          | Some(position) => {
            self.consumed += (position + 1) as u64;
            self.discarding = None;
            rest = &rest[position + 1..];
            if notify {
              visit(PumpedLine::Oversized);
            }
          },
          | None => {
            self.consumed += rest.len() as u64;
            rest = &[];
          },
        },
        | None => {
          match rest.iter().position(|byte| *byte == b'\n') {
            | Some(position) => {
              let segment = &rest[..=position];
              if self.line.len() + segment.len() - 1 > LINE_MAX_BYTES {
                // 改行の直前で上限を超えた行も、本文は渡さず欠落として数えます。
                self.consumed += (self.line.len() + segment.len()) as u64;
                self.line.clear();
                visit(PumpedLine::Oversized);
              } else {
                self.line.extend_from_slice(segment);
                self.consumed += self.line.len() as u64;
                let line = std::mem::take(&mut self.line);
                visit(PumpedLine::Complete(&line));
              }
              rest = &rest[position + 1..];
            },
            | None => {
              if self.line.len() + rest.len() > LINE_MAX_BYTES {
                // 上限を超えた行は、ここまでの分を消費済みにして読み捨てへ移ります。
                self.consumed += (self.line.len() + rest.len()) as u64;
                self.line.clear();
                self.discarding = Some(true);
              } else {
                self.line.extend_from_slice(rest);
              }
              rest = &[];
            },
          }
        },
      }
    }
  }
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
  /// このバッチで読んでよい残りバイト数。本体・付随・セッション・活動集計で共有します。
  /// 既定は無制限で、追記読みのバッチ（[`RunLogReader::begin_input_batch`]）だけが
  /// 1 MiB の上限を適用します。要約・詳細の集計読みは従来どおり全体を読みます。
  input_budget:           u64,
  /// ログ用ディレクトリの巡回の状態（ディレクトリと種類ごと）。
  dir_walks:              BTreeMap<(PathBuf, DirKind), DirWalk>,
  /// このバッチで既に巡回したページ。同じバッチの中では同じページを返します。
  batch_pages:            BTreeMap<(PathBuf, DirKind), Vec<PathBuf>>,
}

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
      input_budget: u64::MAX,
      dir_walks: BTreeMap::new(),
      batch_pages: BTreeMap::new(),
    }
  }

  /// 追記読みの新しいバッチを始める。入力予算を1 MiBへ戻し、このバッチの巡回
  /// ページを空にします。集計側が、追記読み（v0・v1 の窓）の先頭で1回だけ呼びます。
  pub fn begin_input_batch(&mut self) {
    self.input_budget = BATCH_INPUT_MAX_BYTES;
    self.batch_pages.clear();
  }

  /// ログ用ディレクトリを巡回し、このバッチで処理するファイル（最大で
  /// [`DIR_PAGE_ENTRIES`] 件）を名前順で返す。巡回はバッチをまたいで続きを持ち、
  /// 1周したら次のバッチからは先頭へ戻ります。同じバッチの中では同じページを
  /// 返します（本体・付随・セッション・活動が同じ対象を見ます）。
  pub(super) fn log_dir_page(&mut self, dir: &Path, kind: DirKind) -> Vec<PathBuf> {
    let key = (dir.to_path_buf(), kind);
    if let Some(page) = self.batch_pages.get(&key) {
      return page.clone();
    }
    let mut files = regular_files(dir);
    if kind == DirKind::Body {
      files.retain(|path| {
        path.extension().and_then(|extension| extension.to_str()) == Some(BODY_LOG_EXTENSION)
          && path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| !SESSION_LOG_SIDECAR_SUFFIXES.iter().any(|suffix| name.ends_with(suffix)))
      });
    }
    let walk = self.dir_walks.entry(key.clone()).or_default();
    let start = match &walk.after {
      | Some(after) => files
        .iter()
        .position(|path| path.file_name().and_then(|name| name.to_str()).is_some_and(|name| name > after.as_str()))
        .unwrap_or(files.len()),
      | None => 0,
    };
    let page: Vec<PathBuf> = files.iter().skip(start).take(DIR_PAGE_ENTRIES).cloned().collect();
    walk.seen.extend(page.iter().cloned());
    if start + page.len() >= files.len() {
      walk.full = Some(std::mem::take(&mut walk.seen));
      walk.after = None;
    } else {
      walk.after = page.last().and_then(|path| path.file_name()).map(|name| name.to_string_lossy().into_owned());
    }
    self.batch_pages.insert(key, page.clone());
    page
  }

  /// 最後に完了した巡回のファイル全部。まだ1周していない場合は `None` です。
  pub(super) fn dir_full_set(&self, dir: &Path, kind: DirKind) -> Option<std::collections::BTreeSet<PathBuf>> {
    self.dir_walks.get(&(dir.to_path_buf(), kind)).and_then(|walk| walk.full.clone())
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
    // 本体ログの巡回ページは、読みのたびに新しいページへ進めます。
    if let Some(dir) = &logs_dir {
      self.batch_pages.remove(&(dir.clone(), DirKind::Body));
    }
    let missing = logs_dir.is_none();
    let mut records = Vec::new();
    let mut record_files = Vec::new();
    let mut skipped = 0;
    let mut bytes_read = 0;
    let mut skipped_head = false;
    let mut restarted = false;

    let files = logs_dir.as_deref().map(|dir| self.log_dir_page(dir, DirKind::Body)).unwrap_or_default();
    for path in files {
      if self.input_budget == 0 {
        break;
      }
      let Ok(metadata) = fs::metadata(&path) else {
        continue;
      };
      let size = metadata.len();
      let inode = metadata.ino();
      let (start, from_tail, discarding) = match self.cursors.get(&path) {
        | Some(cursor) if cursor.inode == inode && size >= cursor.offset => (cursor.offset, false, cursor.discarding),
        | _ => {
          restarted = true;
          match self.initial_read {
            | InitialRead::Tail(limit) if size > limit => (size - limit, true, false),
            | InitialRead::Tail(_) | InitialRead::Start => (0, false, false),
          }
        },
      };
      // 末尾から読むときは、範囲の直前の1バイトも読み、範囲の先頭が行頭かを確かめる。
      // 行頭でなければ、先頭の部分行は知らせずに読み捨てます。
      let read_from = if from_tail { start - 1 } else { start };
      let Ok(mut file) = File::open(&path) else {
        continue;
      };
      if file.seek(SeekFrom::Start(read_from)).is_err() {
        continue;
      }
      let mut pump = if from_tail { LinePump::discarding_prefix(file) } else { LinePump::new(file, discarding) };
      let filename = path
        .strip_prefix(run_dir)
        .map(|relative| relative.to_string_lossy().replace('\\', "/"))
        .unwrap_or_else(|_| path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default());
      pump.run(&mut self.input_budget, &mut |line| match line {
        | PumpedLine::Oversized => skipped += 1,
        | PumpedLine::Complete(line) => {
          let line = line.strip_suffix(b"\n").unwrap_or(line);
          if line.is_empty() {
            return;
          }
          let Ok(text) = std::str::from_utf8(line) else {
            skipped += 1;
            return;
          };
          let Ok(mut record) = serde_json::from_str::<Value>(text) else {
            skipped += 1;
            return;
          };
          if !record.is_object() {
            skipped += 1;
            return;
          }
          sanitize(&mut record);
          records.push(record);
          record_files.push(filename.clone());
        },
      });
      bytes_read += pump.pulled().saturating_sub(u64::from(from_tail));
      if from_tail {
        if !pump.prefix_done() {
          // 改行が無ければ完結した行が無いため、読み位置を持たずに次回も末尾から読み直す。
          continue;
        }
        skipped_head = true;
      }
      self.cursors.insert(path, Cursor { offset: read_from + pump.consumed(), inode, discarding: pump.discarding() });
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
#[path = "../run_log_tasks_yaml_tests.rs"]
mod tasks_yaml_tests;

#[cfg(test)]
#[path = "../run_log_sanitize_tests.rs"]
mod sanitize_tests;
