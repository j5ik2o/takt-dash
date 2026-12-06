//! takt-mcp から集約した内部状態の型。
//!
//! これらの型は lib の公開 API の一部であり、後続のタスクの gRPC サーバーが
//! 読み取り系 API の応答を組み立てるために使います。

use std::{
  collections::{BTreeMap, BTreeSet},
  path::PathBuf,
};

use chrono::{DateTime, Utc};

use crate::domain::{
  ConversationId, GoalId, InquiryId, ProjectName, PullRequestNumber, PullRequestState, RegistrationRevision, RunSlug,
  ServerId, TaskName,
};

/// 切り詰めた文の末尾に付ける省略記号。
pub const ELLIPSIS: char = '…';

/// takt の応答の文と、takt の印がその文を途中で切ってあると言っているか（issue #230）。
///
/// `text` は応答の文のまま持ち、省略記号を混ぜません。印は文の形から推定せず、takt の応答の
/// `omissions` だけから決めます。省略記号を付けた表示用の文は [`PreviewText::display`] で作ります。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PreviewText {
  pub text:      String,
  pub truncated: bool,
}

impl PreviewText {
  /// 切っていないと分かっている文。
  pub fn complete(text: impl Into<String>) -> Self {
    PreviewText { text: text.into(), truncated: false }
  }

  /// 切ってあれば末尾に省略記号を 1 つ付けた、表示用の文。
  pub fn display(&self) -> String {
    with_ellipsis(&self.text, self.truncated)
  }
}

impl From<String> for PreviewText {
  fn from(text: String) -> Self {
    PreviewText::complete(text)
  }
}

impl From<&str> for PreviewText {
  fn from(text: &str) -> Self {
    PreviewText::complete(text)
  }
}

/// `cut` なら末尾に省略記号を 1 つ付ける。
pub fn with_ellipsis(text: &str, cut: bool) -> String {
  if cut {
    format!("{text}{ELLIPSIS}")
  } else {
    text.to_owned()
  }
}

/// 先頭 `max_chars` 文字（Unicode のスカラー値）に収め、超えた分を切ったときだけ省略記号を付ける。
pub fn truncate_chars(text: &str, max_chars: usize) -> String {
  match text.char_indices().nth(max_chars) {
    | Some((end, _)) => with_ellipsis(&text[..end], true),
    | None => text.to_owned(),
  }
}

/// ゴールの状態。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GoalStatus {
  Created,
  AwaitingMerge,
  Completed,
}

/// ゴールの実行状態。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecutionStatus {
  Active,
  Paused,
  Aborted,
}

/// タスクの状態。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskStatus {
  Pending,
  Running,
  Completed,
  Failed,
  Exceeded,
  PrFailed,
}

/// プロジェクトの接続状態。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionState {
  /// 最後の読み取りに成功している。
  Connected,
  /// 直近の読み取りに失敗したが、遅延のしきい値には達していない。
  Delayed,
  /// 連続失敗と経過時間のしきい値を超えて応答がない。
  Unresponsive,
}

/// 接続状態の遷移。出来事の検出と投影に使います。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConnectionTransition {
  /// 遷移前の状態。まだ一度も読めていない場合は None。
  pub previous: Option<ConnectionState>,
  /// 遷移後の状態。スロットが無い場合は None。
  pub next:     Option<ConnectionState>,
  /// 応答なしから接続中へ戻ったときの、応答なしだった時間。
  pub outage:   Option<chrono::Duration>,
}

/// アクティビティの出来事の種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EventKind {
  GoalCreated,
  RunStarted,
  TaskCompleted,
  Inquiry,
  AwaitingMerge,
  Paused,
  Blocked,
  ConnectionLost,
  ConnectionRestored,
  TaskFailed,
  TaskExceeded,
  TaskPrFailed,
  RunFailed,
  RunAborted,
  BackendStarted,
}

