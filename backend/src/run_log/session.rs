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
//!
//! phase1-execution のファイルは、1バッチに最大3件まで読みます。初回は更新時刻が
//! 新しい異なる3ステップを優先し、各ステップ1ファイルだけを選びます。以後は
//! ステップ間で巡回し、未導入のファイルから再開します。活動の読みでは、初めて
//! 読むファイルだけ末尾64 KiBから読み、1ファイルあたり50行までを数えます。

#[cfg(test)]
use std::fs;
use std::{
  fs::File,
  io::{Read, Seek, SeekFrom},
  os::unix::fs::MetadataExt,
  path::{Path, PathBuf},
  sync::atomic::Ordering,
};

use chrono::{DateTime, Utc};
use serde_json::Value;

use super::{
  contained_dir, projection::record_kind, public_kind, public_tool_name, record_work_estimate, sanitize, Cursor,
  LinePump, PumpedLine, RunLogReader, SessionActivity, SessionFileState, SessionRecordSeek, LINE_MAX_BYTES,
  LOGS_DIRECTORY, PHASE1_DIRECTORY, READ_CHUNK_BYTES, SESSION_RECORD_SIDECARS, TOOL_USE_MARKER, WORKING_TRIP_BYTES,
};
use crate::run_files::local;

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
  pub records:      Vec<SessionRecord>,
  /// 解釈できずに飛ばした行の件数。
  pub skipped:      usize,
  /// 初めて読む phase1 のファイルで、末尾64 KiB より前を読み飛ばしたか。
  /// 読み飛ばした履歴があることを、集計側の欠落の印へ伝えます。
  pub skipped_head: bool,
}

/// 1バッチに読む phase1-execution のファイルの上限（issue #80 A1）。
const PHASE1_FILES_PER_BATCH: usize = 3;
/// 活動の初回読みで末尾から読む大きさ（issue #80 A1）。
const ACTIVITY_TAIL_BYTES: u64 = 64 * 1024;
/// 活動で1ファイルから1バッチに読む行の上限（issue #80 A1）。
const ACTIVITY_LINES_PER_FILE: usize = 50;

/// phase1-execution の記録を、v1 の窓へ採番してよい形か。正常な `provider_event`
/// （`event` がオブジェクト）と、`kind` を持たない古い形でも公開分類を確定できる
/// 種類だけを受け付けます。`content_chunk` や、`event` が文字列・配列・null の
/// 行は、位置だけを進めて採番しません。
fn accepted_session_record(record: &Value) -> bool {
  match record.get("kind").and_then(Value::as_str) {
    | Some("provider_event") => record.get("event").is_some_and(Value::is_object),
    | Some(_) => false,
    | None => {
      record.get("event").is_none_or(Value::is_object)
        && record_kind(record).is_some_and(|kind| public_kind(kind) != "unknown")
    },
  }
}

/// phase1-execution のファイル名からステップの鍵を作る。実物の名前は右から
/// 「ステップ名-整数-UUID.jsonl」に分解でき、ハイフン入りのステップ名も右から
/// 分解します。その形でなければ、ファイル名全体をそのファイルだけの鍵とします。
fn phase1_step_key(path: &Path) -> String {
  let name = path.file_name().and_then(|name| name.to_str()).unwrap_or_default();
  let stem = name.strip_suffix(".jsonl").unwrap_or(name);
  let segments: Vec<&str> = stem.split('-').collect();
  if segments.len() >= 7 {
    let uuid = &segments[segments.len() - 5..];
    let uuid_shaped = uuid[0].len() == 8
      && uuid[1].len() == 4
      && uuid[2].len() == 4
      && uuid[3].len() == 4
      && uuid[4].len() == 12
      && uuid.iter().all(|part| part.chars().all(|character| character.is_ascii_hexdigit()));
    let iteration = segments[segments.len() - 6];
    if uuid_shaped && !iteration.is_empty() && iteration.chars().all(|character| character.is_ascii_digit()) {
      return segments[..segments.len() - 6].join("-");
    }
  }
  name.to_owned()
}

impl RunLogReader {
  /// このバッチで読む phase1-execution のファイル（最大で
  /// [`PHASE1_FILES_PER_BATCH`] 件）を返す。記録と活動で同じ選択を分け合います。
  ///
  /// 初回は更新時刻が新しい異なるステップを優先し、各ステップ1ファイルだけを
  /// 選びます（同時刻は相対名順）。以後はステップ間で巡回し、前回選んだステップ
  /// の次から再開して、未導入のファイルを優先します。
  pub(super) fn phase1_selection(&mut self, run_dir: &Path) -> Vec<PathBuf> {
    // バッチの中だけ、記録と活動が同じ選択を分け合います。バッチの外の
    // 活動の読みは呼び出しごとに列挙し直し、後から増えたファイルを
    // 前回の空の選択で隠しません。
    if self.batch_cap.is_some() {
      if let Some(selection) = &self.phase1_batch {
        return selection.clone();
      }
      let selection = self.compute_phase1_selection(run_dir);
      self.phase1_batch = Some(selection.clone());
      return selection;
    }
    self.phase1_batch = None;
    self.compute_phase1_selection(run_dir)
  }

