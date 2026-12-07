//! プロジェクト単位の状態スナップショット永続化と起動時復元（issue #181）。
//!
//! 既存の SQLite（`ActivityStore`）に `project_snapshots` テーブルを追加し、正常読み取り
//! 確定時にホワイトリスト DTO 経由でスナップショットを原子的に UPSERT します。認証情報・
//! 環境変数・接続先 URL・`cwd`・`ProposalSource`・`proposals`・一時ハンドルは一切保存しません。
//! `terminal_reads` のうち `questions`・`notification_counts` は保存し、再起動の後も
//! 終わったゴールの読みを省けるようにします（#576）。
//! `notifications`・`tasks_key`・`goals_key` は保存しません。
//! 起動時復元は破損・未知スキーマ版・所属不一致・I/O エラーのいずれでも起動を落とさず、
//! 警告ログを出して空状態（`Unread`）へフォールバックします。

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};

use crate::{
  activity::{format_timestamp, ActivityStore},
  config::{Config, Project},
  domain::{GoalId, InquiryId, PullRequestNumber, PullRequestState, RunSlug, TaskName},
  model::{
    ExecutionStatus, GoalEntry, GoalStatus, InquiryEntry, InquiryKind, InquiryRecipient, NotificationEntry,
    PreviewText, ProjectSnapshot, ReportEntry, RunEntry, RunStatus, RunStepEntry, TaskEntry, TaskStatus, TerminalReads,
  },
  store::{ConfirmedPullRequest, FinishRequest, GoalTermination, StateStore},
};

/// 永続化スナップショットのスキーマ版。非互換変更時に上げる。
pub const SNAPSHOT_SCHEMA_VERSION: u32 = 1;

/// 保存する `terminal_reads` の読みの形の版（#576）。復元では、版が今と違う記録を戻さず、
/// 終わったゴールの通知と質問を最初の周期で読み直させます。
///
/// 通知と質問の読み方（`parse_notification`・`parse_inquiry`・`resolve_inquiry`）や、終端の判定と
/// 省く条件（`is_terminal`・`is_unchanged_terminal_goal`）を変える PR では、この数を 1 つ上げます。
/// 上げないと、終わったゴールは古い読み方のまま残ります。
pub const TERMINAL_READS_VERSION: u32 = 1;

/// プロジェクトの永続化メタ情報（すべて非秘密）。
#[derive(Debug, Clone, Copy)]
pub struct SnapshotMeta<'a> {
  pub server_id:       &'a str,
  pub project_name:    &'a str,
  pub write_server_id: &'a str,
  pub file_host:       &'a str,
  pub authority_scope: &'a str,
}

impl<'a> SnapshotMeta<'a> {
  /// 設定のプロジェクト定義から非秘密のメタ情報を組み立てる。
  pub fn for_project(project: &'a Project, file_host: &'a str, authority_scope: &'a str) -> Self {
    SnapshotMeta {
      server_id: &project.server,
      project_name: &project.name,
      write_server_id: &project.write_server,
      file_host,
      authority_scope,
    }
  }
}

/// `project_snapshots` テーブルを作成する。
pub(crate) fn migrate(connection: &Connection) -> rusqlite::Result<()> {
  connection.execute_batch(
    "CREATE TABLE IF NOT EXISTS project_snapshots (
       server_id       TEXT    NOT NULL,
       project_name    TEXT    NOT NULL,
       schema_version  INTEGER NOT NULL,
       write_server_id TEXT    NOT NULL,
       file_host       TEXT    NOT NULL,
       authority_scope TEXT    NOT NULL,
       saved_at        TEXT    NOT NULL,
       last_read_at    TEXT    NOT NULL,
       snapshot_json   TEXT    NOT NULL,
       PRIMARY KEY (server_id, project_name)
     );",
  )
}