impl EventKind {
  /// SQLite に保存するときの種類の文字列。
  pub fn as_str(self) -> &'static str {
    match self {
      | EventKind::GoalCreated => "goal_created",
      | EventKind::RunStarted => "run_started",
      | EventKind::TaskCompleted => "task_completed",
      | EventKind::Inquiry => "inquiry",
      | EventKind::AwaitingMerge => "awaiting_merge",
      | EventKind::Paused => "paused",
      | EventKind::Blocked => "blocked",
      | EventKind::ConnectionLost => "connection_lost",
      | EventKind::ConnectionRestored => "connection_restored",
      | EventKind::TaskFailed => "task_failed",
      | EventKind::TaskExceeded => "task_exceeded",
      | EventKind::TaskPrFailed => "task_pr_failed",
      | EventKind::RunFailed => "run_failed",
      | EventKind::RunAborted => "run_aborted",
      | EventKind::BackendStarted => "backend_started",
    }
  }

  /// 保存済みの種類の文字列から復元する。
  ///
  /// 未知の種類は `None` を返し、`ActivityStore::recent_events` は一覧全体を失敗にします。
  /// `events` テーブルは行を 30 日残すため、種類が増えた版からその種類を知らない版へ
  /// backend を戻すと、新しい種類の行が残っているあいだアクティビティを読めません。
  /// 戻す手順は `docs/rollback.md` にあります。
  pub fn from_stored(value: &str) -> Option<Self> {
    match value {
      | "goal_created" => Some(EventKind::GoalCreated),
      | "run_started" => Some(EventKind::RunStarted),
      | "task_completed" => Some(EventKind::TaskCompleted),
      | "inquiry" => Some(EventKind::Inquiry),
      | "awaiting_merge" => Some(EventKind::AwaitingMerge),
      | "paused" => Some(EventKind::Paused),
      | "blocked" => Some(EventKind::Blocked),
      | "connection_lost" => Some(EventKind::ConnectionLost),
      | "connection_restored" => Some(EventKind::ConnectionRestored),
      | "task_failed" => Some(EventKind::TaskFailed),
      | "task_exceeded" => Some(EventKind::TaskExceeded),
      | "task_pr_failed" => Some(EventKind::TaskPrFailed),
      | "run_failed" => Some(EventKind::RunFailed),
      | "run_aborted" => Some(EventKind::RunAborted),
      | "backend_started" => Some(EventKind::BackendStarted),
      | _ => None,
    }
  }
}

/// 判断待ちの種類。未回答の問い合わせ・人のマージ待ちのゴール・ゴール登録の承認待ちを使います。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PendingDecisionType {
  Inquiry,
  AwaitingMerge,
  /// ゴール登録の承認待ち。
  GoalRegistration,
}

/// 判断待ちの問い合わせの種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InquiryKind {
  Question,
  OperationRequest,
}

/// 問い合わせの宛先。宛先が無い・null・知らない値は Human とみなす。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InquiryRecipient {
  Director,
  Human,
}

/// ゴールの一覧に含まれるゴール。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoalEntry {
  pub goal_id:             GoalId,
  pub status:              GoalStatus,
  pub execution_status:    ExecutionStatus,
  /// 一覧の目的。takt-mcp は 256 バイトで切った preview を返し、印を別の項目に持ちます。
  pub objective:           PreviewText,
  pub integration_branch:  String,
  pub pull_request_number: Option<PullRequestNumber>,
  pub pull_request_url:    Option<String>,
  /// takt-mcp の `pullRequest.state` から確認できた状態。欠損・未知値は `None`。
  pub pull_request_state:  Option<PullRequestState>,
  /// マージ待ちの起点（`resolve_awaiting_merge_at`）。
  /// awaiting_merge のゴールでは人のマージ待ちの起点です。awaiting_merge 通知の記録時刻と、
  /// 仕上げタスクの終了時刻と、前回の起点のうち最も遅いもので、
  /// 仕上げタスクが未着手・実行中のあいだは持ちません。
  /// awaiting_merge でないゴールでは、awaiting_merge 通知の記録時刻（無ければ `None`）です。
  pub awaiting_merge_at:   Option<DateTime<Utc>>,
  /// 一時停止の理由。実行状態が paused で理由が報告されたときだけ持ちます。
  pub paused_reason:       Option<String>,
}

/// タスクの一覧に含まれるタスク。配列順は tasks.yaml の順を保ちます。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskEntry {
  pub name:            TaskName,
  pub goal_id:         Option<GoalId>,
  pub status:          TaskStatus,
  pub started_at:      Option<DateTime<Utc>>,
  /// takt_list_tasks の completedAt。終わりの状態へ移った時刻です。
  pub completed_at:    Option<DateTime<Utc>>,
  pub run_slug:        Option<RunSlug>,
  /// takt_list_tasks の sourceRunSlug。完了タスクが元 run を指すときに持ちます。
  pub source_run_slug: Option<String>,
  pub current_step:    Option<String>,
  /// ゴールの仕上げタスクかどうか。
  pub merge_task:      bool,
}

