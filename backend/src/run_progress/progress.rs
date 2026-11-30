//! 1つの run の集計。本体ログと付随・セッションの追記分を取り込み、v0 の行と
//! v1 の記録の窓を保ちます。

use std::{
  collections::VecDeque,
  path::{Path, PathBuf},
  sync::{atomic::AtomicBool, Arc},
};

use chrono::{DateTime, Utc};
use serde_json::Value;

use super::{
  fresh_epoch,
  types::{
    meta_i32, record_time, LogCursor, LogLine, PublicRecord, RunLogView, RunReadFailure, RunUpdates, RunUpdatesV1,
    StepCompletion, StepStart, V1_KEPT_RECORDS, V1_RECORD_JSON_BYTES, V1_RECORD_MAX_BYTES, V1_WINDOW_BYTES,
    V1_WINDOW_RECORDS,
  },
  LOG_TAIL_RECORDS, LOG_UPDATE_BUFFER_RECORDS,
};
use crate::{
  domain::RunSlug,
  model::{ReportEntry, RunStatus},
  run_log::{InitialRead, MetaRead, RunLocation, RunLogReader, SessionActivity},
};

/// 開始・完了の履歴。一定件数ごとの塊に分けて持ちます。集計の複製（離脱に
/// 備えるスナップショット）は塊の並びだけを複製し、追記は最後の塊だけを
/// 複製するため、履歴が長くなっても、1件の追記の作業は履歴全体の複製に
/// なりません。
#[derive(Debug, Clone)]
struct History<T> {
  chunks: Vec<std::sync::Arc<Vec<T>>>,
  len:    usize,
}

/// 履歴の塊1件の件数。追記で複製する量の上限です。
const HISTORY_CHUNK: usize = 512;

impl<T: Clone> History<T> {
  fn new() -> Self {
    History { chunks: Vec::new(), len: 0 }
  }

  fn is_empty(&self) -> bool {
    self.len == 0
  }

  fn clear(&mut self) {
    self.chunks.clear();
    self.len = 0;
  }

  fn push(&mut self, item: T) {
    if self.chunks.last().is_none_or(|chunk| chunk.len() >= HISTORY_CHUNK) {
      self.chunks.push(std::sync::Arc::new(Vec::new()));
    }
    let last = self.chunks.last_mut().expect("履歴の塊があります");
    std::sync::Arc::make_mut(last).push(item);
    self.len += 1;
  }

  fn iter(&self) -> impl Iterator<Item = &T> {
    self.chunks.iter().flat_map(|chunk| chunk.iter())
  }

  fn iter_rev(&self) -> impl Iterator<Item = &T> {
    self.chunks.iter().rev().flat_map(|chunk| chunk.iter().rev())
  }

  fn to_vec(&self) -> Vec<T> {
    self.iter().cloned().collect()
  }
}

/// 1つの run の集計。本体ログの読み取り位置もここに持ちます。
#[derive(Debug, Clone)]
pub(super) struct RunProgress {
  reader:               RunLogReader,
  /// 読み位置を持たない本体ログの読み始め。末尾から読む集計は、読み直しのときに自分で初期化します。
  initial_read:         InitialRead,
  /// 最初の `workflow_start` を読むまでは記録を数えない（takt と同じ）。
  active:               bool,
  /// 完了の履歴。塊に分けて持ち、追記で履歴全体を複製しません。
  completions:          History<StepCompletion>,
  /// 開始の履歴。完了の履歴と同じ持ち方をします。
  starts:               History<StepStart>,
  log_tail:             VecDeque<String>,
  /// 番号付きの行。`log_tail` と同じ箇所で足し、同じ箇所で初期化します。
  lines:                VecDeque<LogLine>,
  /// `lines` の番号の世代。`lines` を初期化するたびに変えます。
  epoch:                u64,
  /// 次に足す行の番号。
  next_sequence:        u64,
  pub(super) last_read: u64,
  /// v1 の窓の記録。行とは別の世代と番号で持ちます。
  v1_records:           VecDeque<PublicRecord>,
  v1_epoch:             u64,
  v1_next:              u64,
  /// v1 の記録を先頭から落としたか、読み飛ばしがあったか。
  v1_omitted:           bool,
  /// 入力バッチの通し回数。入力種別（記録と活動）の読み順をバッチごとに巡回させます。
  input_batches:        u64,
  /// このバッチで付随・セッションの記録を本体より先に読むか。読み順の巡回に
  /// 使います（集計へ取り込む順序は変えません）。
  ingest_session_first: bool,
}