  fn compute_phase1_selection(&mut self, run_dir: &Path) -> Vec<PathBuf> {
    let Some(dir) = contained_dir(run_dir, &Path::new(LOGS_DIRECTORY).join(PHASE1_DIRECTORY)) else {
      return Vec::new();
    };
    let page: Vec<PathBuf> =
      if self.batch_cap.is_some() { self.log_dir_page(&dir).0 } else { super::regular_files(&dir) };
    // phase1-execution の活動集計と記録は通常の `.jsonl` だけを対象にする。
    // 非 JSONL の通常ファイルは開かない。
    let page: Vec<PathBuf> = page
      .into_iter()
      .filter(|path| path.extension().and_then(|extension| extension.to_str()) == Some("jsonl"))
      .collect();
    if page.is_empty() && !self.phase1_started && self.phase1_introduced.is_empty() {
      return Vec::new();
    }
    let mut files: Vec<(PathBuf, String, Option<std::time::SystemTime>)> = page
      .iter()
      .map(|path| {
        let modified = local::metadata(path).and_then(|metadata| metadata.modified()).ok();
        (path.clone(), phase1_step_key(path), modified)
      })
      .collect();
    let mut picked: Vec<PathBuf> = Vec::new();
    if !self.phase1_started {
      self.phase1_started = true;
      files.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.cmp(&b.0)));
      let mut steps = std::collections::HashSet::new();
      for (path, step, _) in &files {
        if picked.len() >= PHASE1_FILES_PER_BATCH {
          break;
        }
        if steps.insert(step.clone()) {
          picked.push(path.clone());
        }
      }
    } else {
      // 未導入のファイルは、今の頁にあるものだけを、更新時刻の新しい順に
      // 1ステップにつき1ファイル選びます。
      let mut page_steps: Vec<String> =
        files.iter().map(|(_, step, _)| step.clone()).collect::<std::collections::BTreeSet<_>>().into_iter().collect();
      if let Some(last) = &self.phase1_last_step {
        if let Some(position) = page_steps.iter().position(|step| step == last) {
          page_steps.rotate_left(position + 1);
        }
      }
      for step in &page_steps {
        if picked.len() >= PHASE1_FILES_PER_BATCH {
          break;
        }
        let mut fresh: Vec<&(PathBuf, String, Option<std::time::SystemTime>)> = files
          .iter()
          .filter(|(path, candidate_step, _)| candidate_step == step && !self.phase1_introduced.contains(path))
          .collect();
        fresh.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.cmp(&b.0)));
        if let Some((path, _, _)) = fresh.first() {
          picked.push((*path).clone());
        }
      }
      // 導入済みのファイルは、今の頁ではなく、導入済みの全体を辞書順で巡回
      // します。頁が変わって前回のステップが今の頁に無くても、巡回位置は
      // 全体の次のステップへ進み、各頁の先頭だけに飢餓化しません。同じ
      // ステップでは前回選んだファイルの次から再開します。
      if picked.len() < PHASE1_FILES_PER_BATCH {
        let mut introduced_steps: Vec<String> = self
          .phase1_introduced
          .iter()
          .map(|path| phase1_step_key(path))
          .collect::<std::collections::BTreeSet<_>>()
          .into_iter()
          .collect();
        if let Some(last) = &self.phase1_last_step {
          if let Some(position) = introduced_steps.iter().position(|step| step == last) {
            introduced_steps.rotate_left(position + 1);
          }
        }
        for step in &introduced_steps {
          if picked.len() >= PHASE1_FILES_PER_BATCH {
            break;
          }
          if picked.iter().any(|path| phase1_step_key(path) == *step) {
            continue;
          }
          let mut candidates: Vec<&PathBuf> =
            self.phase1_introduced.iter().filter(|path| phase1_step_key(path) == *step).collect();
          candidates.sort();
          if candidates.is_empty() {
            continue;
          }
          let picked_index = match self.phase1_last_file.get(step) {
            | Some(last) => candidates
              .iter()
              .position(|candidate| *candidate == last)
              .map_or(0, |index| (index + 1) % candidates.len()),
            | None => 0,
          };
          if let Some(path) = candidates.get(picked_index) {
            picked.push((*path).clone());
          }
        }
      }
    }
    if let Some(last) = picked.last() {
      self.phase1_last_step = Some(phase1_step_key(last));
    }
    for path in &picked {
      self.phase1_introduced.insert(path.clone());
      self.phase1_last_file.insert(phase1_step_key(path), path.clone());
    }
    picked
  }

  /// `logs/phase1-execution/` のセッションログを追記読みし、活動の印を返す。
  ///
  /// ファイルごとに読んだ位置と件数を持ち、追記分だけを数えます。書きかけの最終行は数えず、
  /// 置き換わったか縮小したファイルは先頭から数え直します。消えたファイルの件数は捨てます。
  /// 本体ログの読み位置には触れません。
  ///
  /// 読むファイルは記録と分け合う選択（1バッチに最大3件）に従います。今回
  /// 読まなかったファイルの件数と印は前回までの保持値がそのまま残り、活動の印が
  /// 後戻りすることはありません。初めて読むファイルは末尾64 KiBから読み、
  /// 1ファイルあたり50行までを数えます。再び選ばれたファイルは確定した位置から
  /// 続きを読みます。
  pub fn read_session_activity(&mut self, run_dir: &Path) -> SessionActivity {
    let files = self.phase1_selection(run_dir);
    if let Ok(root) = local::canonicalize(run_dir) {
      // 消えたファイルの件数は、その場で捨てます。巡回が1周する前でも、また
      // バッチの外の読みでも、現存するファイルの合計を返します。
      self.sessions.retain(|path, _| {
        !path.starts_with(&root)
          || !matches!(local::metadata(path), Err(error) if error.kind() == std::io::ErrorKind::NotFound)
      });
    }

    for path in files {
      if !self.batch_active() {
        break;
      }
      let Ok(metadata) = local::metadata(&path) else {
        continue;
      };
      let modified = metadata.modified().ok().map(DateTime::<Utc>::from);
      let fresh = SessionFileState {
        offset:     0,
        inode:      metadata.ino(),
        tool_uses:  0,
        last_tool:  None,
        modified:   None,
        discarding: false,
        partial:    Vec::new(),
        seek:       None,
      };
      let mut state = match self.sessions.remove(&path) {
        | Some(state)
          if state.inode == metadata.ino()
            && metadata.len() >= state.offset + if state.discarding { 0 } else { state.partial.len() as u64 } =>
        {
          state
        },
        | Some(_) => {
          // 消費済みのファイルが置き換わるか縮小しました。部分行まで含めた
          // 実際の再開位置より短くなった場合も、置き換えとして扱います。
          // 集計側が世代を切り直せるよう、印を立てて先頭から数え直します。
          // 同じファイルの記録側の位置も捨て、同じ置き換えを記録側が二度目に
          // 検出して世代をもう一度切り直すことがないようにします。
          self.source_replaced = true;
          self.session_record_cursors.remove(&path);
          self.session_record_cursor_rounds.remove(&path);
          self.session_record_seek.remove(&path);
          fresh
        },
        | None => fresh,
      };
      state.modified = modified;
      let first = !self.phase1_activity_started.contains(&path);
      if self.input_budget > 0 {
        read_session_file(&path, &mut state, &mut self.input_budget, self.batch_guard.clone(), first, metadata.len());
      }
      if state.offset > 0 {
        self.phase1_activity_started.insert(path.clone());
      }
      self.sessions.insert(path, state);
    }

    // 活動の印は、この run の全ファイルの保持状態から組み立てます。
    let mut activity = SessionActivity::default();
    if let Ok(root) = local::canonicalize(run_dir) {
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
  /// 1周して全ファイルを確認できた時点で捨てます。phase1-execution のファイルは
  /// 活動と分け合う選択（1バッチに最大3件）に従います。
  /// phase1 の記録は、正常な `provider_event`（`event` がオブジェクトの行）だけを
  /// 返します。対象でない行は読み位置だけを進め、採番も欠落の数えも行いません。
  /// 初めて読む phase1 のファイルは、活動と同じ末尾64 KiBの境界から読み、
  /// 1バッチに50行までを読みます。
  /// 読みは1バッチの入力予算（本体ログと活動集計とで共有する合計1 MiB）の範囲で
  /// 行い、予算を使い切った分は読み位置を残して次回へ回します。解釈できない行と
  /// 上限より長い行は、飛ばした件数として数えます。
  pub fn read_session_records(&mut self, run_dir: &Path) -> SessionRecordBatch {
    let mut targets: Vec<(PathBuf, &'static str)> = Vec::new();
    let mut logs_dir = None;
    let mut phase1_dir = None;
    if let Some(dir) = contained_dir(run_dir, Path::new(LOGS_DIRECTORY)) {
      for path in self.log_dir_page(&dir).0 {
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
          continue;
        };
        let sidecar = SESSION_RECORD_SIDECARS.iter().any(|suffix| name.ends_with(suffix));
        if sidecar {
          targets.push((path, "body"));
        }
      }
      logs_dir = Some(dir);
      if contained_dir(run_dir, &Path::new(LOGS_DIRECTORY).join(PHASE1_DIRECTORY)).is_some() {
        for path in self.phase1_selection(run_dir) {
          targets.push((path, "session"));
        }
        phase1_dir = contained_dir(run_dir, &Path::new(LOGS_DIRECTORY).join(PHASE1_DIRECTORY));
      }
    }
    if let Ok(root) = local::canonicalize(run_dir) {
      // 消えたファイルの読み位置は、そのファイルを最後に観測した周回より後に
      // 正常に完了した周回が、そのファイルを含まない場合にだけ捨てます。
      // 周回の途中で、前に完了した周回の集合だけを見て捨てると、今回の周回で
      // 読んだばかりのファイルの位置まで失い、次に列挙されたときに先頭から
      // 読み直してしまいます。phase1-execution は logs の内側にあるため、
      // より内側のディレクトリの状態を先に照合します。
      let mut states: Vec<(&Path, u64, Option<std::collections::BTreeSet<PathBuf>>)> = Vec::new();
      if let Some(dir) = &phase1_dir {
        states.push((dir, self.dir_completed_round(dir), self.dir_full_set(dir)));
      }
      if let Some(dir) = &logs_dir {
        states.push((dir, self.dir_completed_round(dir), self.dir_full_set(dir)));
      }
      let stamps = self.session_record_cursor_rounds.clone();
      self.session_record_cursors.retain(|path, _| {
        if !path.starts_with(&root) {
          return true;
        }
        let Some((_, rounds, full)) = states.iter().find(|(dir, _, _)| path.starts_with(*dir)) else {
          return true;
        };
        let Some(full) = full else {
          return true;
        };
        let observed = stamps.get(path).copied().unwrap_or(0);
        *rounds <= observed || full.contains(path)
      });
      self.session_record_cursor_rounds.retain(|path, _| self.session_record_cursors.contains_key(path));
      // 末尾探索の途中経過は、まだ読み位置を持たないファイルのものです。読み位置が
      // できたか、ファイルが消えたときだけ捨て、探索中のファイルの経過は次のバッチへ
      // 残します。
      self.session_record_seek.retain(|path, _| {
        !self.session_record_cursors.contains_key(path)
          && !matches!(local::metadata(path), Err(error) if error.kind() == std::io::ErrorKind::NotFound)
      });
    }
    let mut records = Vec::new();
    let mut skipped = 0usize;
    let mut skipped_head = false;
    // 解析の作業領域の上限は、本体ログと同じく追記読みのバッチで数えます。
    // 見積もりと印はバッチで本体と分け合い、呼び出しの始めに合計を引き継いで
    // 終わりに戻します。
    let in_batch = self.input_budget != u64::MAX;
    let cap = self.batch_cap.clone();
    let mut work: u64 = if in_batch { self.batch_work } else { 0 };
    for (path, source) in targets {
      if self.input_budget == 0 || !self.batch_active() {
        break;
      }
      let Ok(metadata) = local::metadata(&path) else {
        continue;
      };
      let inode = metadata.ino();
      let mut cursor = match self.session_record_cursors.get(&path) {
        | Some(cursor)
          if cursor.inode == inode
            && metadata.len() >= cursor.offset + if cursor.discarding { 0 } else { cursor.partial.len() as u64 } =>
        {
          cursor.clone()
        },
        | Some(_) => {
          // 消費済みのファイルが置き換わるか縮小しました。部分行まで含めた
          // 実際の再開位置より短くなった場合も、置き換えとして扱います。
          // 集計側が世代を切り直せるよう、印を立てて先頭から読み直します。
          // 同じファイルの活動側の状態も捨て、同じ置き換えを活動側が二度目に
          // 検出して世代をもう一度切り直すことがないようにします。
          self.source_replaced = true;
          self.sessions.remove(&path);
          Cursor { offset: 0, inode, discarding: false, prefix: false, partial: Vec::new() }
        },
        | None => {
          let mut cursor = Cursor { offset: 0, inode, discarding: false, prefix: false, partial: Vec::new() };
          if source == "session" && metadata.len() > ACTIVITY_TAIL_BYTES {
            // 初めて読む phase1 のファイルは、活動と同じ末尾64KiBの境界から
            // 読み始めます。境界の探索が終わるまでは読みを始めず、途中経過は
            // 記録側だけの状態へ残して、次の読みで続きから探索します。
            // 途中経過は、同じ inode のまま縮んでいないファイルのときだけ
            // 引き継ぎます。置き換えや縮小の後は、保存した探索位置と改行位置が
            // 新しい内容のものではないため、捨てて最初から探索し直します。
            let mut progress = self.session_record_seek.get(&path).and_then(|seek| {
              (seek.inode == inode && metadata.len() >= seek.size).then_some((seek.position, seek.last_newline))
            });
            let started = local::open(&path).ok().and_then(|mut file| {
              tail_start(&mut file, metadata.len(), &mut self.input_budget, &self.batch_guard, &mut progress)
            });
            match started {
              | Some((start, discarding)) => {
                self.session_record_seek.remove(&path);
                if start > 0 {
                  // 末尾より前のバイトを読んでいないため、その履歴は欠落です。
                  skipped_head = true;
                }
                cursor.offset = start;
                cursor.discarding = discarding;
                cursor.prefix = discarding;
              },
              | None => {
                match progress {
                  | Some((position, last_newline)) => {
                    let seek = SessionRecordSeek { inode, size: metadata.len(), position, last_newline };
                    self.session_record_seek.insert(path.clone(), seek);
                  },
                  | None => {
                    self.session_record_seek.remove(&path);
                  },
                }
                continue;
              },
            }
          }
          cursor
        },
      };
      let Ok(mut file) = local::open(&path) else {
        continue;
      };
      let read_from = cursor.offset + if cursor.discarding { 0 } else { cursor.partial.len() as u64 };
      if file.seek(SeekFrom::Start(read_from)).is_err() {
        continue;
      }
      let filename = path
        .strip_prefix(run_dir)
        .map(|relative| relative.to_string_lossy().replace('\\', "/"))
        .unwrap_or_else(|_| path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default());
      let base = LinePump::new(file, std::mem::take(&mut cursor.partial), cursor.discarding);
      // 先頭の部分行の読み捨ての続きは、過大行として知らせません。
      let base = if cursor.prefix { base.silent_discard() } else { base };
      // phase1 のファイルは、活動と同じく1バッチに50行までを読みます。
      let base = if source == "session" { base.with_max_lines(ACTIVITY_LINES_PER_FILE) } else { base };
      let mut pump = base.with_stop(self.batch_guard.clone()).with_cap(cap.clone());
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
          if let Some(cap) = &cap {
            work += record_work_estimate(&record);
            if work >= WORKING_TRIP_BYTES {
              cap.store(false, Ordering::SeqCst);
            }
          }
          // phase1 の記録は、正常な provider_event だけを窓へ入れます。対象で
          // ない行は読み位置だけを進め、採番も欠落の数えも行いません。
          // `kind` を持たない古い形の出来事は、公開分類を確定できる種類だけを
          // 受け付け、縮約や内容の行を水増ししません。
          if source == "session" && !accepted_session_record(&record) {
            return;
          }
          records.push(SessionRecord { record, source, filename: filename.clone() });
        },
      });
      cursor.offset += pump.consumed();
      cursor.discarding = pump.discarding();
      cursor.prefix = pump.discarding() && pump.discard_is_silent();
      cursor.partial = pump.take_partial();
      let observed_round = path.parent().map(|parent| self.dir_completed_round(parent));
      self.session_record_cursors.insert(path.clone(), cursor);
      if let Some(round) = observed_round {
        self.session_record_cursor_rounds.insert(path, round);
      }
    }
    if in_batch {
      self.batch_work = work;
    }
    SessionRecordBatch { records, skipped, skipped_head }
  }
}