impl TaskEntry {
  /// `goal_id` のゴールの仕上げタスクで、未着手か実行中か。
  /// 人のマージ待ちとマージ待ちの起点の判定に使います。
  pub fn is_active_merge_task_of(&self, goal_id: &GoalId) -> bool {
    self.merge_task
      && self.goal_id.as_ref() == Some(goal_id)
      && matches!(self.status, TaskStatus::Pending | TaskStatus::Running)
  }
}

/// takt_get_goal から得たゴールの詳細。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoalDetail {
  pub goal_id:             GoalId,
  pub status:              GoalStatus,
  pub execution_status:    ExecutionStatus,
  pub objective:           String,
  pub out_of_scope:        Vec<String>,
  pub acceptance_criteria: Vec<String>,
  pub constraints:         Vec<String>,
  pub specifications:      BTreeMap<String, String>,
  pub branch:              String,
  pub integration_branch:  String,
  pub work_log:            Vec<GoalWorkLogEntry>,
  pub questions:           Vec<GoalQuestionEntry>,
  pub tasks:               Vec<GoalTaskEntry>,
}

/// ゴールの作業記録。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoalWorkLogEntry {
  pub work_log_id: String,
  pub recorded_at: DateTime<Utc>,
  pub summary:     String,
}

/// ゴールに対する manager の質問と回答。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoalQuestionEntry {
  pub question_id:     String,
  pub kind:            String,
  pub status:          String,
  pub body:            String,
  pub options:         Vec<String>,
  pub answer_text:     Option<String>,
  pub answer_decision: Option<String>,
  pub answer_report:   Option<String>,
  pub created_at:      Option<DateTime<Utc>>,
  pub answered_at:     Option<DateTime<Utc>>,
}

/// ゴールに紐づくタスク。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoalTaskEntry {
  pub task_name: TaskName,
  pub status:    TaskStatus,
  pub run_slug:  Option<RunSlug>,
}

/// takt_list_tasks から得たタスクの詳細。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskDetail {
  pub project:             ProjectName,
  pub task_name:           TaskName,
  pub goal_id:             Option<GoalId>,
  pub status:              TaskStatus,
  pub summary:             String,
  pub created_at:          Option<DateTime<Utc>>,
  pub started_at:          Option<DateTime<Utc>>,
  pub completed_at:        Option<DateTime<Utc>>,
  pub run_slug:            Option<RunSlug>,
  pub linked_run_slugs:    Vec<RunSlug>,
  pub pull_request_number: Option<PullRequestNumber>,
  pub branch:              Option<String>,
  pub pull_request_url:    Option<String>,
}

/// ゴールに属する問い合わせ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InquiryEntry {
  pub inquiry_id: InquiryId,
  pub goal_id:    Option<GoalId>,
  pub kind:       InquiryKind,
  pub recipient:  InquiryRecipient,
  pub body:       PreviewText,
  pub options:    Vec<String>,
  pub answered:   bool,
  pub created_at: DateTime<Utc>,
}

/// takt_get_goal の通知（path=notifications）から得た通知。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotificationEntry {
  pub notification_id: String,
  /// 通知を読んだゴール。道具エラー時の前回値保持で、ゴール単位に引き継ぐために使います。
  pub goal_id:         GoalId,
  pub kind:            String,
  pub body:            String,
  pub recorded_at:     DateTime<Utc>,
}

/// run の状態。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunStatus {
  Running,
  Completed,
  Aborted,
  Failed,
}

impl TryFrom<&str> for RunStatus {
  type Error = crate::domain::DomainError;

  fn try_from(value: &str) -> Result<Self, Self::Error> {
    match value {
      | "running" => Ok(RunStatus::Running),
      | "completed" => Ok(RunStatus::Completed),
      | "aborted" => Ok(RunStatus::Aborted),
      | "failed" => Ok(RunStatus::Failed),
      | _ => Err(crate::domain::DomainError::Semantics("run の状態")),
    }
  }
}