impl RunProgress {
  pub(super) fn new(project_cwd: PathBuf, worktrees_root: PathBuf, initial_read: InitialRead) -> Self {
    RunProgress {
      reader: RunLogReader::with_initial_read(project_cwd, worktrees_root, initial_read),
      initial_read,
      active: false,
      completions: History::new(),
      starts: History::new(),
      log_tail: VecDeque::new(),
      lines: VecDeque::new(),
      epoch: fresh_epoch(),
      next_sequence: 1,
      last_read: 0,
      v1_records: VecDeque::new(),
      v1_epoch: fresh_epoch(),
      v1_next: 1,
      v1_omitted: false,
      input_batches: 0,
      ingest_session_first: false,
    }
  }

  pub(super) fn resolve(&self, run_slug: &RunSlug) -> Result<PathBuf, RunReadFailure> {
    match self.reader.resolve(run_slug) {
      | RunLocation::Found(run_dir) => Ok(run_dir),
      | RunLocation::Missing => Err(RunReadFailure::Missing),
      | RunLocation::NotListed => Err(RunReadFailure::NotListed),
      | RunLocation::Unreadable(reason) => Err(RunReadFailure::Unreadable(reason)),
      | RunLocation::Rejected(reason) => Err(RunReadFailure::Rejected(reason)),
    }
  }

  pub(super) fn read(&mut self, run_slug: &RunSlug) -> Result<RunLogView, RunReadFailure> {
    let run_dir = self.resolve(run_slug)?;
    let meta = match self.reader.read_meta(&run_dir) {
      | MetaRead::Found(meta) => meta,
      | MetaRead::Missing => return Err(RunReadFailure::Missing),
      | MetaRead::Unreadable(reason) => return Err(RunReadFailure::Unreadable(reason)),
    };
    let status =
      meta.status.as_deref().ok_or_else(|| RunReadFailure::InvalidMeta("status がありません".to_owned())).and_then(
        |status| {
          RunStatus::try_from(status).map_err(|error| RunReadFailure::InvalidMeta(format!("status {status}: {error}")))
        },
      )?;
    let start_time = meta
      .start_time
      .as_deref()
      .map(|text| {
        DateTime::parse_from_rfc3339(text)
          .map(|time| time.with_timezone(&Utc))
          .map_err(|error| RunReadFailure::InvalidMeta(format!("startTime {text}: {error}")))
      })
      .transpose()?;
    let current_iteration = meta.current_iteration.map(|value| meta_i32(value, "currentIteration")).transpose()?;
    let phase = meta.phase.map(|value| meta_i32(value, "phase")).transpose()?;

    let body_log_bytes_read = self.ingest_body_log(&run_dir);
    let (current_step_started_at, current_step_execution_count) =
      self.current_step_start(meta.current_step.as_deref(), meta.current_iteration, meta.workflow.as_deref());
    Ok(RunLogView {
      status,
      workflow: meta.workflow,
      current_step: meta.current_step,
      current_iteration,
      phase,
      start_time,
      current_step_started_at,
      current_step_execution_count,
      task_text: meta.task,
      body_log_bytes_read,
      completions: self.completions.to_vec(),
      latest_log_update: self.reader.latest_log_update(&run_dir),
      reports: self
        .reader
        .list_reports(&run_dir)
        .into_iter()
        .map(|report| ReportEntry {
          filename:   report.filename,
          // ファイルの大きさが i64 を超えることは無いが、u64 からの変換を明示するため上限で止める。
          size_bytes: i64::try_from(report.size_bytes).unwrap_or(i64::MAX),
        })
        .collect(),
      log_tail: self.log_tail.iter().cloned().collect(),
    })
  }