/// セッションログの1ファイルを、前回の位置から最後の改行まで読み、道具の呼び出しを数える。
/// 開けない・読めない場合は、前回までの結果を保ったまま返します。予算を使い切った
/// 場合は、完結した行の直後で止め、残りは次回へ回します。初めて読むファイルで
/// 末尾の範囲より大きい場合は、末尾64 KiBの直前の改行まで最大1 MiBさかのぼって
/// 読み始めます。直前の改行が無ければ、境界から改行までを読み捨てます。
fn read_session_file(
  path: &Path,
  state: &mut SessionFileState,
  budget: &mut u64,
  stop: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
  first: bool,
  size: u64,
) {
  let Ok(mut file) = local::open(path) else {
    return;
  };
  if first && state.offset == 0 && !state.discarding && state.partial.is_empty() && size > ACTIVITY_TAIL_BYTES {
    // 境界の探索が終わるまでは開始位置を確定せず、読みを始めません。探索の
    // 途中経過は状態に残し、次の読みでは続きから探索します。探索の途中で
    // 最後の待ち手が離れた場合も、途中経過を保ったまま返します。
    let Some((start, discarding)) = tail_start(&mut file, size, budget, &stop, &mut state.seek) else {
      return;
    };
    state.offset = start;
    state.discarding = discarding;
  }
  let read_from = state.offset + if state.discarding { 0 } else { state.partial.len() as u64 };
  if file.seek(SeekFrom::Start(read_from)).is_err() {
    return;
  }
  let base =
    LinePump::new(file, std::mem::take(&mut state.partial), state.discarding).with_max_lines(ACTIVITY_LINES_PER_FILE);
  let mut pump = base.with_stop(stop);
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
  state.partial = pump.take_partial();
}