/// 1 プロジェクト分の正常読み取りスナップショットを原子的に UPSERT する。
pub fn save_project_snapshot(
  activity: &ActivityStore,
  meta: &SnapshotMeta<'_>,
  snapshot: &ProjectSnapshot,
  terminations: Option<&BTreeMap<GoalId, GoalTermination>>,
  last_read_at: DateTime<Utc>,
  saved_at: DateTime<Utc>,
) -> rusqlite::Result<()> {
  let dto = PersistedProjectSnapshotV1::from_domain(snapshot, terminations);
  let json = serde_json::to_string(&dto).map_err(|error| {
    rusqlite::Error::ToSqlConversionFailure(Box::new(std::io::Error::new(
      std::io::ErrorKind::InvalidData,
      format!("snapshot の直列化に失敗しました: {error}"),
    )))
  })?;
  activity.with_writer(|connection| {
    connection.execute(
      "INSERT INTO project_snapshots (
         server_id, project_name, schema_version, write_server_id, file_host,
         authority_scope, saved_at, last_read_at, snapshot_json
       ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
       ON CONFLICT(server_id, project_name) DO UPDATE SET
         schema_version  = excluded.schema_version,
         write_server_id = excluded.write_server_id,
         file_host       = excluded.file_host,
         authority_scope = excluded.authority_scope,
         saved_at        = excluded.saved_at,
         last_read_at    = excluded.last_read_at,
         snapshot_json   = excluded.snapshot_json",
      params![
        meta.server_id,
        meta.project_name,
        i64::from(SNAPSHOT_SCHEMA_VERSION),
        meta.write_server_id,
        meta.file_host,
        meta.authority_scope,
        format_timestamp(saved_at),
        format_timestamp(last_read_at),
        json,
      ],
    )?;
    Ok(())
  })
}

/// 指定した `(server_id, authority_scope, project_name)` の永続化スナップショットを削除する。
///
/// 別サーバーや別 `authority_scope`
/// に同名のプロジェクトが存在する場合でも、他方のスナップショットを 誤って消さないよう 3
/// 列すべてで絞り込みます。
pub fn delete_project_snapshot_scoped(
  activity: &ActivityStore,
  server_id: &str,
  authority_scope: &str,
  project_name: &str,
) -> rusqlite::Result<()> {
  activity.with_writer(|connection| {
    connection.execute(
      "DELETE FROM project_snapshots
       WHERE server_id = ?1 AND authority_scope = ?2 AND project_name = ?3",
      params![server_id, authority_scope, project_name],
    )?;
    Ok(())
  })
}

/// 起動時に SQLite から有効なプロジェクトスナップショットを読み、`StateStore` へ復元する。
///
/// 破損・未知スキーマ版・所属不一致・I/O エラーはいずれも起動を落とさず、警告ログを出して
/// 空状態（`Unread`）へフォールバックする。設定に無い行や所属不一致の残留行は削除する。
pub fn restore_into_state_store(
  activity: &ActivityStore,
  store: &StateStore,
  config: &Config,
  authority_scope: &str,
) -> usize {
  let rows = match load_all_rows(activity) {
    | Ok(rows) => rows,
    | Err(error) => {
      tracing::warn!(error = %error, "永続化スナップショットの読み取りに失敗したため、空状態で起動します。");
      return 0;
    },
  };
  let mut restored_count = 0;
  let mut scope_changed_logged = false;
  let mut stale_keys: Vec<(String, String, String)> = Vec::new();
  for row in rows {
    let Some(project) = config.projects.iter().find(|p| p.server == row.server_id && p.name == row.project_name) else {
      // 別 authority_scope に属する行は掃除対象にせず、同一 authority_scope
      // の残留行だけを削除する。
      if row.authority_scope == authority_scope {
        stale_keys.push((row.server_id, row.authority_scope, row.project_name));
      }
      continue;
    };
    let expected_host = config.host_for_project(project).generation_key();
    if row.write_server_id != project.write_server || row.file_host != expected_host {
      tracing::warn!(
        server_id = %row.server_id,
        project = %row.project_name,
        "設定の書き込み先または所属世代が変化したため、前回の永続化スナップショットを破棄します。"
      );
      stale_keys.push((row.server_id, row.authority_scope, row.project_name));
      continue;
    }
    if row.schema_version != i64::from(SNAPSHOT_SCHEMA_VERSION) {
      tracing::warn!(
        server_id = %row.server_id,
        project = %row.project_name,
        schema_version = row.schema_version,
        "未対応のスキーマ版のため、永続化スナップショットをスキップします。"
      );
      continue;
    }
    if row.authority_scope != authority_scope && !scope_changed_logged {
      tracing::info!("設定構成（authority scope）が変化していますが、所属が一致するプロジェクトを復元します。");
      scope_changed_logged = true;
    }
    match decode_row(&row) {
      | Ok(decoded) => {
        if store.restore_project_snapshot(
          &row.project_name,
          decoded.snapshot,
          decoded.last_read_at,
          decoded.saved_at,
          Some(row.authority_scope.clone()),
          decoded.terminations,
        ) {
          restored_count += 1;
        }
      },
      | Err(reason) => {
        tracing::warn!(
          server_id = %row.server_id,
          project = %row.project_name,
          reason = %reason,
          "永続化スナップショットが破損しているため、空状態から開始します。"
        );
      },
    }
  }
  for (server_id, row_scope, project_name) in stale_keys {
    if let Err(error) = delete_project_snapshot_scoped(activity, &server_id, &row_scope, &project_name) {
      tracing::warn!(
        server_id = %server_id,
        project = %project_name,
        error = %error,
        "不要な永続化スナップショット行の削除に失敗しました。"
      );
    }
  }
  restored_count
}

