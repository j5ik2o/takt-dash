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
  io::{self, Seek, SeekFrom},
  os::unix::fs::MetadataExt,
  path::{Component, Path, PathBuf},
};

use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::Value;

use crate::domain::RunSlug;

mod content;
mod projection;
mod pump;
mod session;

pub use content::{
  read_instruction_content, read_instructions, read_report, ContentRead, Instruction, InstructionState,
  InstructionsRead, RunContent,
};
pub(crate) use projection::{mask_text, project_known_fields, public_kind, public_text, public_tool_name, sanitize};
use pump::{Cursor, LinePump, PumpedLine, LINE_MAX_BYTES, READ_CHUNK_BYTES};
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
/// ローカルの追記読み1バッチで読む入力バイトの総上限（本体・付随・セッション・
/// 活動集計の合算。issue #80 A1 の承認設計の入力側の予算）。
const BATCH_INPUT_MAX_BYTES: u64 = 1024 * 1024;
/// ログ用ディレクトリの巡回で、1バッチに処理するエントリの上限（issue #80 A1）。
/// 本体・付随・セッション・活動は、同じディレクトリでは同じ巡回を分け合います。
const DIR_PAGE_ENTRIES: usize = 64;
/// 解析・射影の作業領域の上限（issue #80 A1 の承認設計）。解釈済みの記録の
/// 大きさの見積もりがこの範囲に収まるよう、読みの途中で止めます。
const WORKING_MAX_BYTES: u64 = 2 * 1024 * 1024;
/// 作業領域の見積もりがこの値に達したら読みを止めます。上限との差は、止める
/// までに渡す最後の1行の分と、見積もりと実際のヒープの差の分です。
const WORKING_TRIP_BYTES: u64 = WORKING_MAX_BYTES - 384 * 1024;

/// 解釈済みの記録1件の大きさの見積もり。値そのものに加えて、オブジェクトの
/// 項目表と文字列の中身の分まで数えます。項目表は BTreeMap で、葉ノード1件
/// （11項目まで）が約640バイトを確保します。文字列の中身や項目表を数えなかった
/// 見積もりは、短い行の記録で実際のヒープの5分の1ほどしかありませんでした。
fn record_work_estimate(record: &Value) -> u64 {
  std::mem::size_of::<Value>() as u64 + value_heap_estimate(record)
}

fn value_heap_estimate(value: &Value) -> u64 {
  match value {
    | Value::String(text) => text.len() as u64,
    | Value::Array(items) => {
      items.len() as u64 * std::mem::size_of::<Value>() as u64 + items.iter().map(value_heap_estimate).sum::<u64>()
    },
    | Value::Object(map) => {
      let nodes = (map.len() as u64).div_ceil(11);
      nodes * 640 + map.iter().map(|(key, item)| key.len() as u64 + value_heap_estimate(item)).sum::<u64>()
    },
    | _ => 0,
  }
}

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
  pub records:             Vec<Value>,
  /// `records` と同じ順序の、run ディレクトリからの相対ファイル名。
  pub record_files:        Vec<String>,
  /// 解釈できずに飛ばした行の件数。
  pub skipped:             usize,
  /// この読みで最後に現れた workflow_start より後で飛ばした行の件数。読みの
  /// 中に workflow_start が無ければ、飛ばした行のすべてが現在の世代へ帰属
  /// するため `skipped` と同じです。欠落を入力順に世代へ帰属させるために
  /// 使います。
  pub skipped_after_start: usize,
  /// 本体ログの置き場が残っていない。
  pub missing:             bool,
  /// この呼び出しで読んだ本体ログのバイト数の合計。末尾から読み始めるときに、範囲の直前が行の
  /// 区切りかを確かめるために読む1バイトは含めません。
  pub bytes_read:          u64,
  /// 末尾の範囲から読み始め、範囲より前の記録を読んでいないファイルがあった。
  pub skipped_head:        bool,
  /// 読み位置を使わずに読み始めたファイル（初めて読む、縮小した、置き換わった）があった。
  pub restarted:           bool,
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
  /// 組み立て中の未終端の行のバイト列。予算を使い切って止まった場合に残します。
  partial:    Vec<u8>,
  /// 末尾から読み始めるときの境界の探索の途中経過（探索済みの位置と、そこまで
  /// で最後に見た改行の位置）。探索が終わるまでは開始位置を確定せず、通常の
  /// 読み捨てとは分けます。予算を使い切っても、次回はここから探索を続けます。
  seek:       Option<(u64, Option<u64>)>,
}