/// run の実行で通ったステップ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunStepEntry {
  pub step_name:  String,
  pub model:      String,
  pub started_at: DateTime<Utc>,
  /// 終了時刻。継続中のステップは持ちません。
  pub ended_at:   Option<DateTime<Utc>>,
}

/// run のレポートの要約。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReportEntry {
  pub filename:   String,
  pub size_bytes: i64,
}

/// 実行中の run の情報。状態とステップの記録は run の保存場所から読みます。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunEntry {
  pub run_slug:                String,
  pub session_id:              String,
  pub task_name:               TaskName,
  pub goal_id:                 Option<GoalId>,
  pub summary:                 String,
  pub status:                  RunStatus,
  pub current_step:            Option<String>,
  pub current_step_number:     Option<i32>,
  pub total_steps:             Option<i32>,
  pub current_iteration:       Option<i32>,
  pub started_at:              Option<DateTime<Utc>>,
  pub current_step_started_at: Option<DateTime<Utc>>,
  pub last_log_at:             Option<DateTime<Utc>>,
  pub steps:                   Vec<RunStepEntry>,
  pub reports:                 Vec<ReportEntry>,
}

/// run のステップの記録。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepLogEntry {
  pub step_name: String,
  pub persona:   String,
  pub status:    String,
  pub content:   String,
  pub timestamp: DateTime<Utc>,
  pub iteration: i32,
}

/// 1回の読み取りで得た、1プロジェクト分の状態。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectSnapshot {
  pub goals:          Vec<GoalEntry>,
  pub tasks:          Vec<TaskEntry>,
  pub inquiries:      Vec<InquiryEntry>,
  pub runs:           Vec<RunEntry>,
  pub notifications:  Vec<NotificationEntry>,
  /// ゴール登録の承認待ち。承認待ちが無ければ空です。
  pub proposals:      Vec<RegistrationProposalEntry>,
  /// 終端状態のゴールで、補助読み取りに成功した項目。
  pub terminal_reads: TerminalReads,
}

/// 終端状態（完了または中止）のゴールのうち、その状態で補助読み取りに成功したゴール。
///
/// 状態が変わらない終端のゴールは、ここに載っている項目だけ読み取りを省きます。終端状態で読み取りに
/// 失敗した項目は載せず、次の周期で読み直します。質問と通知は別々に扱います。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TerminalReads {
  /// 質問（takt_list_goal_questions）を読めたゴール。
  pub questions:           BTreeSet<GoalId>,
  /// 通知（takt_get_goal の notifications）を読めたゴール。
  pub notifications:       BTreeSet<GoalId>,
  /// 通知を読めたときの一覧の件数（#40 の設計 2 の差分読みの記録）。
  pub notification_counts: BTreeMap<GoalId, u64>,
  /// `.takt/tasks.yaml` の鍵の記録（#40 の設計 10）。
  pub tasks_key:           Option<crate::mcp::tools::read_keys::TasksKeyRecord>,
  /// `.takt/goals/*/goal.json` の鍵の記録（#40 の設計 1・10）。
  pub goals_key:           Option<crate::mcp::tools::read_keys::GoalsKeyRecord>,
}

impl ProjectSnapshot {
  /// 空の状態。対象プロジェクトにゴールもタスクもない場合に使います。
  pub fn empty() -> Self {
    ProjectSnapshot {
      goals:          Vec::new(),
      tasks:          Vec::new(),
      inquiries:      Vec::new(),
      runs:           Vec::new(),
      notifications:  Vec::new(),
      proposals:      Vec::new(),
      terminal_reads: TerminalReads::default(),
    }
  }
}

/// 検出した出来事。SQLite へ記録する単位です。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActivityEvent {
  pub occurred_at: DateTime<Utc>,
  pub server_id:   String,
  pub project:     Option<String>,
  pub kind:        EventKind,
  pub body:        String,
  pub run_slug:    Option<RunSlug>,
}