struct StoredRow {
  server_id:       String,
  project_name:    String,
  schema_version:  i64,
  write_server_id: String,
  file_host:       String,
  authority_scope: String,
  saved_at:        String,
  last_read_at:    String,
  snapshot_json:   String,
}

fn load_all_rows(activity: &ActivityStore) -> rusqlite::Result<Vec<StoredRow>> {
  activity.with_reader_conn(|connection| {
    let mut statement = connection.prepare(
      "SELECT server_id, project_name, schema_version, write_server_id, file_host,
              authority_scope, saved_at, last_read_at, snapshot_json
       FROM project_snapshots",
    )?;
    let rows = statement.query_map([], |row| {
      Ok(StoredRow {
        server_id:       row.get(0)?,
        project_name:    row.get(1)?,
        schema_version:  row.get(2)?,
        write_server_id: row.get(3)?,
        file_host:       row.get(4)?,
        authority_scope: row.get(5)?,
        saved_at:        row.get(6)?,
        last_read_at:    row.get(7)?,
        snapshot_json:   row.get(8)?,
      })
    })?;
    let mut out = Vec::new();
    for row in rows {
      out.push(row?);
    }
    Ok(out)
  })
}

struct DecodedSnapshot {
  snapshot:     ProjectSnapshot,
  last_read_at: DateTime<Utc>,
  saved_at:     DateTime<Utc>,
  terminations: BTreeMap<GoalId, GoalTermination>,
}

fn decode_row(row: &StoredRow) -> Result<DecodedSnapshot, &'static str> {
  let saved_at = parse_strict_timestamp(&row.saved_at)?;
  let last_read_at = parse_strict_timestamp(&row.last_read_at)?;
  let dto: PersistedProjectSnapshotV1 = serde_json::from_str(&row.snapshot_json).map_err(|_| "json_parse_error")?;
  let (snapshot, terminations) = dto.try_into_domain()?;
  Ok(DecodedSnapshot { snapshot, last_read_at, saved_at, terminations })
}

fn parse_strict_timestamp(text: &str) -> Result<DateTime<Utc>, &'static str> {
  DateTime::parse_from_rfc3339(text).map(|dt| dt.with_timezone(&Utc)).map_err(|_| "invalid_timestamp")
}