/// ディレクトリ巡回の1頁が返る時点の周回の状態。`Completed` は正常終了、
/// `Failed` は列挙のエラーがあったままの終了、`Open` は周回の途中です。
/// 消失の確定に使えるのは、正常終了した周回だけです。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DirPageOutcome {
  Open,
  Completed,
  Failed,
}

/// ログ用ディレクトリの巡回の状態。1バッチでは最大で [`DIR_PAGE_ENTRIES`] 件を
/// 処理し、残りは次のバッチへ持ち越します。持ち越すのは列挙の位置だけです。
/// 列挙はイテレータを保持して少しずつ進め、ディレクトリの全件を先に集めることは
/// しません（実際に readdir が返すエントリの数が、バッチの枠を決めます）。
#[derive(Debug, Clone, Default)]
struct DirWalk {
  /// 列挙の続き。イテレータの位置としてだけ持ち越します。読み取りの複製では
  /// 共有します（位置の前進は、複製を捨てても戻りません）。
  pending:   Option<std::sync::Arc<std::sync::Mutex<fs::ReadDir>>>,
  /// 取り出した頁。バッチの中では全入口が同じ頁を使い、バッチが確定するまで
  /// 残します。途中で取り消されたバッチの頁は、次のバッチがそのまま再生します。
  page:      Option<Vec<PathBuf>>,
  /// 今の周回の列挙が終わったか。
  exhausted: bool,
  /// 今の周回で列挙のエラーがあったか。エラーのある周回は正常完了とは
  /// 区別し、消失の確定には使いません。
  errored:   bool,
  /// 今の周回で処理したファイル。周回が終わるまで保持します。
  seen:      std::collections::BTreeSet<PathBuf>,
  /// 最後に完了した周回のファイル全部。消えたファイルの状態を捨てる判定に使います。
  full:      Option<std::collections::BTreeSet<PathBuf>>,
  /// 完了した周回の数。読み位置を最後に観測した周回と、完了した周回との
  /// 前後関係を判定するために数えます。
  rounds:    u64,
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
  project_cwd: PathBuf,
  worktrees_root: PathBuf,
  cursors: BTreeMap<PathBuf, Cursor>,
  initial_read: InitialRead,
  sessions: BTreeMap<PathBuf, SessionFileState>,
  session_record_cursors: BTreeMap<PathBuf, Cursor>,
  /// 付随・セッションの読み位置を最後に観測したときの、そのディレクトリで
  /// 完了していた巡回の数。完了した巡回による消失の確定は、この数より後の
  /// 周回に対してだけ行います。
  session_record_cursor_rounds: std::collections::HashMap<PathBuf, u64>,
  /// このバッチで読んでよい残りバイト数。本体・付随・セッション・活動集計で共有します。
  /// 既定は無制限で、追記読みのバッチ（[`RunLogReader::begin_input_batch`]）だけが
  /// 1 MiB の上限を適用します。要約・詳細の集計読みは従来どおり全体を読みます。
  input_budget: u64,
  /// ログ用ディレクトリの巡回の状態（ディレクトリごと）。本体・付随・セッション・
  /// 活動は、同じディレクトリでは同じ巡回を分け合います。
  dir_walks: BTreeMap<PathBuf, std::sync::Arc<std::sync::Mutex<DirWalk>>>,
  /// phase1-execution の初回選択が終わったか。初回は最近の異なる3ステップを
  /// 優先します（issue #80 A1）。
  phase1_started: bool,
  /// phase1-execution で初回の読みを済ませたファイル。未導入のファイルは
  /// 次のバッチの巡回で末尾から読みます。
  phase1_introduced: std::collections::BTreeSet<PathBuf>,
  /// phase1-execution の巡回で最後に選んだステップ。次はその次のステップから
  /// 再開します。
  phase1_last_step: Option<String>,
  /// phase1-execution のステップごとに、最後に選んだファイル。導入済みの
  /// ファイルだけが残るステップでは、このファイルの次から巡回します。
  phase1_last_file: std::collections::HashMap<String, PathBuf>,
  /// このバッチで選んだ phase1-execution のファイル。記録と活動で分け合います。
  phase1_batch: Option<Vec<PathBuf>>,
  /// 活動の読みを始めた phase1-execution のファイル。初めてのファイルだけ
  /// 末尾から読みます。
  phase1_activity_started: std::collections::BTreeSet<PathBuf>,
  /// このバッチの待ち手の生存を表す印。消えたら新しい読みを始めません。
  batch_guard: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
  /// このバッチで解釈した記録の大きさの見積もりの合計。本体・付随・セッションの
  /// 記録で分け合い、作業領域の上限を種別の合算で効かせます。
  batch_work: u64,
  /// このバッチの作業領域の上限の印。見積もりが上限近くに達したら消し、各読みの
  /// ポンプが次の行へ進まないようにします。
  batch_cap: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
  /// 初回の集計読みで、末尾読みの範囲を run 全体の入力予算として使ったか。
  /// 予算は一度だけ作り、本体の各ファイルと境界の確認読みで消費します。
  initial_budget_used: bool,
  /// このバッチで列挙してよいエントリの残り。本体・付随・セッション・活動の
  /// ディレクトリで分け合います。バッチの外では無制限です。
  enum_left: usize,
  /// 消費済みの入力ファイル（付随・セッション）が置き換わるか縮小したか。
  /// 集計側が世代を切り直す判定に使い、読み取ると消えます。
  source_replaced: bool,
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
      session_record_cursor_rounds: std::collections::HashMap::new(),
      input_budget: u64::MAX,
      dir_walks: BTreeMap::new(),
      phase1_started: false,
      phase1_introduced: std::collections::BTreeSet::new(),
      phase1_last_step: None,
      phase1_last_file: std::collections::HashMap::new(),
      phase1_batch: None,
      phase1_activity_started: std::collections::BTreeSet::new(),
      batch_guard: None,
      batch_work: 0,
      batch_cap: None,
      initial_budget_used: false,
      enum_left: usize::MAX,
      source_replaced: false,
    }
  }

  /// 追記読みの新しいバッチを始める。入力予算を1 MiBへ戻します。巡回の頁は
  /// 前のバッチが確定しなかった場合に残っていることがあり、その場合は同じ頁を
  /// 再生します。集計側が、追記読み（v0・v1 の窓）の先頭で1回だけ呼びます。
  pub fn begin_input_batch(&mut self, guard: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>) {
    self.input_budget = BATCH_INPUT_MAX_BYTES;
    self.phase1_batch = None;
    self.batch_guard = guard;
    self.batch_work = 0;
    self.batch_cap = Some(std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true)));
    self.enum_left = DIR_PAGE_ENTRIES;
  }

  /// 入力バッチを終える。予算と待ち手の印を既定へ戻し、バッチの外の読みが
  /// 前のバッチの印で止まらないようにします。巡回の頁は、このバッチが確定
  /// する場合（待ち手が残っている場合）だけ消費します。待ち手が離れて確定
  /// しなかったバッチの頁は残し、次のバッチが同じ頁を再生できるようにします。
  ///
  /// バッチが確定したかを返します。集計の採用は、この値で判断します。頁の
  /// 消費と集計の採用が別々の生存確認で分かれると、集計だけが戻って列挙の
  /// 位置だけが進むことがあるため、判断はここで1回だけ行います。
  pub fn end_input_batch(&mut self) -> bool {
    let committed = self.batch_active();
    self.input_budget = u64::MAX;
    self.phase1_batch = None;
    self.batch_guard = None;
    self.batch_cap = None;
    self.enum_left = usize::MAX;
    if committed {
      for walk in self.dir_walks.values() {
        walk.lock().unwrap_or_else(|error| error.into_inner()).page = None;
      }
    }
    committed
  }

  /// 消費済みの入力ファイルが置き換わるか縮小したかを返し、印を消します。
  pub(super) fn take_source_replaced(&mut self) -> bool {
    std::mem::take(&mut self.source_replaced)
  }

  /// このバッチの待ち手がまだいるか。待ち手がいない場合は新しい読みを始めません。
  pub(super) fn batch_active(&self) -> bool {
    self.batch_guard.as_ref().is_none_or(|active| active.load(std::sync::atomic::Ordering::SeqCst))
  }

  /// ログ用ディレクトリを巡回し、このバッチで処理するファイル（最大で
  /// [`DIR_PAGE_ENTRIES`] 件）を返す。巡回はバッチをまたいで続きを持ち、
  /// 1周したら次のバッチからは先頭へ戻ります。同じバッチの中では同じページを
  /// 返します（本体・付随・セッション・活動が同じ対象を見ます）。列挙は
  /// イテレータから少しずつ取り出し、実際に readdir が返すエントリの合計が
  /// 1バッチで [`DIR_PAGE_ENTRIES`] 件を超えることはありません（ファイルでない
  /// エントリも数えます）。取り出した分の中では名前順に処理します。
  pub(super) fn log_dir_page(&mut self, dir: &Path) -> (Vec<PathBuf>, DirPageOutcome) {
    let key = dir.to_path_buf();
    let walk = self
      .dir_walks
      .entry(key)
      .or_insert_with(|| std::sync::Arc::new(std::sync::Mutex::new(DirWalk::default())))
      .clone();
    let mut walk = walk.lock().unwrap_or_else(|error| error.into_inner());
    if let Some(page) = &walk.page {
      return (page.clone(), DirPageOutcome::Open);
    }
    if walk.pending.is_none() && !walk.exhausted {
      match fs::read_dir(dir) {
        | Ok(entries) => walk.pending = Some(std::sync::Arc::new(std::sync::Mutex::new(entries))),
        | Err(_) => {
          walk.exhausted = true;
          walk.errored = true;
        },
      }
    }
    let mut files: Vec<PathBuf> = Vec::new();
    if let Some(pending) = walk.pending.clone() {
      let mut entries = pending.lock().unwrap_or_else(|error| error.into_inner());
      while files.len() < DIR_PAGE_ENTRIES && self.enum_left > 0 {
        match entries.next() {
          | Some(Ok(entry)) => {
            self.enum_left -= 1;
            match entry.file_type() {
              | Ok(file_type) if file_type.is_file() => files.push(entry.path()),
              | Ok(_) => {},
              | Err(_) => walk.errored = true,
            }
          },
          | Some(Err(_)) => {
            self.enum_left -= 1;
            walk.errored = true;
          },
          | None => {
            walk.exhausted = true;
            break;
          },
        }
      }
      if walk.exhausted {
        walk.pending = None;
      }
    }
    files.sort();
    walk.seen.extend(files.iter().cloned());
    let mut outcome = DirPageOutcome::Open;
    if walk.exhausted {
      if walk.errored {
        // エラーのある周回は正常完了として扱いません。完了した周回の集合と
        // 番号は前の正常な周回のまま保ち、今の周回の途中経過は捨てて、次の
        // 読みで列挙をやり直します。取り出した頁そのものは通常どおり返し、
        // 記録の読みは続けます。
        walk.seen.clear();
        walk.errored = false;
        outcome = DirPageOutcome::Failed;
      } else {
        walk.full = Some(std::mem::take(&mut walk.seen));
        walk.rounds += 1;
        outcome = DirPageOutcome::Completed;
      }
      walk.exhausted = false;
    }
    walk.page = Some(files.clone());
    (files, outcome)
  }

  /// 最後に完了した巡回のファイル全部。まだ1周していない場合は `None` です。
  pub(super) fn dir_full_set(&self, dir: &Path) -> Option<std::collections::BTreeSet<PathBuf>> {
    self.dir_walks.get(dir).and_then(|walk| walk.lock().unwrap_or_else(|error| error.into_inner()).full.clone())
  }

  /// 完了した巡回の数。まだ巡回を始めていない場合は0です。
  pub(super) fn dir_completed_round(&self, dir: &Path) -> u64 {
    self.dir_walks.get(dir).map_or(0, |walk| walk.lock().unwrap_or_else(|error| error.into_inner()).rounds)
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
    // バッチの外の集計読みでは、巡回の頁を持ち越さず、この読みで新しい頁を
    // 引きます（後続の付随・セッション入口は同じ頁を分け合います）。バッチの
    // 中では頁を確定まで残し、取り消されたバッチが同じ頁を再生できるように
    // します。バッチの判定は batch_cap で行います（入力予算は読みで減るため、
    // 予算の値そのものは区別に使えません）。
    if self.batch_cap.is_none() {
      if let Some(dir) = &logs_dir {
        if let Some(walk) = self.dir_walks.get(dir) {
          walk.lock().unwrap_or_else(|error| error.into_inner()).page = None;
        }
      }
    }
    let missing = logs_dir.is_none();
    let mut records = Vec::new();
    let mut record_files = Vec::new();
    let mut skipped = 0;
    let mut skipped_after_start = 0;
    let mut bytes_read = 0;
    let mut skipped_head = false;
    let mut restarted = false;

    // 解析の作業領域の上限は、追記読みのバッチと、末尾から読む読み取りでだけ
    // 数えます。バッチでは、本体・付随・セッションの記録で1つの見積もりと印を
    // 分け合い、種別ごとに上限まで使うことが無いようにします。要約・詳細の
    // 先頭からの読みは、記録そのものが結果であるため対象外です。
    let in_batch = self.input_budget != u64::MAX;
    let cap = if in_batch {
      self.batch_cap.clone()
    } else if matches!(self.initial_read, InitialRead::Tail(_)) {
      Some(std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true)))
    } else {
      None
    };
    // バッチでは、見積もりの合計を呼び出しの始めに引き継いで終わりに戻し、
    // 本体・付随・セッションの呼び出しをまたいで合算します。
    let mut work: u64 = if in_batch { self.batch_work } else { 0 };
    // 初回の集計読みでは、末尾読みの範囲を run 全体の入力予算として一度だけ
    // 作り、本体の各ファイルと境界の確認読みで消費します（issue #80 A1）。
    // バッチの読みはバッチ自身の予算で数えるため対象にしません。予算を使い
    // 切った場合は、残りの候補を次回へ持ち越します。
    let initial_limit = match self.initial_read {
      | InitialRead::Tail(limit) if self.batch_cap.is_none() && !self.initial_budget_used => Some(limit),
      | _ => None,
    };
    if let Some(limit) = initial_limit {
      self.initial_budget_used = true;
      // 予算は境界の確認読み（範囲の直前の1バイト）も含めて数えます。範囲
      // そのものを最後まで読めるよう、予算は範囲に確認読みの1バイトを
      // 足した大きさにします。
      self.input_budget = limit + 1;
    }
    // バッチの中では1頁だけを処理します。バッチの外の集計読み（旧詳細・
    // 要約）では、候補の到達を1頁で打ち切らず、巡回の周回が終わるまで頁を
    // 進めます。周回は正常終了でもエラー終了でも1回で止め、予算を使い切った
    // 場合と待ち手が離れた場合も止めます。
    loop {
      let (mut files, outcome) =
        logs_dir.as_deref().map(|dir| self.log_dir_page(dir)).unwrap_or((Vec::new(), DirPageOutcome::Open));
      files.retain(|path| {
        path.extension().and_then(|extension| extension.to_str()) == Some(BODY_LOG_EXTENSION)
          && path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| !SESSION_LOG_SIDECAR_SUFFIXES.iter().any(|suffix| name.ends_with(suffix)))
      });
      for path in files {
        if self.input_budget == 0 || !self.batch_active() {
          break;
        }
        let Ok(metadata) = fs::metadata(&path) else {
          continue;
        };
        let size = metadata.len();
        let inode = metadata.ino();
        let (start, from_tail, discarding, partial) = match self.cursors.get(&path) {
          | Some(cursor)
            if cursor.inode == inode
              && size >= cursor.offset + if cursor.discarding { 0 } else { cursor.partial.len() as u64 } =>
          {
            (cursor.offset, false, cursor.discarding, cursor.partial.clone())
          },
          | _ => {
            // 読み直しになるのは、読み位置を持つファイルが置き換わったか
            // 縮んだときと、読み位置がまだ無い（すべて捨てた直後を含む）とき
            // だけです。ほかのファイルの読み位置が残っている状態で前回まで
            // 無かったファイルが現れた場合は、既存の窓の世代と読み位置を
            // 保ったまま、そのファイルを新しい追記として読みます（issue #80 A1）。
            if self.cursors.contains_key(&path) || self.cursors.is_empty() {
              restarted = true;
            }
            match self.initial_read {
              | InitialRead::Tail(limit) if size > limit => (size - limit, true, false, Vec::new()),
              | InitialRead::Tail(_) | InitialRead::Start => (0, false, false, Vec::new()),
            }
          },
        };
        // 末尾から読むときは、範囲の直前の1バイトも読み、範囲の先頭が行頭かを確かめる。
        // 行頭でなければ、先頭の部分行は知らせずに読み捨てます。続きから読むときは、
        // 組み立て中の行のバイト列の分だけ先から読みます（その分は消費済みの位置に
        // 含まれません）。
        let read_from = if from_tail { start - 1 } else { start + partial.len() as u64 };
        let Ok(mut file) = File::open(&path) else {
          continue;
        };
        if file.seek(SeekFrom::Start(read_from)).is_err() {
          continue;
        }
        let base = if from_tail { LinePump::discarding_prefix(file) } else { LinePump::new(file, partial, discarding) };
        let mut pump = base.with_stop(self.batch_guard.clone()).with_cap(cap.clone());
        let filename = path
          .strip_prefix(run_dir)
          .map(|relative| relative.to_string_lossy().replace('\\', "/"))
          .unwrap_or_else(|_| path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default());
        pump.run(&mut self.input_budget, &mut |line| match line {
          | PumpedLine::Oversized => {
            skipped += 1;
            skipped_after_start += 1;
          },
          | PumpedLine::Complete(line) => {
            let line = line.strip_suffix(b"\n").unwrap_or(line);
            if line.is_empty() {
              return;
            }
            let Ok(text) = std::str::from_utf8(line) else {
              skipped += 1;
              skipped_after_start += 1;
              return;
            };
            let Ok(mut record) = serde_json::from_str::<Value>(text) else {
              skipped += 1;
              skipped_after_start += 1;
              return;
            };
            if !record.is_object() {
              skipped += 1;
              skipped_after_start += 1;
              return;
            }
            sanitize(&mut record);
            if record.get("type").and_then(Value::as_str) == Some("workflow_start") {
              // 新しい世代が始まるため、ここより前で飛ばした行は前の世代へ
              // 帰属させ、数え直します。
              skipped_after_start = 0;
            }
            if let Some(cap) = &cap {
              work += record_work_estimate(&record);
              if work >= WORKING_TRIP_BYTES {
                cap.store(false, std::sync::atomic::Ordering::SeqCst);
              }
            }
            records.push(record);
            record_files.push(filename.clone());
          },
        });
        bytes_read += pump.pulled().saturating_sub(u64::from(from_tail));
        if from_tail {
          if !pump.prefix_done() {
            // 末尾の範囲に改行が無く、部分行の読み捨てが終わりませんでした。読み捨ての
            // 続きから再開できるよう位置を残し、変わらない末尾を読み直さないように
            // します。範囲の先頭が部分行の途中であることと、範囲より前を読んで
            // いないことは、この時点で確定しているため、欠落として数えます。
            skipped_head = true;
            let partial = pump.take_partial();
            let offset = read_from + pump.consumed();
            self.cursors.insert(path, Cursor { offset, inode, discarding: true, partial });
            continue;
          }
          skipped_head = true;
        }
        if discarding && !pump.discarding() && matches!(self.initial_read, InitialRead::Tail(_)) {
          // 前回までの読みで始めた先頭の読み捨てが、この読みで終わりました。
          // 範囲より前を読んでいない欠落は、この読みで確定します。
          skipped_head = true;
        }
        let partial = pump.take_partial();
        let offset = if from_tail { read_from + pump.consumed() } else { start + pump.consumed() };
        self.cursors.insert(path, Cursor { offset, inode, discarding: pump.discarding(), partial });
      }
      if self.batch_cap.is_some() || logs_dir.is_none() {
        break;
      }
      if outcome != DirPageOutcome::Open {
        // 周回が正常終了でもエラー終了でも、この読みはここで止めます。
        // エラーのある周回をその場で繰り返すと、同期の読みが進みません。
        break;
      }
      if initial_limit.is_some() && self.input_budget == 0 {
        break;
      }
      if !self.batch_active() {
        break;
      }
      // 次の頁を引くために、今の頁を手放します。
      if let Some(dir) = &logs_dir {
        if let Some(walk) = self.dir_walks.get(dir) {
          walk.lock().unwrap_or_else(|error| error.into_inner()).page = None;
        }
      }
    }

    if initial_limit.is_some() {
      self.input_budget = u64::MAX;
    }
    if in_batch {
      self.batch_work = work;
    }
    BodyLogRead { records, record_files, skipped, skipped_after_start, missing, bytes_read, skipped_head, restarted }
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