/// 末尾64 KiBから読み始めるときの開始位置を返す。境界の直前にある改行まで最大
/// 1 MiBさかのぼり、その改行の直後を返します。範囲をすべて探索しても改行が
/// 無ければ、境界の位置と読み捨ての印を返します。さかのぼりの読みも予算から
/// 差し引きます。予算を使い切るか待ち手の印が消えたら、探索の途中経過を
/// `progress` へ残して開始位置を返しません。途中経過のまま確定せず、次回は
/// 続きから探索します。
fn tail_start(
  file: &mut File,
  size: u64,
  budget: &mut u64,
  stop: &Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
  progress: &mut Option<(u64, Option<u64>)>,
) -> Option<(u64, bool)> {
  let boundary = size - ACTIVITY_TAIL_BYTES;
  let from = boundary.saturating_sub(LINE_MAX_BYTES as u64);
  let (mut position, mut last_newline) = match progress {
    | Some((position, last_newline)) if *position >= from && *position <= boundary => {
      // 保存した改行も、今回の探索範囲の中にある場合だけ引き継ぎます。範囲の
      // 外の改行を引き継ぐと、範囲の外の位置を読み始めにしてしまいます。
      (*position, (*last_newline).filter(|newline| *newline >= from && *newline < boundary))
    },
    | _ => (from, None),
  };
  let mut chunk = vec![0u8; READ_CHUNK_BYTES];
  while position < boundary {
    if stop.as_ref().is_some_and(|active| !active.load(std::sync::atomic::Ordering::SeqCst)) {
      *progress = Some((position, last_newline));
      return None;
    }
    if *budget == 0 {
      *progress = Some((position, last_newline));
      return None;
    }
    let want = usize::try_from((boundary - position).min(READ_CHUNK_BYTES as u64).min(*budget)).unwrap_or(0);
    if want == 0 || file.seek(SeekFrom::Start(position)).is_err() {
      *progress = Some((position, last_newline));
      return None;
    }
    match file.read(&mut chunk[..want]) {
      | Ok(0) => {
        *progress = Some((position, last_newline));
        return None;
      },
      | Ok(read) => {
        *budget -= read as u64;
        for (index, byte) in chunk[..read].iter().enumerate() {
          if *byte == b'\n' {
            last_newline = Some(position + index as u64);
          }
        }
        position += read as u64;
      },
      | Err(_) => {
        *progress = Some((position, last_newline));
        return None;
      },
    }
  }
  *progress = None;
  match last_newline {
    | Some(newline) => Some((newline + 1, false)),
    | None => Some((boundary, true)),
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

#[cfg(test)]
mod tail_boundary_tests {
  use super::*;

  #[test]
  fn activity_tail_does_not_discard_a_complete_row_after_an_incomplete_boundary_search() {
    let root = tempfile::tempdir().unwrap();
    let phase = root.path().join("logs/phase1-execution");
    std::fs::create_dir_all(&phase).unwrap();
    let half = ACTIVITY_TAIL_BYTES as usize;
    let row =
      format!("{}\n", serde_json::json!({"kind":"provider_event","event":{"type":"tool_use","data":{"tool":"Read"}}}));
    let mut input = vec![b'x'; half];
    input[half - 1] = b'\n';
    input.extend_from_slice(row.as_bytes());
    input.resize(2 * half, b' ');
    std::fs::write(phase.join("plan-1-550e8400-e29b-41d4-a716-446655440000.jsonl"), input).unwrap();

    let mut control = RunLogReader::new(root.path().into(), root.path().into());
    assert_eq!(control.read_session_activity(root.path()).tool_use_count, 1, "the complete fixture is counted");

    let mut reader = RunLogReader::new(root.path().into(), root.path().into());
    reader.begin_input_batch(None);
    reader.input_budget = 16;
    assert_eq!(reader.read_session_activity(root.path()).tool_use_count, 0);
    assert!(reader.end_input_batch());

    reader.begin_input_batch(None);
    // There is room to resume the search and read the complete row, but no room
    // to reread the first 16 bytes and still reach its newline.
    reader.input_budget = ACTIVITY_TAIL_BYTES - 16 + row.len() as u64;
    let resumed = reader.read_session_activity(root.path());
    assert!(reader.end_input_batch());
    assert_eq!(resumed.tool_use_count, 1, "the first complete tool event at the boundary is counted");
  }

  #[test]
  fn resumed_activity_search_ignores_a_newline_outside_the_new_search_range() {
    use std::io::Write;
    let mut file = tempfile::tempfile().unwrap();
    let old_size = LINE_MAX_BYTES as u64 + ACTIVITY_TAIL_BYTES;
    // A complete row followed by one long JSON string still being appended.
    let mut prefix = b"{}\n{\"text\":\"".to_vec();
    prefix.resize(old_size as usize, b'x');
    file.write_all(&prefix).unwrap();
    let mut progress = None;
    let mut first_budget = READ_CHUNK_BYTES as u64;
    assert_eq!(tail_start(&mut file, old_size, &mut first_budget, &None, &mut progress), None);
    let size = old_size + READ_CHUNK_BYTES as u64 / 2;
    file.seek(SeekFrom::End(0)).unwrap();
    let mut suffix = vec![b'x'; (size - old_size) as usize];
    let end = suffix.len();
    suffix[end - 3..].copy_from_slice(b"\"}\n");
    file.write_all(&suffix).unwrap();
    // The saved scan position is inside the shifted range, while the saved newline is before it.
    let mut budget = 2 * LINE_MAX_BYTES as u64;
    let fresh = tail_start(&mut file, size, &mut budget, &None, &mut None);
    assert_eq!(fresh, Some((size - ACTIVITY_TAIL_BYTES, true)));
    let mut budget = 2 * LINE_MAX_BYTES as u64;
    assert_eq!(tail_start(&mut file, size, &mut budget, &None, &mut progress), fresh);
  }

  #[test]
  fn resumed_session_record_search_keeps_progress_across_batches() {
    let root = tempfile::tempdir().unwrap();
    let phase = root.path().join("logs/phase1-execution");
    std::fs::create_dir_all(&phase).unwrap();
    let row = format!(
      "{}\n",
      serde_json::json!({"kind":"provider_event","iteration":7,"event":{"type":"tool_use","data":{"tool":"Read"}}})
    );
    let mut input = vec![b'x'; LINE_MAX_BYTES];
    input.extend_from_slice(b"partial\n");
    input.extend_from_slice(row.as_bytes());
    input.resize(LINE_MAX_BYTES + ACTIVITY_TAIL_BYTES as usize, b' ');
    std::fs::write(phase.join("plan-1-550e8400-e29b-41d4-a716-446655440000.jsonl"), input).unwrap();

    let mut control = RunLogReader::new(root.path().into(), root.path().into());
    control.begin_input_batch(None);
    control.input_budget = 2 * LINE_MAX_BYTES as u64;
    let expected = control.read_session_records(root.path());
    assert!(control.end_input_batch());
    assert_eq!(expected.records.len(), 1);
    assert_eq!(expected.records[0].record["iteration"], 7);

    let mut reader = RunLogReader::new(root.path().into(), root.path().into());
    reader.begin_input_batch(None);
    reader.input_budget = READ_CHUNK_BYTES as u64;
    let first = reader.read_session_records(root.path());
    assert!(reader.end_input_batch());
    assert!(first.records.is_empty(), "the first 64 KiB budget stops inside the backward search");

    reader.begin_input_batch(None);
    reader.input_budget = (LINE_MAX_BYTES - READ_CHUNK_BYTES) as u64 + 256;
    let resumed = reader.read_session_records(root.path());
    assert!(reader.end_input_batch());
    assert_eq!(resumed.records.len(), 1, "resumed tail search finishes without rescanning from offset zero");
    assert_eq!(resumed.records[0].record["iteration"], 7);
  }

  fn boundary_spanning_session_file(size: usize, iteration: i64) -> Vec<u8> {
    let boundary = size - ACTIVITY_TAIL_BYTES as usize;
    let mut bytes = b"head\n".to_vec();
    let prefix = format!(
      r#"{{"kind":"provider_event","iteration":{iteration},"event":{{"type":"tool_use","data":{{"tool":"Read","text":""#
    );
    bytes.extend_from_slice(prefix.as_bytes());
    assert!(bytes.len() < boundary);
    bytes.resize(boundary, b'a');
    bytes.extend_from_slice(b"\"}}}\n");
    assert!(bytes.len() <= size);
    bytes.resize(size, b' ');
    bytes
  }

  fn initial_seek_fixture(size: usize) -> Vec<u8> {
    let mut bytes = b"0123456789\nxxxxx".to_vec();
    bytes.resize(size, b'x');
    bytes
  }

  #[test]
  fn replaced_session_file_resets_pending_record_tail_search() {
    let root = tempfile::tempdir().unwrap();
    let phase = root.path().join("logs/phase1-execution");
    std::fs::create_dir_all(&phase).unwrap();
    let size = 2 * ACTIVITY_TAIL_BYTES as usize;
    let path = phase.join("plan-1-550e8400-e29b-41d4-a716-446655440000.jsonl");
    std::fs::write(&path, initial_seek_fixture(size)).unwrap();
    let kept_old_file = File::open(&path).unwrap();
    let old_inode = fs::metadata(&path).unwrap().ino();

    let mut reader = RunLogReader::new(root.path().into(), root.path().into());
    reader.begin_input_batch(None);
    reader.input_budget = 16;
    let first = reader.read_session_records(root.path());
    assert!(reader.end_input_batch());
    assert!(first.records.is_empty());

    let replacement = root.path().join("replacement.jsonl");
    std::fs::write(&replacement, boundary_spanning_session_file(size, 42)).unwrap();
    fs::rename(&replacement, &path).unwrap();
    drop(kept_old_file);
    let new_meta = fs::metadata(&path).unwrap();
    assert_ne!(new_meta.ino(), old_inode, "replacement creates a new inode");
    assert_eq!(new_meta.len() as usize, size);

    let mut control = RunLogReader::new(root.path().into(), root.path().into());
    control.begin_input_batch(None);
    control.input_budget = 2 * LINE_MAX_BYTES as u64;
    let expected = control.read_session_records(root.path());
    assert!(control.end_input_batch());
    assert_eq!(expected.records.len(), 1);
    assert_eq!(expected.skipped, 0);

    reader.begin_input_batch(None);
    reader.input_budget = 2 * LINE_MAX_BYTES as u64;
    let resumed = reader.read_session_records(root.path());
    assert!(reader.end_input_batch());
    assert_eq!(resumed.skipped, 0, "replacing the inode must discard the stale seek newline");
    assert_eq!(resumed.records.len(), 1, "the replacement file's provider_event must not be lost");
    assert_eq!(resumed.records[0].record["iteration"], 42);
  }

  #[test]
  fn shrunk_session_file_resets_pending_record_tail_search() {
    use std::io::Write;
    let root = tempfile::tempdir().unwrap();
    let phase = root.path().join("logs/phase1-execution");
    std::fs::create_dir_all(&phase).unwrap();
    let old_size = 2 * ACTIVITY_TAIL_BYTES as usize + 4096;
    let new_size = 2 * ACTIVITY_TAIL_BYTES as usize;
    let path = phase.join("plan-1-550e8400-e29b-41d4-a716-446655440000.jsonl");
    std::fs::write(&path, initial_seek_fixture(old_size)).unwrap();
    let old_inode = fs::metadata(&path).unwrap().ino();

    let mut reader = RunLogReader::new(root.path().into(), root.path().into());
    reader.begin_input_batch(None);
    reader.input_budget = 16;
    let first = reader.read_session_records(root.path());
    assert!(reader.end_input_batch());
    assert!(first.records.is_empty());

    let mut file = fs::OpenOptions::new().write(true).truncate(true).open(&path).unwrap();
    file.write_all(&boundary_spanning_session_file(new_size, 43)).unwrap();
    drop(file);
    let new_meta = fs::metadata(&path).unwrap();
    assert_eq!(new_meta.ino(), old_inode, "in-place truncation keeps the inode");
    assert!(new_meta.len() < old_size as u64);

    reader.begin_input_batch(None);
    reader.input_budget = 2 * LINE_MAX_BYTES as u64;
    let resumed = reader.read_session_records(root.path());
    assert!(reader.end_input_batch());
    assert_eq!(resumed.skipped, 0, "shrinking the file must discard the stale seek newline");
    assert_eq!(resumed.records.len(), 1, "the truncated file's provider_event must not be lost");
    assert_eq!(resumed.records[0].record["iteration"], 43);
  }

  #[test]
  fn appended_session_file_keeps_pending_record_tail_search_progress() {
    use std::io::Write;
    let root = tempfile::tempdir().unwrap();
    let phase = root.path().join("logs/phase1-execution");
    std::fs::create_dir_all(&phase).unwrap();
    let row = format!(
      "{}\n",
      serde_json::json!({"kind":"provider_event","iteration":9,"event":{"type":"tool_use","data":{"tool":"Read"}}})
    );
    let old_size = LINE_MAX_BYTES + ACTIVITY_TAIL_BYTES as usize;
    let mut input = vec![b'x'; LINE_MAX_BYTES + 255];
    input.push(b'\n');
    input.extend_from_slice(row.as_bytes());
    input.resize(old_size, b' ');
    let path = phase.join("plan-1-550e8400-e29b-41d4-a716-446655440000.jsonl");
    std::fs::write(&path, input).unwrap();

    let mut reader = RunLogReader::new(root.path().into(), root.path().into());
    reader.begin_input_batch(None);
    reader.input_budget = READ_CHUNK_BYTES as u64;
    let first = reader.read_session_records(root.path());
    assert!(reader.end_input_batch());
    assert!(first.records.is_empty());

    fs::OpenOptions::new().append(true).open(&path).unwrap().write_all(&vec![b' '; 256]).unwrap();

    reader.begin_input_batch(None);
    reader.input_budget = (LINE_MAX_BYTES - READ_CHUNK_BYTES) as u64 + 512;
    let resumed = reader.read_session_records(root.path());
    assert!(reader.end_input_batch());
    assert_eq!(resumed.records.len(), 1, "same-inode append keeps the saved seek progress");
    assert_eq!(resumed.records[0].record["iteration"], 9);
  }
}