/// ホワイトリスト永続化 DTO（v1）。
#[derive(Debug, Serialize, Deserialize)]
struct PersistedProjectSnapshotV1 {
  goals:          Vec<PersistedGoalV1>,
  tasks:          Vec<PersistedTaskV1>,
  inquiries:      Vec<PersistedInquiryV1>,
  runs:           Vec<PersistedRunV1>,
  notifications:  Vec<PersistedNotificationV1>,
  #[serde(default)]
  terminations:   BTreeMap<String, PersistedGoalTerminationV1>,
  /// 終わったゴールの読みを省くための記録（#576）。中身は `PersistedTerminalReadsV1` だが、
  /// 壊れた記録や形の違う版の記録で行ごと捨てないよう、形を決めずに受け取る。
  /// 無い行（#576 より前の版が書いた行）は `None`。
  #[serde(default)]
  terminal_reads: Option<serde_json::Value>,
}

/// `terminal_reads` の中身。復元では `reads_version` が今の版と同じときだけ、この形へ解析する。
#[derive(Debug, Serialize, Deserialize)]
struct PersistedTerminalReadsV1 {
  /// 読みの形の版（`TERMINAL_READS_VERSION`）。今の版と違えば戻さない。
  reads_version:       u32,
  questions:           Vec<String>,
  notification_counts: BTreeMap<String, u64>,
}

#[derive(Debug, Serialize, Deserialize)]
struct PersistedPreviewTextV1 {
  text:      String,
  truncated: bool,
}