  /// 本体ログの追記分を集計へ取り込み、読んだバイト数を返す。
  pub(super) fn ingest_body_log(&mut self, run_dir: &Path) -> u64 {
    // 読み取り層はファイルの縮小や置き換えで読み位置を捨て、読み直す。先頭から読む集計は、先頭の
    // workflow_start で初期化される。末尾から読む集計は workflow_start を読まないことがあるため、
    // 読み直したときは記録を取り込む前に自分で初期化する。
    //
    // 本体ログが複数ある run で、読み位置を持つどれかのファイルが縮んだり置き換わったりして
    // 読み直したときは、集計全体を初期化する。ほかのファイルは読み位置が末尾にあり、そのまま
    // では集計に戻らないため、全ファイルの読み位置を捨てて同じ呼び出しの中で読み直す。こうして
    // 集計は、新しく作った取っ手が読む結果と同じになる。前回まで無かったファイルが現れた場合は
    // 読み直しには含めず、既存の世代と読み位置を保ったまま追記として取り込む。
    let tail = matches!(self.initial_read, InitialRead::Tail(_));
    let had_positions = self.reader.has_body_log_positions();
    // 読みはすべて先に済ませ、集計への取り込みはその後にまとめます。付随・
    // セッションの置き換えが分かった時点で世代を切り直し、このバッチで読んだ
    // 記録がすべて新しい世代へ入るようにするためです。読みの順序はバッチごとに
    // 巡回させ、本体が予算を使い切るバッチでも付随が後回しになり続けないように
    // します（取り込む順序は従来どおり本体、付随の順です）。
    let (body_log, session) = if self.ingest_session_first {
      let session = self.reader.read_session_records(run_dir);
      let body_log = self.read_body_log_with_restart(run_dir, tail, had_positions);
      (body_log, session)
    } else {
      let body_log = self.read_body_log_with_restart(run_dir, tail, had_positions);
      let session = self.reader.read_session_records(run_dir);
      (body_log, session)
    };
    if tail && body_log.restarted {
      self.active = false;
      self.completions.clear();
      self.starts.clear();
      self.clear_log_lines();
    }
    // 付随・セッションの消費済みファイルが置き換わるか縮小していたら、世代を
    // 切り直します。切り直しの後で取り込むため、このバッチで読んだ置き換え後の
    // 記録は新しい世代へ入り、置き換え前の記録は窓に残りません。ほかの入口の
    // 記録は新しい世代へ入らないため、欠落の印を立てます。
    if self.reader.take_source_replaced() {
      self.clear_log_lines();
      self.v1_omitted = true;
    }
    // 末尾から読み始めた場合は、範囲より前にある workflow_start を読めないため、ここから数える。
    if body_log.skipped_head {
      self.active = true;
      self.v1_omitted = true;
    }
    for (record, filename) in body_log.records.iter().zip(body_log.record_files.iter()) {
      self.ingest(record);
      self.push_v1_record(record, filename, "body");
    }
    // この読みで最後の workflow_start より後で飛ばした行の欠落は、取り込んだ
    // 後の世代へ帰属させます。世代の初期化より前に印を立てると、初期化で
    // 消えてしまいます。
    if body_log.skipped_after_start > 0 {
      self.v1_omitted = true;
    }
    // 付随・セッションの入口の記録も、同じ窓へ同じ公開射影で足します（issue #80 A1）。
    // 解釈できずに飛ばした行は、本体ログと同じく省略の印を立てます。
    if session.skipped > 0 {
      self.v1_omitted = true;
    }
    for record in &session.records {
      self.push_v1_record(&record.record, &record.filename, record.source);
    }
    body_log.bytes_read
  }

