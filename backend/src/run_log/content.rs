//! レポートと指示書の本文の読み取り。
//!
//! `reports/` の下のレポート本文と、プロジェクト側の `interventions.jsonl` に
//! 記録された指示書を読みます。どちらも、解決したパスが許可された置き場の
//! 内側にあることを確かめてから読みます。

use std::{
  io::{self, Read},
  path::Path,
};

use chrono::{DateTime, Utc};
use serde::Deserialize;

use super::{contained_dir, contained_path, REPORTS_DIRECTORY, REPORT_FILE_SUFFIX};
use crate::{
  domain::{InstructionId, ReportFilename, RunSlug},
  run_files::local,
};

/// takt の LiveInterventionFileStore が指示書のイベントを書くファイル名。
const INTERVENTIONS_FILE: &str = "interventions.jsonl";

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
/// ときだけ読みます。シンボリックリンクで外を指す場合は無いものとして扱います。
pub fn read_report(run_dir: &Path, filename: &ReportFilename, max_bytes: u64) -> ContentRead {
  let Some(reports_dir) = contained_dir(run_dir, Path::new(REPORTS_DIRECTORY)) else {
    return ContentRead::Missing;
  };
  let path = match local::canonicalize(&reports_dir.join(filename.as_str())) {
    | Ok(path) => path,
    | Err(error) if error.kind() == io::ErrorKind::NotFound => return ContentRead::Missing,
    | Err(error) => return ContentRead::Unreadable(format!("レポートを解決できません: {error}")),
  };
  let is_report =
    path.file_name().and_then(|name| name.to_str()).is_some_and(|name| name.ends_with(REPORT_FILE_SUFFIX));
  if !path.starts_with(&reports_dir) || !is_report || !path.is_file() {
    return ContentRead::Missing;
  }
  let file = match local::open(&path) {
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
  let text = match local::read_to_string(&path) {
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