#[derive(Debug, Serialize, Deserialize)]
struct PersistedGoalV1 {
  goal_id:             String,
  status:              String,
  execution_status:    String,
  objective:           PersistedPreviewTextV1,
  integration_branch:  String,
  pull_request_number: Option<i64>,
  pull_request_url:    Option<String>,
  pull_request_state:  Option<String>,
  awaiting_merge_at:   Option<String>,
  paused_reason:       Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct PersistedTaskV1 {
  name:            String,
  goal_id:         Option<String>,
  status:          String,
  started_at:      Option<String>,
  completed_at:    Option<String>,
  run_slug:        Option<String>,
  source_run_slug: Option<String>,
  current_step:    Option<String>,
  merge_task:      bool,
}

#[derive(Debug, Serialize, Deserialize)]
struct PersistedInquiryV1 {
  inquiry_id: String,
  goal_id:    Option<String>,
  kind:       String,
  recipient:  String,
  body:       PersistedPreviewTextV1,
  options:    Vec<String>,
  answered:   bool,
  created_at: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct PersistedRunStepV1 {
  step_name:  String,
  model:      String,
  started_at: String,
  ended_at:   Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct PersistedReportV1 {
  filename:   String,
  size_bytes: i64,
}

#[derive(Debug, Serialize, Deserialize)]
struct PersistedRunV1 {
  run_slug:                String,
  session_id:              String,
  task_name:               String,
  goal_id:                 Option<String>,
  summary:                 String,
  status:                  String,
  current_step:            Option<String>,
  current_step_number:     Option<i32>,
  total_steps:             Option<i32>,
  current_iteration:       Option<i32>,
  started_at:              Option<String>,
  current_step_started_at: Option<String>,
  last_log_at:             Option<String>,
  steps:                   Vec<PersistedRunStepV1>,
  reports:                 Vec<PersistedReportV1>,
}

#[derive(Debug, Serialize, Deserialize)]
struct PersistedNotificationV1 {
  notification_id: String,
  goal_id:         String,
  kind:            String,
  body:            String,
  recorded_at:     String,
}

#[derive(Debug, Serialize, Deserialize)]
struct PersistedConfirmedPullRequestV1 {
  number: i64,
  state:  String,
}

#[derive(Debug, Serialize, Deserialize)]
struct PersistedGoalTerminationV1 {
  pull_request:             Option<PersistedConfirmedPullRequestV1>,
  finish_request_requested: bool,
}

impl PersistedProjectSnapshotV1 {
  fn from_domain(snapshot: &ProjectSnapshot, terminations: Option<&BTreeMap<GoalId, GoalTermination>>) -> Self {
    let goals = snapshot
      .goals
      .iter()
      .map(|g| PersistedGoalV1 {
        goal_id:             g.goal_id.as_str().to_owned(),
        status:              goal_status_str(g.status).to_owned(),
        execution_status:    execution_status_str(g.execution_status).to_owned(),
        objective:           PersistedPreviewTextV1 {
          text:      g.objective.text.clone(),
          truncated: g.objective.truncated,
        },
        integration_branch:  g.integration_branch.clone(),
        pull_request_number: g.pull_request_number.map(PullRequestNumber::get),
        pull_request_url:    g.pull_request_url.clone(),
        pull_request_state:  g.pull_request_state.map(|s| s.to_string()),
        awaiting_merge_at:   g.awaiting_merge_at.map(format_timestamp),
        paused_reason:       g.paused_reason.clone(),
      })
      .collect();
    let tasks = snapshot
      .tasks
      .iter()
      .map(|t| PersistedTaskV1 {
        name:            t.name.as_str().to_owned(),
        goal_id:         t.goal_id.as_ref().map(|id| id.as_str().to_owned()),
        status:          task_status_str(t.status).to_owned(),
        started_at:      t.started_at.map(format_timestamp),
        completed_at:    t.completed_at.map(format_timestamp),
        run_slug:        t.run_slug.as_ref().map(|s| s.as_str().to_owned()),
        source_run_slug: t.source_run_slug.clone(),
        current_step:    t.current_step.clone(),
        merge_task:      t.merge_task,
      })
      .collect();
    let inquiries = snapshot
      .inquiries
      .iter()
      .map(|i| PersistedInquiryV1 {
        inquiry_id: i.inquiry_id.as_str().to_owned(),
        goal_id:    i.goal_id.as_ref().map(|id| id.as_str().to_owned()),
        kind:       inquiry_kind_str(i.kind).to_owned(),
        recipient:  inquiry_recipient_str(i.recipient).to_owned(),
        body:       PersistedPreviewTextV1 { text: i.body.text.clone(), truncated: i.body.truncated },
        options:    i.options.clone(),
        answered:   i.answered,
        created_at: format_timestamp(i.created_at),
      })
      .collect();
    let runs = snapshot
      .runs
      .iter()
      .map(|r| PersistedRunV1 {
        run_slug:                r.run_slug.clone(),
        session_id:              r.session_id.clone(),
        task_name:               r.task_name.as_str().to_owned(),
        goal_id:                 r.goal_id.as_ref().map(|id| id.as_str().to_owned()),
        summary:                 r.summary.clone(),
        status:                  run_status_str(r.status).to_owned(),
        current_step:            r.current_step.clone(),
        current_step_number:     r.current_step_number,
        total_steps:             r.total_steps,
        current_iteration:       r.current_iteration,
        started_at:              r.started_at.map(format_timestamp),
        current_step_started_at: r.current_step_started_at.map(format_timestamp),
        last_log_at:             r.last_log_at.map(format_timestamp),
        steps:                   r
          .steps
          .iter()
          .map(|s| PersistedRunStepV1 {
            step_name:  s.step_name.clone(),
            model:      s.model.clone(),
            started_at: format_timestamp(s.started_at),
            ended_at:   s.ended_at.map(format_timestamp),
          })
          .collect(),
        reports:                 r
          .reports
          .iter()
          .map(|rep| PersistedReportV1 { filename: rep.filename.clone(), size_bytes: rep.size_bytes })
          .collect(),
      })
      .collect();
    let notifications = snapshot
      .notifications
      .iter()
      .map(|n| PersistedNotificationV1 {
        notification_id: n.notification_id.clone(),
        goal_id:         n.goal_id.as_str().to_owned(),
        kind:            n.kind.clone(),
        body:            n.body.clone(),
        recorded_at:     format_timestamp(n.recorded_at),
      })
      .collect();
    let terminations = terminations
      .map(|map| {
        map
          .iter()
          .filter_map(|(goal_id, record)| {
            let requested = record.finish_request == FinishRequest::Requested;
            if record.pull_request.is_none() && !requested {
              return None;
            }
            Some((goal_id.as_str().to_owned(), PersistedGoalTerminationV1 {
              pull_request:             record
                .pull_request
                .map(|pr| PersistedConfirmedPullRequestV1 { number: pr.number.get(), state: pr.state.to_string() }),
              finish_request_requested: requested,
            }))
          })
          .collect()
      })
      .unwrap_or_default();
    let terminal_reads = serde_json::to_value(PersistedTerminalReadsV1 {
      reads_version:       TERMINAL_READS_VERSION,
      questions:           snapshot.terminal_reads.questions.iter().map(|id| id.as_str().to_owned()).collect(),
      notification_counts: snapshot
        .terminal_reads
        .notification_counts
        .iter()
        .map(|(id, count)| (id.as_str().to_owned(), *count))
        .collect(),
    })
    .ok();
    PersistedProjectSnapshotV1 { goals, tasks, inquiries, runs, notifications, terminations, terminal_reads }
  }

  fn try_into_domain(self) -> Result<(ProjectSnapshot, BTreeMap<GoalId, GoalTermination>), &'static str> {
    let mut goals = Vec::with_capacity(self.goals.len());
    for g in self.goals {
      goals.push(GoalEntry {
        goal_id:             GoalId::try_from(g.goal_id.as_str()).map_err(|_| "invalid_goal_id")?,
        status:              parse_goal_status(&g.status)?,
        execution_status:    parse_execution_status(&g.execution_status)?,
        objective:           PreviewText { text: g.objective.text, truncated: g.objective.truncated },
        integration_branch:  g.integration_branch,
        pull_request_number: g
          .pull_request_number
          .map(PullRequestNumber::try_from)
          .transpose()
          .map_err(|_| "invalid_pr_number")?,
        pull_request_url:    g.pull_request_url,
        pull_request_state:  g
          .pull_request_state
          .as_deref()
          .map(PullRequestState::try_from)
          .transpose()
          .map_err(|_| "invalid_pr_state")?,
        awaiting_merge_at:   g.awaiting_merge_at.as_deref().map(parse_strict_timestamp).transpose()?,
        paused_reason:       g.paused_reason,
      });
    }
    let mut tasks = Vec::with_capacity(self.tasks.len());
    for t in self.tasks {
      tasks.push(TaskEntry {
        name:            TaskName::try_from(t.name.as_str()).map_err(|_| "invalid_task_name")?,
        goal_id:         t.goal_id.as_deref().map(GoalId::try_from).transpose().map_err(|_| "invalid_goal_id")?,
        status:          parse_task_status(&t.status)?,
        started_at:      t.started_at.as_deref().map(parse_strict_timestamp).transpose()?,
        completed_at:    t.completed_at.as_deref().map(parse_strict_timestamp).transpose()?,
        run_slug:        t.run_slug.as_deref().map(RunSlug::try_from).transpose().map_err(|_| "invalid_run_slug")?,
        source_run_slug: t.source_run_slug,
        current_step:    t.current_step,
        merge_task:      t.merge_task,
      });
    }
    let mut inquiries = Vec::with_capacity(self.inquiries.len());
    for i in self.inquiries {
      inquiries.push(InquiryEntry {
        inquiry_id: InquiryId::try_from(i.inquiry_id.as_str()).map_err(|_| "invalid_inquiry_id")?,
        goal_id:    i.goal_id.as_deref().map(GoalId::try_from).transpose().map_err(|_| "invalid_goal_id")?,
        kind:       parse_inquiry_kind(&i.kind)?,
        recipient:  parse_inquiry_recipient(&i.recipient)?,
        body:       PreviewText { text: i.body.text, truncated: i.body.truncated },
        options:    i.options,
        answered:   i.answered,
        created_at: parse_strict_timestamp(&i.created_at)?,
      });
    }
    let mut runs = Vec::with_capacity(self.runs.len());
    for r in self.runs {
      let mut steps = Vec::with_capacity(r.steps.len());
      for s in r.steps {
        steps.push(RunStepEntry {
          step_name:  s.step_name,
          model:      s.model,
          started_at: parse_strict_timestamp(&s.started_at)?,
          ended_at:   s.ended_at.as_deref().map(parse_strict_timestamp).transpose()?,
        });
      }
      runs.push(RunEntry {
        run_slug: r.run_slug,
        session_id: r.session_id,
        task_name: TaskName::try_from(r.task_name.as_str()).map_err(|_| "invalid_task_name")?,
        goal_id: r.goal_id.as_deref().map(GoalId::try_from).transpose().map_err(|_| "invalid_goal_id")?,
        summary: r.summary,
        status: RunStatus::try_from(r.status.as_str()).map_err(|_| "invalid_run_status")?,
        current_step: r.current_step,
        current_step_number: r.current_step_number,
        total_steps: r.total_steps,
        current_iteration: r.current_iteration,
        started_at: r.started_at.as_deref().map(parse_strict_timestamp).transpose()?,
        current_step_started_at: r.current_step_started_at.as_deref().map(parse_strict_timestamp).transpose()?,
        last_log_at: r.last_log_at.as_deref().map(parse_strict_timestamp).transpose()?,
        steps,
        reports: r
          .reports
          .into_iter()
          .map(|rep| ReportEntry { filename: rep.filename, size_bytes: rep.size_bytes })
          .collect(),
      });
    }
    let mut notifications = Vec::with_capacity(self.notifications.len());
    for n in self.notifications {
      notifications.push(NotificationEntry {
        notification_id: n.notification_id,
        goal_id:         GoalId::try_from(n.goal_id.as_str()).map_err(|_| "invalid_goal_id")?,
        kind:            n.kind,
        body:            n.body,
        recorded_at:     parse_strict_timestamp(&n.recorded_at)?,
      });
    }
    let mut terminations = BTreeMap::new();
    for (goal_id_text, record) in self.terminations {
      let goal_id = GoalId::try_from(goal_id_text.as_str()).map_err(|_| "invalid_goal_id")?;
      let pull_request = record
        .pull_request
        .map(|pr| -> Result<ConfirmedPullRequest, &'static str> {
          Ok(ConfirmedPullRequest {
            number: PullRequestNumber::try_from(pr.number).map_err(|_| "invalid_pr_number")?,
            state:  PullRequestState::try_from(pr.state.as_str()).map_err(|_| "invalid_pr_state")?,
          })
        })
        .transpose()?;
      let finish_request =
        if record.finish_request_requested { FinishRequest::Requested } else { FinishRequest::NotRequested };
      terminations.insert(goal_id, GoalTermination { pull_request, finish_request });
    }
    let terminal_reads = restore_terminal_reads(self.terminal_reads, &inquiries);
    Ok((
      ProjectSnapshot { goals, tasks, inquiries, runs, notifications, proposals: Vec::new(), terminal_reads },
      terminations,
    ))
  }
}

/// 行の `terminal_reads` から `questions` と `notification_counts` を戻す。
/// 設計は docs/design/issue-576.md §4.5 の手順 3・4。
///
/// 記録が使えなければ空にし、行のほかの欄はそのまま戻します。未回答の質問を持つゴールは
/// `questions` から外し、最初の周期で読み直させます。回答の印（`invalidate_goal_questions`）は
/// メモリにしか無く、回答から保存までの間の再起動で消えるためです。
fn restore_terminal_reads(value: Option<serde_json::Value>, inquiries: &[InquiryEntry]) -> TerminalReads {
  let Some(mut reads) = value.and_then(parse_terminal_reads) else {
    return TerminalReads::default();
  };
  let unanswered: BTreeSet<&GoalId> =
    inquiries.iter().filter(|inquiry| !inquiry.answered).filter_map(|inquiry| inquiry.goal_id.as_ref()).collect();
  reads.questions.retain(|goal_id| !unanswered.contains(goal_id));
  reads
}

/// 版が今と同じで、形とゴールの ID がすべて読める記録だけを解析する。
fn parse_terminal_reads(value: serde_json::Value) -> Option<TerminalReads> {
  if value.get("reads_version").and_then(serde_json::Value::as_u64) != Some(u64::from(TERMINAL_READS_VERSION)) {
    return None;
  }
  let persisted: PersistedTerminalReadsV1 = serde_json::from_value(value).ok()?;
  let questions =
    persisted.questions.iter().map(|id| GoalId::try_from(id.as_str()).ok()).collect::<Option<BTreeSet<_>>>()?;
  let notification_counts = persisted
    .notification_counts
    .iter()
    .map(|(id, count)| GoalId::try_from(id.as_str()).ok().map(|goal_id| (goal_id, *count)))
    .collect::<Option<BTreeMap<_, _>>>()?;
  Some(TerminalReads { questions, notification_counts, ..TerminalReads::default() })
}

fn goal_status_str(s: GoalStatus) -> &'static str {
  match s {
    | GoalStatus::Created => "created",
    | GoalStatus::AwaitingMerge => "awaiting_merge",
    | GoalStatus::Completed => "completed",
  }
}