/// 判断待ちの項目。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingDecision {
  pub decision_type:       PendingDecisionType,
  pub server_id:           ServerId,
  pub project:             ProjectName,
  pub goal_id:             Option<GoalId>,
  pub inquiry_kind:        Option<InquiryKind>,
  pub created_at:          DateTime<Utc>,
  pub body:                PreviewText,
  pub options:             Vec<String>,
  pub pull_request_number: Option<PullRequestNumber>,
  pub pull_request_url:    Option<String>,
  /// takt-mcp の `pullRequest.state` から確認できた状態。欠損・未知値は `None`。
  pub pull_request_state:  Option<PullRequestState>,
  pub stale:               bool,
  /// 問い合わせの識別子。マージ待ちと承認待ちは問い合わせではないため持ちません。
  pub inquiry_id:          Option<InquiryId>,
  /// ゴール登録の承認待ちの revision。それ以外の種別は持ちません。
  pub revision:            Option<RegistrationRevision>,
  /// マージ待ちのゴールの仕上げタスクの最後の状態。それ以外の種別は持ちません。
  pub merge_task_last:     Option<TaskStatus>,
}

/// 登録案の一覧を読んだ接続先。
///
/// revision はプロジェクトの cwd ごとに振られる小さな整数です。設定で接続先や cwd を切り替えた
/// あと、切替前に読んだ一覧の revision を切替後の接続先へ送らないよう、書き込みの前に、設定から
/// 解決した接続先と比べます。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProposalSource {
  /// 接続先を区別する鍵（[`crate::mcp::connection_key`]）。
  pub connection: String,
  /// 一覧を読んだプロジェクトの cwd。
  pub cwd:        PathBuf,
}

/// ゴール登録の承認待ち。提案そのものの保持と射影に使います。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegistrationProposalEntry {
  pub revision:             RegistrationRevision,
  /// この登録案を読んだ接続先。
  pub source:               ProposalSource,
  /// 登録案を持つ会話。takt-mcp は、承認・却下でこの値を必須にし、持ち主と照合します。
  pub conversation_id:      ConversationId,
  pub repository_directory: String,
  /// 提案の要約。判断待ちの本文として表示します。
  pub summary:              String,
}

/// 判断待ちの一覧の排他的な見方。問い合わせと人のマージ待ちを別々に取り出せます。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PendingDecisionFilter {
  All,
  Inquiry,
  AwaitingMerge,
}

/// 状態ストアが返す、1プロジェクト分の投影。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectView {
  pub name:              ProjectName,
  pub about:             String,
  pub server_id:         ServerId,
  /// 書き込み先のサーバー。サーバーが書き込み専用かどうかを組み立てで判定するために使う。
  pub write_server_id:   ServerId,
  /// 同時実行の上限（プロジェクトの .takt/config.yaml 由来）。
  pub concurrency:       i32,
  /// 読み取り server が宣言したファイルの所属。
  pub host:              crate::domain::ServerHost,
  pub connected:         bool,
  /// 接続状態。まだ一度も読めていない場合は None。
  pub connection_state:  Option<ConnectionState>,
  /// 最後に読めた時刻。応答がない間も保持します。
  pub last_read_at:      Option<DateTime<Utc>>,
  /// 永続化スナップショットから復元した未更新状態の保存時刻。最新読み取り成功後は None。
  pub restored_saved_at: Option<DateTime<Utc>>,
  pub goals:             Vec<GoalEntry>,
  pub tasks:             Vec<TaskEntry>,
  pub runs:              Vec<RunEntry>,
  /// 状態の元になった snapshot。プロジェクトがまだ一度も読めていない場合は None。
  pub snapshot:          Option<ProjectSnapshot>,
}

impl ProjectView {
  /// run 自身の記録を優先し、欠落時は同じ run に対応する保存タスクの所属が一致する場合だけ補う。
  pub(crate) fn run_goal_id<'a>(&'a self, slug: &str, recorded: Option<&'a GoalId>) -> Option<&'a GoalId> {
    recorded.or_else(|| {
      let mut direct = self.tasks.iter().filter(|task| task.run_slug.as_ref().is_some_and(|id| id.as_str() == slug));
      if let Some(first) = direct.next() {
        return common_task_goal(first, direct);
      }
      let mut resumed = self.tasks.iter().filter(|task| task.source_run_slug.as_deref() == Some(slug));
      common_task_goal(resumed.next()?, resumed)
    })
  }
}

fn common_task_goal<'a>(first: &'a TaskEntry, mut rest: impl Iterator<Item = &'a TaskEntry>) -> Option<&'a GoalId> {
  let goal = first.goal_id.as_ref()?;
  rest.all(|task| task.goal_id.as_ref() == Some(goal)).then_some(goal)
}

#[cfg(test)]
#[path = "model_preview_tests.rs"]
mod preview_tests;