  /// 入力の入口を巡回させながら1バッチを取り込み、活動の印を返す。
  ///
  /// 先頭になる入口は、バッチごとに本体、活動、付随・セッションの順で巡回
  /// します。二つの二者択一（活動が先か、付随・セッションが先か）を組み合わせ
  /// ると、本体が先頭になる順が無くなり、ほかの入口が予算を使い切るバッチでは
  /// 本体が進まなくなります。3つの入口それぞれに、予算が残っている先頭の
  /// 機会を持たせます。
  fn ingest_batch_in_rotation(&mut self, run_dir: &Path) -> SessionActivity {
    let mode = self.input_batches % 3;
    self.input_batches += 1;
    self.ingest_session_first = mode == 2;
    if mode == 1 {
      let activity = self.reader.read_session_activity(run_dir);
      self.ingest_body_log(run_dir);
      activity
    } else {
      self.ingest_body_log(run_dir);
      self.reader.read_session_activity(run_dir)
    }
  }

  /// 本体ログを読む。末尾から読む集計で、読み位置があったのに読み直しになった
  /// ときは、全ファイルの読み位置を捨てて同じ呼び出しの中で読み直します。
  pub(super) fn read_body_log_with_restart(
    &mut self,
    run_dir: &Path,
    tail: bool,
    had_positions: bool,
  ) -> crate::run_log::BodyLogRead {
    let mut body_log = self.reader.read_body_log(run_dir);
    if tail && body_log.restarted && had_positions {
      self.reader.forget_body_log_positions();
      let first_bytes = body_log.bytes_read;
      body_log = self.reader.read_body_log(run_dir);
      body_log.bytes_read += first_bytes;
    }
    body_log
  }