fn parse_goal_status(s: &str) -> Result<GoalStatus, &'static str> {
  match s {
    | "created" => Ok(GoalStatus::Created),
    | "awaiting_merge" => Ok(GoalStatus::AwaitingMerge),
    | "completed" => Ok(GoalStatus::Completed),
    | _ => Err("invalid_goal_status"),
  }
}

fn execution_status_str(s: ExecutionStatus) -> &'static str {
  match s {
    | ExecutionStatus::Active => "active",
    | ExecutionStatus::Paused => "paused",
    | ExecutionStatus::Aborted => "aborted",
  }
}

fn parse_execution_status(s: &str) -> Result<ExecutionStatus, &'static str> {
  match s {
    | "active" => Ok(ExecutionStatus::Active),
    | "paused" => Ok(ExecutionStatus::Paused),
    | "aborted" => Ok(ExecutionStatus::Aborted),
    | _ => Err("invalid_execution_status"),
  }
}

fn task_status_str(s: TaskStatus) -> &'static str {
  match s {
    | TaskStatus::Pending => "pending",
    | TaskStatus::Running => "running",
    | TaskStatus::Completed => "completed",
    | TaskStatus::Failed => "failed",
    | TaskStatus::Exceeded => "exceeded",
    | TaskStatus::PrFailed => "pr_failed",
  }
}