#[cfg(test)]
mod tail_boundary_tests {
  use super::*;

  #[test]
  fn body_tail_keeps_the_initial_head_omission_when_the_boundary_spans_batches() {
    let root = tempfile::tempdir().unwrap();
    let logs = root.path().join("logs");
    std::fs::create_dir(&logs).unwrap();
    let mut body = vec![b'x'; 400];
    body[399] = b'\n';
    let row = serde_json::json!({"type":"step_start","step":"after-boundary"});
    body.extend_from_slice(row.to_string().as_bytes());
    body.resize(511, b' ');
    body.push(b'\n');
    std::fs::write(logs.join("session.jsonl"), body).unwrap();

    let tail_bytes = 256;
    let first_budget = 16;
    let mut reader =
      RunLogReader::with_initial_read(root.path().into(), root.path().into(), InitialRead::Tail(tail_bytes));
    reader.begin_input_batch(None);
    reader.input_budget = first_budget;
    let prefix = reader.read_body_log(root.path());
    assert!(prefix.records.is_empty(), "the budget cannot reach the complete record");
    assert!(reader.end_input_batch());

    reader.begin_input_batch(None);
    // Allow the unread part of the tail and its preceding boundary byte.
    reader.input_budget = tail_bytes + 1 - first_budget;
    let resumed = reader.read_body_log(root.path());
    assert!(reader.end_input_batch());
    assert_eq!(resumed.records.iter().map(|row| &row["step"]).collect::<Vec<_>>(), [&row["step"]]);
    assert!(prefix.skipped_head || resumed.skipped_head, "partial tail discovery must still identify the omitted head");
  }
}