  /// 記録を v1 の窓の記録として足す。本体は `ingest` の後に呼び、世代の初期化
  /// （workflow_start）を受けた直後の記録から新しい世代に入ります。
  pub(super) fn push_v1_record(&mut self, record: &Value, _filename: &str, source: &str) {
    let raw_kind = record
      .get("type")
      .and_then(Value::as_str)
      .or_else(|| record.get("event").and_then(|event| event.get("type")).and_then(Value::as_str))
      .or_else(|| record.get("event_type").and_then(Value::as_str))
      .or_else(|| record.get("kind").and_then(Value::as_str))
      .or_else(|| {
        // 使用量の行は種類の項目を持たないため、使用量の項目から判定します。
        (record.get("usage").is_some() || record.get("usage_missing").is_some()).then_some("usage")
      })
      .unwrap_or("unknown");
    // 公開する種類は承認設計の固定集合だけです。表に無い種類は、元の文字列を
    // 出さず、固定の分類にします（issue #80 A1）。
    let kind = crate::run_log::public_kind(raw_kind).to_owned();
    let recorded_at = record_time(record);
    // 公開記録の JSON は、既知のキーだけで組み直してから文字列にします（issue #80 A1）。
    // 種類を特定できない記録の公開 JSON は、固定の分類と型付きの時刻だけに
    // します。元の step や項目は出しません。
    let mut json = if kind == "unknown" {
      let mut minimal = serde_json::Map::new();
      minimal.insert("type".to_owned(), Value::String("unknown".to_owned()));
      minimal.insert("kind".to_owned(), Value::String("unknown".to_owned()));
      if let Some(at) = recorded_at {
        minimal.insert("timestamp".to_owned(), Value::String(at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)));
      }
      Value::Object(minimal).to_string()
    } else {
      let mut projected = record.clone();
      crate::run_log::project_known_fields(&mut projected);
      serde_json::to_string(&projected).unwrap_or_else(|_| "{}".to_owned())
    };
    // 切詰め注記は、解析済みの型付き時刻と固定欄だけで組み立てます。型の無い
    // 時刻の値は注記へ写しません。
    let truncation_note = |kind: &str| {
      let mut note = serde_json::Map::new();
      note.insert("type".to_owned(), Value::String(kind.to_owned()));
      if let Some(at) = recorded_at {
        note.insert("timestamp".to_owned(), Value::String(at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)));
      }
      note.insert("note".to_owned(), Value::String("記録が大きいため省略しました".to_owned()));
      Value::Object(note).to_string()
    };
    let mut truncated = false;
    if json.len() > V1_RECORD_JSON_BYTES {
      json = truncation_note(&kind);
      truncated = true;
    }
    let sequence = self.v1_next;
    self.v1_next += 1;
    let is_unknown = kind == "unknown";
    let mut public = PublicRecord {
      sequence,
      source: source.to_owned(),
      // 包みのファイル名は、保存場所の相対名をそのまま写しません。公開してよい
      // 固定名が製品の語彙に無いため、遠隔の記録と同じく空にします。分類は
      // source と kind が担います（承認設計の公開射影の項）。
      filename: String::new(),
      kind,
      recorded_at,
      time_approximate: recorded_at.is_none(),
      // 種類を特定できない記録では、未確認の step を公開しません。
      step: if is_unknown { None } else { record.get("step").and_then(Value::as_str).map(str::to_owned) },
      iteration: record.get("iteration").and_then(Value::as_i64).and_then(|iteration| i32::try_from(iteration).ok()),
      json,
      truncated,
    };
    // 包みを含めた符号化が1件の上限（16 KiB）を超える記録は、固定の切詰め注記だけにします。
    if public.wire_size() > V1_RECORD_MAX_BYTES {
      public.json = truncation_note(&public.kind);
      public.truncated = true;
    }
    self.v1_records.push_back(public);
    while self.v1_records.len() > V1_KEPT_RECORDS {
      self.v1_records.pop_front();
      self.v1_omitted = true;
    }
  }

  /// v1 の窓を読む。`after` が同じ世代の範囲内にあれば差分を、無ければ現在の窓全体を
  /// reset として返します。窓は 508 KiB と 200 件の両方に収まる最大の連続した末尾です。
  pub(super) fn read_updates_v1(
    &mut self,
    run_slug: &RunSlug,
    after: Option<LogCursor>,
    guard: Option<Arc<AtomicBool>>,
  ) -> Result<RunUpdatesV1, RunReadFailure> {
    let run_dir = self.resolve(run_slug)?;
    // 待ち手がいる読みは、始める前の状態を控えます。読みの途中で最後の待ち手が
    // 離れたら、控えへ戻して、このバッチの読みと採用を無かったことにします
    // （適用前の生存確認）。
    let snapshot = guard.is_some().then(|| self.clone());
    // 追記読み1バッチの入力予算（本体・付随・セッション・活動の合算1 MiB）を始めます。
    // 入力種別の読み順はバッチごとに巡回させ、予算が逼迫したときに同じ種別だけが
    // 毎回後回しにならないようにします。待ち手の印は、最後の待ち手が離れた後に
    // 新しい読みを始めないために reader へ渡します。
    self.reader.begin_input_batch(guard.clone());
    let activity = self.ingest_batch_in_rotation(&run_dir);
    // 窓は、protobuf と BFF の JSON の両方で記録の予算（508 KiB）に収まる最大の連続した
    // 末尾です。JSON 側は配列の括弧の分を差し引いて判定します。
    let mut window: Vec<PublicRecord> = Vec::new();
    let mut json_bytes = 0usize;
    let mut proto_bytes = 0usize;
    for record in self.v1_records.iter().rev() {
      if window.len() >= V1_WINDOW_RECORDS
        || json_bytes + record.json_cost() > V1_WINDOW_BYTES - 1
        || proto_bytes + record.proto_cost() > V1_WINDOW_BYTES
      {
        break;
      }
      json_bytes += record.json_cost();
      proto_bytes += record.proto_cost();
      window.push(record.clone());
    }
    window.reverse();
    let trimmed = window.len() < self.v1_records.len();
    let latest = self.v1_next - 1;
    let continued = after.filter(|cursor| {
      cursor.epoch == self.v1_epoch
        && cursor.sequence <= latest
        && self
          .v1_records
          .front()
          .is_none_or(|first| cursor.sequence + 1 >= first.sequence || cursor.sequence >= latest)
    });
    let result = match continued {
      | Some(cursor) => {
        let diff: Vec<PublicRecord> =
          self.v1_records.iter().filter(|record| record.sequence > cursor.sequence).cloned().collect();
        let diff_json: usize = diff.iter().map(|record| record.json_cost()).sum();
        let diff_proto: usize = diff.iter().map(|record| record.proto_cost()).sum();
        if diff.len() > V1_WINDOW_RECORDS || diff_json > V1_WINDOW_BYTES - 1 || diff_proto > V1_WINDOW_BYTES {
          Ok(RunUpdatesV1 {
            epoch: self.v1_epoch,
            reset: true,
            oldest: window.first().map_or(1, |record| record.sequence),
            next: window.last().map_or(0, |record| record.sequence),
            omitted: self.v1_omitted || trimmed,
            records: window,
            activity,
          })
        } else {
          Ok(RunUpdatesV1 {
            epoch: self.v1_epoch,
            reset: false,
            oldest: diff.first().map_or(cursor.sequence + 1, |record| record.sequence),
            next: diff.last().map_or(cursor.sequence, |record| record.sequence),
            // 同じ世代の欠落注記は、空差分でも取り消しません。
            omitted: self.v1_omitted || trimmed,
            records: diff,
            activity,
          })
        }
      },
      | None => Ok(RunUpdatesV1 {
        epoch: self.v1_epoch,
        reset: true,
        oldest: window.first().map_or(1, |record| record.sequence),
        next: window.last().map_or(0, |record| record.sequence),
        omitted: self.v1_omitted || trimmed,
        records: window,
        activity,
      }),
    };
    // 頁の消費と集計の採用は、バッチ終了時の判断を共用します。ここで改めて
    // 生存を確認すると、頁だけが消費されて集計だけが戻ることがあります。
    let committed = self.reader.end_input_batch();
    if let Some(snapshot) = snapshot {
      if !committed {
        // 最後の待ち手が読みの途中で離れました。控えへ戻し、確定済みの窓を
        // そのまま保ちます。この応答自体は、離れた待ち手へは届きません。
        *self = snapshot;
        return Ok(RunUpdatesV1 {
          epoch:    self.v1_epoch,
          reset:    false,
          records:  Vec::new(),
          oldest:   self.v1_next,
          next:     self.v1_next - 1,
          omitted:  self.v1_omitted,
          activity: SessionActivity::default(),
        });
      }
    }
    result
  }

  /// 本体ログの追記分を取り込み、`after` の続きの行とセッションログの活動の印を返す。
  ///
  /// `after` が無い、世代が違う、番号がこの世代の範囲に無い、または保持している行より古い行を
  /// 指すときは、続きを示せないため `reset` を立て、`log_tail` と同じ末尾の行を返します。
  pub(super) fn read_updates(
    &mut self,
    run_slug: &RunSlug,
    after: Option<LogCursor>,
  ) -> Result<RunUpdates, RunReadFailure> {
    let run_dir = self.resolve(run_slug)?;
    // 追記読み1バッチの入力予算（本体・付随・セッション・活動の合算1 MiB）を始めます。
    // 入力種別の読み順はバッチごとに巡回させます。
    self.reader.begin_input_batch(None);
    let activity = self.ingest_batch_in_rotation(&run_dir);
    let continued = after.filter(|cursor| self.continues_from(*cursor));
    let lines = match continued {
      | Some(cursor) => self.lines.iter().filter(|line| line.sequence > cursor.sequence).cloned().collect(),
      | None => self.lines.iter().skip(self.lines.len().saturating_sub(LOG_TAIL_RECORDS)).cloned().collect(),
    };
    let result = Ok(RunUpdates { epoch: self.epoch, reset: continued.is_none(), lines, activity });
    self.reader.end_input_batch();
    result
  }

  /// `cursor` の後の行を、取りこぼしなく今の行から選べるか。
  pub(super) fn continues_from(&self, cursor: LogCursor) -> bool {
    let latest = self.next_sequence - 1;
    let oldest_kept = self.lines.front().map_or(self.next_sequence, |line| line.sequence);
    cursor.epoch == self.epoch && cursor.sequence <= latest && cursor.sequence + 1 >= oldest_kept
  }

  /// ログの行を初期化する。番号付きの行も同時に捨て、世代を変える。v1 の窓も同じ
  /// タイミングで世代を変えます。
  pub(super) fn clear_log_lines(&mut self) {
    self.log_tail.clear();
    self.lines.clear();
    self.epoch = fresh_epoch();
    self.v1_records.clear();
    self.v1_epoch = fresh_epoch();
    self.v1_next = 1;
    self.v1_omitted = false;
  }

  pub(super) fn ingest(&mut self, record: &Value) {
    if record.get("type").and_then(Value::as_str) == Some("workflow_start") {
      self.clear_log_lines();
    }
    self.push_log_tail(record);
    match record.get("type").and_then(Value::as_str) {
      | Some("workflow_start") => {
        self.active = true;
        self.completions.clear();
        self.starts.clear();
      },
      | Some("step_start") if self.active => self.starts.push(StepStart::from_record(record)),
      | Some("step_complete") if self.active => {
        let mut completion = StepCompletion::from_record(record);
        completion.model = self.start_model(&completion.step, record.get("iteration").and_then(Value::as_i64));
        self.completions.push(completion);
      },
      | _ => {},
    }
  }

  /// step_complete より前で最も新しい、同じ step（両方が iteration を持てば同じ iteration）の
  /// step_start の model。
  pub(super) fn start_model(&self, step: &str, iteration: Option<i64>) -> Option<String> {
    self
      .starts
      .iter_rev()
      .find(|start| {
        start.step.as_deref() == Some(step)
          && start.iteration.zip(iteration).is_none_or(|(started, completed)| started == completed)
      })
      .and_then(|start| start.model.clone())
  }

  /// 記録を「時刻 種類 ステップ」の1行にしてログの末尾へ足す。無い部分は省き、種類の無い記録は
  /// 足しません。
  pub(super) fn push_log_tail(&mut self, record: &Value) {
    let Some(kind) = record.get("type").and_then(Value::as_str) else {
      return;
    };
    let line =
      [record.get("timestamp").and_then(Value::as_str), Some(kind), record.get("step").and_then(Value::as_str)]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" ");
    if self.log_tail.len() == LOG_TAIL_RECORDS {
      self.log_tail.pop_front();
    }
    self.log_tail.push_back(line.clone());
    if self.lines.len() == LOG_UPDATE_BUFFER_RECORDS {
      self.lines.pop_front();
    }
    self.lines.push_back(LogLine { sequence: self.next_sequence, text: line });
    self.next_sequence += 1;
  }

  /// 現在ステップの開始時刻と実行回数を、takt_get_run と同じ規則で求める。
  ///
  /// 最上位（stack の深さ 1 以下、parallel の子でない）の同名・同 workflow の step_start を
  /// 数え、開始時刻はそのうち現在の iteration のものです。該当が無く、最後の step_start が
  /// 入れ子の中で外側の step が現在ステップなら、その step_start を使います。
  pub(super) fn current_step_start(
    &self,
    current_step: Option<&str>,
    current_iteration: Option<i64>,
    workflow: Option<&str>,
  ) -> (Option<DateTime<Utc>>, Option<i32>) {
    let Some(current_step) = current_step else {
      return (None, None);
    };
    if self.starts.is_empty() {
      return (None, None);
    }
    let mut count = 0;
    let mut started_at = None;
    for start in self.starts.iter() {
      let matches = start.step.as_deref() == Some(current_step)
        && start.workflow.as_deref().is_none_or(|start_workflow| Some(start_workflow) == workflow)
        && start.stack_depth.is_none_or(|depth| depth <= 1)
        && start.top_level;
      if matches {
        count += 1;
        if start.iteration == current_iteration {
          started_at = start.timestamp;
        }
      }
    }
    if started_at.is_none() {
      let leaf = self.starts.iter_rev().find(|start| start.top_level);
      if let Some(leaf) = leaf.filter(|leaf| {
        leaf.stack_depth.is_some_and(|depth| depth > 1) && leaf.stack_root_step.as_deref() == Some(current_step)
      }) {
        started_at = leaf.timestamp;
        count = self.starts.iter().filter(|start| start.step == leaf.step && start.workflow == leaf.workflow).count();
      }
    }
    (started_at, Some(i32::try_from(count).unwrap_or(i32::MAX)))
  }
}