fn parse_task_status(s: &str) -> Result<TaskStatus, &'static str> {
  match s {
    | "pending" => Ok(TaskStatus::Pending),
    | "running" => Ok(TaskStatus::Running),
    | "completed" => Ok(TaskStatus::Completed),
    | "failed" => Ok(TaskStatus::Failed),
    | "exceeded" => Ok(TaskStatus::Exceeded),
    | "pr_failed" => Ok(TaskStatus::PrFailed),
    | _ => Err("invalid_task_status"),
  }
}

fn inquiry_kind_str(k: InquiryKind) -> &'static str {
  match k {
    | InquiryKind::Question => "question",
    | InquiryKind::OperationRequest => "operation_request",
  }
}

fn parse_inquiry_kind(s: &str) -> Result<InquiryKind, &'static str> {
  match s {
    | "question" => Ok(InquiryKind::Question),
    | "operation_request" => Ok(InquiryKind::OperationRequest),
    | _ => Err("invalid_inquiry_kind"),
  }
}

fn inquiry_recipient_str(r: InquiryRecipient) -> &'static str {
  match r {
    | InquiryRecipient::Director => "director",
    | InquiryRecipient::Human => "human",
  }
}

fn parse_inquiry_recipient(s: &str) -> Result<InquiryRecipient, &'static str> {
  match s {
    | "director" => Ok(InquiryRecipient::Director),
    | "human" => Ok(InquiryRecipient::Human),
    | _ => Err("invalid_inquiry_recipient"),
  }
}

fn run_status_str(s: RunStatus) -> &'static str {
  match s {
    | RunStatus::Running => "running",
    | RunStatus::Completed => "completed",
    | RunStatus::Aborted => "aborted",
    | RunStatus::Failed => "failed",
  }
}

#[cfg(test)]
#[path = "snapshot_store_tests.rs"]
mod tests;
