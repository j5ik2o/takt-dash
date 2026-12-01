//! GetRunContent の本文を、run の保存場所か takt-mcp から読む。
//!
//! 本文は run の保存場所から読みます。保存場所の対応表に無い run と対応表を読めない run（SSH 越しに
//! 扱うリモートのサーバーのプロジェクトなど）だけ、GetRunDetail と同じ条件で takt_get_run の
//! view report（レポート）か view instructions の instructionId 指定（指示書）から読みます。
//! ローカルで読める run では takt-mcp を起動しません。

use tonic::Status;

use super::{
  reports::ReportRegistry, resolve::ReadSource, run_detail::remote_failure_status, run_read_failure_status,
  ResolvedProject,
};
use crate::{
  domain::{InstructionId, ReportFilename, RunSlug},
  run_log::ContentRead,
  run_progress::{self, read_report_content, RunReadFailure},
};

/// 一覧で公開したレポート名を、本文を読むための元の相対名へ解決する。
///
/// 同じ run の現在の検証済み一覧に載っている名前だけが解決できます。期限切れ・衝突・
/// 他 run の別名と、別名で公開した元の名前と、一覧に無い名前は、保存場所も takt-mcp も
/// 探さずに固定の不在を返します。元の名前へのフォールバックは行いません（issue #80 A1）。
pub(super) fn resolve_report_name(
  registry: &ReportRegistry,
  resolved: &ResolvedProject,
  run_slug: &RunSlug,
  filename: ReportFilename,
) -> Result<ReportFilename, Status> {
  match registry.resolve(resolved.project.as_str(), run_slug.as_str(), &resolved.host, filename.as_str()) {
    | Some(original) => {
      ReportFilename::try_from(original.as_str()).map_err(|_| Status::not_found("レポートが見つかりません。"))
    },
    | None => Err(Status::not_found("レポートが見つかりません。")),
  }
}

/// run のレポート `filename` の本文を、先頭から `max_bytes` まで読む。
///
/// 一覧で公開した名前の本文を takt_get_run で読むときに上流が失敗したら、その失敗を
/// ローカルの失敗へ落とさず、詳細と共通の固定の上流分類で返します。不在は名前の解決に
/// 失敗した時点で固定の不在として返っており、上流の文面からは証明しません。それ以外の
/// 上流の失敗は UNAVAILABLE、期限は DEADLINE_EXCEEDED です（issue #80 A1）。
pub(super) async fn read_report_body(
  source: &mut ReadSource,
  resolved: &ResolvedProject,
  run_slug: &RunSlug,
  filename: &ReportFilename,
  max_bytes: u64,
) -> Result<ContentRead, Status> {
  if !resolved.host.is_local() {
    // Remote / Unknown ではローカルのファイルを開かず、MCP の view report へ直接回します。
    return match source.read_remote_report(&resolved.cwd, run_slug, filename, max_bytes).await {
      | Ok(content) => Ok(ContentRead::Found(content)),
      | Err(error) => Err(remote_failure_status(RunReadFailure::NotListed, &error)),
    };
  }
  match read_report_content(resolved.cwd.clone(), run_slug.clone(), filename.clone(), max_bytes).await {
    | Err(failure @ (RunReadFailure::NotListed | RunReadFailure::Unreadable(_))) => {
      match source.read_remote_report(&resolved.cwd, run_slug, filename, max_bytes).await {
        | Ok(content) => Ok(ContentRead::Found(content)),
        | Err(error) => {
          tracing::warn!(run_slug = %run_slug.as_str(), local = failure.class(), error = error.class(), "レポート本文を保存場所からも takt_get_run からも読めませんでした。");
          Err(remote_failure_status(failure, &error))
        },
      }
    },
    | Ok(read) => Ok(read),
    | Err(failure) => Err(run_read_failure_status(failure)),
  }
}

/// run の指示書 `instruction_id` の本文を、先頭から `max_bytes` まで読む。
///
/// 一覧で公開した指示書の本文を takt_get_run で読むときに上流が失敗したら、レポートと
/// 同じく、その失敗をローカルの失敗へ落とさず、固定の上流分類と要約で返します
/// （issue #80 A1）。
pub(super) async fn read_instruction_body(
  source: &mut ReadSource,
  resolved: &ResolvedProject,
  run_slug: &RunSlug,
  instruction_id: InstructionId,
  max_bytes: u64,
) -> Result<ContentRead, Status> {
  if !resolved.host.is_local() {
    // Remote / Unknown ではローカルの指示書を開かず、MCP の view instructions へ直接回します。
    return match source.read_remote_instruction(&resolved.cwd, run_slug, instruction_id, max_bytes).await {
      | Ok(content) => Ok(ContentRead::Found(content)),
      | Err(error) => Err(remote_failure_status(RunReadFailure::NotListed, &error)),
    };
  }
  match run_progress::read_instruction_body(resolved.cwd.clone(), run_slug.clone(), instruction_id, max_bytes).await {
    | Err(failure @ (RunReadFailure::NotListed | RunReadFailure::Unreadable(_))) => {
      match source.read_remote_instruction(&resolved.cwd, run_slug, instruction_id, max_bytes).await {
        | Ok(content) => Ok(ContentRead::Found(content)),
        | Err(error) => {
          tracing::warn!(run_slug = %run_slug.as_str(), instruction_id = instruction_id.get(), local = failure.class(), error = error.class(), "指示書の本文を保存場所からも takt_get_run からも読めませんでした。");
          Err(remote_failure_status(failure, &error))
        },
      }
    },
    | Ok(read) => Ok(read),
    | Err(failure) => Err(run_read_failure_status(failure)),
  }
}
