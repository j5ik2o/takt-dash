//! takt-mcp の書き込み系道具（問い合わせ回答・取り下げ・マージ承認）の呼び出し。

use serde_json::{json, Value};

use super::{
  parse::{domain_value, optional_string, required_string},
  ToolError, ToolSetCore,
};
use crate::domain::{GoalId, InquiryId, MergeUntil, PullRequestNumber, TaskName};

/// takt_merge_goal_pr の結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeGoalPrResult {
  pub task_name: TaskName,
  pub workflow:  String,
}

impl<'a> ToolSetCore<'a> {
  /// 問い合わせへ回答する。`answer` は takt の `answer` オブジェクト（例: `{"text": "..."}`）。
  /// 応答の `questionId` を返します。takt の入力契約では `goalId` は必須（UUID）なので、
  /// `goal_id` は必須の引数として受け取ります。
  pub async fn answer_goal_question(
    &mut self,
    goal_id: &GoalId,
    question_id: &InquiryId,
    answer: Value,
  ) -> Result<InquiryId, ToolError> {
    let value = self
      .call_json(
        "takt_answer_goal_question",
        json!({ "goalId": goal_id.as_str(), "questionId": question_id.as_str(), "answer": answer }),
      )
      .await?;
    let question_id = optional_string(&value, "questionId")
      .ok_or_else(|| ToolError::Parse("takt_answer_goal_question の応答に questionId がありません".to_owned()))?;
    domain_value("inquiry ID", InquiryId::try_from(question_id.as_str()))
  }

  /// ゴールに属する未回答の質問を取り下げる。
  pub async fn withdraw_goal_question(
    &mut self,
    goal_id: &GoalId,
    question_id: &InquiryId,
    reason: Option<&str>,
  ) -> Result<InquiryId, ToolError> {
    let mut args = serde_json::Map::from_iter([
      ("goalId".to_owned(), Value::String(goal_id.as_str().to_owned())),
      ("questionId".to_owned(), Value::String(question_id.as_str().to_owned())),
    ]);
    if let Some(reason) = reason {
      args.insert("reason".to_owned(), Value::String(reason.to_owned()));
    }
    let value = self.call_json("takt_withdraw_goal_question", Value::Object(args)).await?;
    let returned = optional_string(&value, "questionId")
      .ok_or_else(|| ToolError::Parse("takt_withdraw_goal_question の応答に questionId がありません".to_owned()))?;
    domain_value("inquiry ID", InquiryId::try_from(returned.as_str()))
  }

  /// ゴールに属さない未回答の問い合わせを取り下げる。
  pub async fn withdraw_standalone_inquiry(
    &mut self,
    inquiry_id: &InquiryId,
    reason: &str,
  ) -> Result<InquiryId, ToolError> {
    let value = self
      .call_json("takt_withdraw_standalone_inquiry", json!({ "id": inquiry_id.as_str(), "reason": reason }))
      .await?;
    let returned = value
      .get("inquiry")
      .and_then(|inquiry| optional_string(inquiry, "id"))
      .or_else(|| optional_string(&value, "id"))
      .ok_or_else(|| {
        ToolError::Parse("takt_withdraw_standalone_inquiry の応答に inquiry.id がありません".to_owned())
      })?;
    domain_value("inquiry ID", InquiryId::try_from(returned.as_str()))
  }

  /// プルリクエストのマージを承認する。依頼したタスク名とワークフローを返します。
  pub async fn merge_goal_pr(
    &mut self,
    goal_id: &GoalId,
    pr_number: PullRequestNumber,
    until: MergeUntil,
  ) -> Result<MergeGoalPrResult, ToolError> {
    let value = self
      .call_json(
        "takt_merge_goal_pr",
        json!({ "goalId": goal_id.as_str(), "prNumber": pr_number.get(), "until": until.as_str() }),
      )
      .await?;
    Ok(MergeGoalPrResult {
      task_name: domain_value("タスク名", TaskName::try_from(required_string(&value, "taskName")?.as_str()))?,
      workflow:  required_string(&value, "workflow")?,
    })
  }
}
