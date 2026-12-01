//! 行のストリーミング読み（issue #80 A1）。
//!
//! ファイルを64 KiBずつ読み、改行で完結した行だけを順に渡します。実際にファイル
//! から読む量は、予算の範囲に厳密に収めます（読み過ぎた分を数えない、という
//! ことはしません）。組み立て中の行は上限（1 MiB）までだけを保持し、超えた分は
//! 改行まで読み捨てます。未終端の末尾は消費しません。予算を使い切って途中で
//! 止まった場合は、組み立て中の行のバイト列を呼び出し側が持ち越し、次の読みで
//! 続きから組み立てます。読み捨ての最中であることも、位置と一緒に持ち越します。

use std::{
  fs::File,
  io::Read,
  sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
  },
};

use serde_json::Value;

/// ファイルを読むときの1回の読み取りの大きさ（issue #80 A1）。
pub(super) const READ_CHUNK_BYTES: usize = 64 * 1024;
/// 同時に組み立てる1行の上限（issue #80 A1）。超えた行は本文を読み捨て、
/// 改行を見た時点で欠落として数えます。
pub(super) const LINE_MAX_BYTES: usize = 1024 * 1024;

/// 解釈済みの記録1件の大きさの見積もり。値そのものに加えて、オブジェクトの
/// 項目表と文字列の中身の分まで数えます。項目表は BTreeMap で、葉ノード1件
/// （11項目まで）が約640バイトを確保します。文字列の中身や項目表を数えなかった
/// 見積もりは、短い行の記録で実際のヒープの5分の1ほどしかありませんでした。
pub(super) fn record_work_estimate(record: &Value) -> u64 {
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

/// ファイルの読み位置。消費が確定した位置と、改行待ちの状態だけを持ち越します。
#[derive(Debug, Clone, Default)]
pub(super) struct Cursor {
  pub(super) offset:     u64,
  pub(super) inode:      u64,
  /// 上限を超えた行を読み捨てている最中か。改行を見るまで本文を捨てます。
  pub(super) discarding: bool,
  /// 読み捨てているのが末尾読みの先頭の部分行か。その読み捨ては知らせずに
  /// 終えるため、過大行として数えません。
  pub(super) prefix:     bool,
  /// 組み立て中の未終端の行のバイト列。予算を使い切って止まった場合にだけ
  /// 残り、次の読みで続きから組み立てます。上限を超えることはありません。
  pub(super) partial:    Vec<u8>,
}

/// 行のストリーミング読みが渡す1行。
pub(super) enum PumpedLine<'a> {
  /// 改行まで完結した行（末尾の改行を含む）。
  Complete(&'a [u8]),
  /// 1行の上限を超えたため本文を読み捨てた行。改行まで消費済みです。
  Oversized,
}

/// ファイルを64 KiBずつ読み、改行で完結した行だけを順に渡す読み取り。
pub(super) struct LinePump {
  file:       File,
  line:       Vec<u8>,
  /// 読み捨て中かと、改行を見たときに Oversized として知らせるか。
  /// 先頭の部分行を捨てる場合は知らせません。
  discarding: Option<bool>,
  /// 消費が確定したバイト数（完結した行と読み捨てた分の合計）。
  consumed:   u64,
  /// 実際にファイルから読んだバイト数。
  pulled:     u64,
  /// 完結した行を渡す件数の上限。超えたら、その行の直後で止まります。
  max_lines:  Option<usize>,
  delivered:  usize,
  halted:     bool,
  /// 待ち手の生存を表す印。消えたら、チャンクの境界で読みを止めます。
  stop:       Option<Arc<AtomicBool>>,
  /// 作業領域の上限を表す印。消えたら、行の境界で読みを止めます。止まった行は
  /// 消費しません（位置はその行の先頭に残り、次の読みで続きから読みます）。
  cap:        Option<Arc<AtomicBool>>,
}

impl LinePump {
  /// `discarding` が真なら、上限を超えた行の続きとして読み捨てから始めます。
  /// `partial` は前回に組み立て途中で残した行のバイト列です。
  pub(super) fn new(file: File, partial: Vec<u8>, discarding: bool) -> Self {
    LinePump {
      file,
      line: partial,
      discarding: discarding.then_some(true),
      consumed: 0,
      pulled: 0,
      max_lines: None,
      delivered: 0,
      halted: false,
      stop: None,
      cap: None,
    }
  }

  /// 先頭の部分行を、知らせずに読み捨ててから始めます（末尾から読む本体ログ用）。
  pub(super) fn discarding_prefix(file: File) -> Self {
    let mut pump = Self::new(file, Vec::new(), false);
    pump.discarding = Some(false);
    pump
  }

  /// 完結した行を渡す件数の上限を付けます。
  pub(super) fn with_max_lines(mut self, max_lines: usize) -> Self {
    self.max_lines = Some(max_lines);
    self
  }

  /// 待ち手の生存を表す印を付けます。印が消えたら、チャンクの境界で読みを止めます。
  pub(super) fn with_stop(mut self, stop: Option<Arc<AtomicBool>>) -> Self {
    self.stop = stop;
    self
  }

  /// 作業領域の上限を表す印を付けます。印が消えたら、行の境界で読みを止めます。
  pub(super) fn with_cap(mut self, cap: Option<Arc<AtomicBool>>) -> Self {
    self.cap = cap;
    self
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

  /// 読み捨てを知らせない形へ変える。先頭の部分行の読み捨てを次の読みで
  /// 続きから再開するときに使います。
  pub(super) fn silent_discard(mut self) -> Self {
    if self.discarding == Some(true) {
      self.discarding = Some(false);
    }
    self
  }

  /// 読み捨てが、知らせない先頭の部分行のものか。
  pub(super) fn discard_is_silent(&self) -> bool {
    self.discarding == Some(false)
  }

  /// 組み立て中の行のバイト列を取り出す。読み捨て中の行は本文を持ちません。
  pub(super) fn take_partial(&mut self) -> Vec<u8> {
    if self.discarding.is_some() {
      Vec::new()
    } else {
      std::mem::take(&mut self.line)
    }
  }

  /// 予算の範囲で読み進め、完結した行をすべて `visit` へ渡します。1回の読み取りは
  /// 予算の残りを超えません。
  pub(super) fn run(&mut self, budget: &mut u64, visit: &mut dyn FnMut(PumpedLine<'_>)) {
    let mut chunk = vec![0u8; READ_CHUNK_BYTES];
    loop {
      if *budget == 0 || self.halted {
        return;
      }
      if self.stop.as_ref().is_some_and(|active| !active.load(Ordering::SeqCst)) {
        return;
      }
      // 作業領域の上限も、実読取の前に確かめます。上限へ達した印が付いた後は、
      // 次のファイルでも実読取を始めません。
      if self.cap.as_ref().is_some_and(|within| !within.load(Ordering::SeqCst)) {
        return;
      }
      let want = usize::try_from((*budget).min(READ_CHUNK_BYTES as u64)).unwrap_or(READ_CHUNK_BYTES);
      match self.file.read(&mut chunk[..want]) {
        | Ok(0) => return,
        | Ok(read) => {
          *budget -= read as u64;
          self.pulled += read as u64;
          let bytes = &chunk[..read];
          self.process(bytes, visit);
        },
        | Err(_) => return,
      }
    }
  }

  fn process(&mut self, chunk: &[u8], visit: &mut dyn FnMut(PumpedLine<'_>)) {
    let mut rest = chunk;
    while !rest.is_empty() && !self.halted {
      // 待ち手の離脱と作業領域の上限は、行の境界でも確かめます。印が消えていたら、
      // その行は消費せずに止めます。
      if self.stop.as_ref().is_some_and(|active| !active.load(Ordering::SeqCst))
        || self.cap.as_ref().is_some_and(|within| !within.load(Ordering::SeqCst))
      {
        self.halted = true;
        break;
      }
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
                self.delivered += 1;
                if self.max_lines.is_some_and(|max| self.delivered >= max) {
                  self.halted = true;
                }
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

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn stopped_working_budget_does_not_read_from_the_next_file() {
    let fixture = tempfile::NamedTempFile::new().unwrap();
    let row = b"ordinary fixture\n";
    std::fs::write(fixture.path(), row).unwrap();
    let cap = Arc::new(AtomicBool::new(true));
    let mut first = LinePump::new(fixture.reopen().unwrap(), Vec::new(), false).with_cap(Some(cap.clone()));
    let mut remaining = 2 * row.len() as u64;
    let mut complete = 0;
    first.run(&mut remaining, &mut |line| {
      assert!(matches!(line, PumpedLine::Complete(_)));
      complete += 1;
      cap.store(false, Ordering::SeqCst);
    });
    assert_eq!(complete, 1);
    assert_eq!(remaining, row.len() as u64);

    let mut next = LinePump::new(fixture.reopen().unwrap(), Vec::new(), false).with_cap(Some(cap));
    next.run(&mut remaining, &mut |_| panic!("a record was decoded after the working budget was stopped"));
    assert_eq!((next.pulled(), remaining), (0, row.len() as u64));
  }
}
