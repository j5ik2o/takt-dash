//! #40「読みを減らす PR」：2 段の読み（全部読み・速い段）の実装。
//!
//! [`ToolSetCore::read_snapshot_scoped`] は poller だけが呼びます。既存の
//! `read_snapshot`（直列・差分読みなし・予算なし）は変えずに残します。
//!
//! - 速い段は前回のゴールの一覧・通知を使い、`takt_list_goals` と通知の `takt_get_goal`
//!   を呼ばない。goal.json の鍵が変わった周期と、ゴールに属す
//!   タスクが変わった周期は、同じ周期で全部読みに上げる。
//! - tasks.yaml は、stat の鍵が前回と同じで落ち着いていれば中身を読まずに、 中身が同じなら takt
//!   を呼ばずに省く（設計 10）。
//! - HTTP の読みでは、プロジェクトの中の呼び出しを枝に分けて並べる（設計 3）。 補助の読みが 1
//!   回時間切れになったら、残りの補助の読みは送らずに前回値へ 縮退する（設計 4
//!   の予算）。枝が無い（stdio）ときは直列に読む。

use std::{
  collections::{BTreeMap, BTreeSet, HashMap},
  sync::Arc,
  time::Duration,
};

use chrono::{DateTime, Utc};

use super::{
  goal::{prev_inquiries, resolve_inquiry, ParsedInquiry},
  previous::{degrades_to_previous, is_terminal, is_unchanged_terminal_goal},
  read_keys::{
    capture_file_key, capture_goals, capture_tasks, goals_unchanged, local_task_names, read_file_with_key,
    task_status_name, FileKeyFn, GoalsKeyRecord, TasksKeyRecord,
  },
  ToolError, ToolSetCore,
};
use crate::{
  domain::{GoalId, RunSlug},
  mcp::client::{AuxBudget, AuxBudgetSlot},
  model::{GoalEntry, InquiryEntry, ProjectSnapshot, TaskEntry, TaskStatus, TerminalReads},
  run_progress::RunLogHandle,
  workflow_progress::WorkflowProgressData,
};

/// 段つき読みの終わりに、補助の読みの予算を必ず外すための番人。
///
/// 予算は 1 回の段つき読みの間だけ全部の枝で共有し、終わり（成功・誤り・取り消し）で
/// 必ず外します。番人は入れ物（[`AuxBudgetSlot`]）への共有参照だけを持つため、
/// 読みの未来が取り消しで落ちても掃除が走り、未来の Send 性にも影響しません。
struct BudgetGuard {
  slots: Vec<Arc<AuxBudgetSlot>>,
}

impl Drop for BudgetGuard {
  fn drop(&mut self) {
    for slot in &self.slots {
      slot.set(None);
    }
  }
}

/// 1 周期の読みの種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadScope {
  Full,
  Fast,
}

/// 段つき読みの指定。poller が周期ごとに組み立てます。
pub struct ScopedOptions {
  /// 周期の始めに決めた種類。
  pub scope:      ReadScope,
  /// 鍵を使える読みか（HTTP の読みだけ。stdio は常に全部読みで鍵を使わない）。
  pub use_keys:   bool,
  /// tasks.yaml の鍵で `takt_list_tasks` を省くか。
  pub tasks_skip: bool,
  /// 鍵が落ち着くまでの時間。
  pub key_settle: Duration,
  /// stat の 5 成分の取り方。
  pub file_key:   FileKeyFn,
  /// 前の周期の workflow の覚え（速い段だけ渡す。全部読みは空を渡す）。
  pub workflows:  HashMap<String, Option<Vec<String>>>,
  /// 補助の読みの予算（この読みの枝すべてで共有する）。
  pub budget:     Arc<AuxBudget>,
}

/// 段つき読みの結果。実際に読んだ種類と、周期の行へ出す数えを含みます。
#[derive(Debug)]
pub struct ScopedRead {
  pub snapshot:                 ProjectSnapshot,
  /// 実際に読んだ種類。速い段から上げた周期は `Full`。
  pub read:                     ReadScope,
  /// 速い段から全部読みに上げたか。
  pub upgraded:                 bool,
  /// そのうち goal.json の鍵で上げたか。
  pub goals_upgraded:           bool,
  /// `takt_list_tasks` を省いたか（読み直した周期は含まない）。
  pub tasks_skipped:            bool,
  /// 省いたうち、stat は違ったが中身が同じだったか。
  pub content_skipped:          bool,
  /// 省いた周期で補助の読みが時間切れになり、`takt_list_tasks` を読み直したか。
  pub forced_tasks:             bool,
  /// ローカルの写しと takt の答えが合わなかったか。
  pub local_mismatch:           bool,
  /// 鍵を使えるか（ローカルの写しが読めて、合っている）。
  pub keys_usable:              bool,
  /// 予算で省いた補助の読みの数。
  pub tool_skipped:             usize,
  /// この読みで使った workflow の覚え。次の速い段へ渡すために返す。
  pub workflows:                HashMap<String, Option<Vec<String>>>,
  /// この読みで run ごとに得た進行図の材料（issue #280）。
  pub(crate) workflow_progress: BTreeMap<RunSlug, WorkflowProgressData>,
}

/// ゴールに属すタスクが増えた・消えた・変わった、または前回のゴールの一覧に
/// 無いゴールを指すタスクがあるか。`current_step` は比べない。
fn goal_tasks_changed(prev: &ProjectSnapshot, tasks: &[TaskEntry]) -> bool {
  let shape = |list: &[TaskEntry]| {
    list
      .iter()
      .filter(|task| task.goal_id.is_some())
      .map(|task| {
        (
          task.name.clone(),
          task.goal_id.clone(),
          task.status,
          task.merge_task,
          task.started_at,
          task.completed_at,
          task.run_slug.clone(),
        )
      })
      .collect::<Vec<_>>()
  };
  if shape(&prev.tasks) != shape(tasks) {
    return true;
  }
  tasks
    .iter()
    .filter_map(|task| task.goal_id.as_ref())
    .any(|goal_id| !prev.goals.iter().any(|goal| &goal.goal_id == goal_id))
}

/// タスクを読む段の結果。
struct TasksPhase {
  tasks:           Vec<TaskEntry>,
  key:             Option<TasksKeyRecord>,
  mismatch:        bool,
  skipped:         bool,
  content_skipped: bool,
}

/// 通知の段の結果（速い段では呼ばない）。
type NotificationsPhase = (
  Vec<crate::model::NotificationEntry>,
  BTreeMap<GoalId, DateTime<Utc>>,
  BTreeSet<GoalId>,
  BTreeMap<GoalId, u64>,
  bool,
);

fn empty_notifications() -> NotificationsPhase {
  (Vec::new(), BTreeMap::new(), BTreeSet::new(), BTreeMap::new(), false)
}

impl<'a> ToolSetCore<'a> {
  /// tasks.yaml を読み、前後の中身が同じで項目がローカルの写しと合うときだけ
  /// 鍵の記録を返す。
  async fn read_tasks_recording(&mut self, opts: &ScopedOptions) -> Result<TasksPhase, ToolError> {
    let before = if opts.use_keys { capture_tasks(&self.cwd, opts.file_key, opts.key_settle) } else { None };
    let tasks = self.list_tasks().await?;
    let after = if opts.use_keys { capture_tasks(&self.cwd, opts.file_key, opts.key_settle) } else { None };
    let Some((before, after)) = before.zip(after) else {
      return Ok(TasksPhase { tasks, key: None, mismatch: false, skipped: false, content_skipped: false });
    };
    if before.content != after.content {
      return Ok(TasksPhase { tasks, key: None, mismatch: false, skipped: false, content_skipped: false });
    }
    let names: Vec<(String, String)> =
      tasks.iter().map(|task| (task.name.as_str().to_owned(), task_status_name(task.status).to_owned())).collect();
    if local_task_names(&after.content) != names {
      return Ok(TasksPhase { tasks, key: None, mismatch: true, skipped: false, content_skipped: false });
    }
    Ok(TasksPhase { tasks, key: Some(after), mismatch: false, skipped: false, content_skipped: false })
  }

  /// タスクの段：速い段で鍵が同じなら省き、そうでなければ読む。
  async fn tasks_phase(
    &mut self,
    prev: Option<&ProjectSnapshot>,
    fast: bool,
    opts: &ScopedOptions,
  ) -> Result<TasksPhase, ToolError> {
    if fast && opts.tasks_skip && opts.use_keys {
      if let Some(snapshot) = prev {
        if let Some(recorded) = &snapshot.terminal_reads.tasks_key {
          let path = self.cwd.join(".takt").join("tasks.yaml");
          if let Some((key, _settled)) = capture_file_key(&path, opts.file_key, opts.key_settle) {
            if recorded.settled && recorded.key == key {
              return Ok(TasksPhase {
                tasks:           snapshot.tasks.clone(),
                key:             Some(recorded.clone()),
                mismatch:        false,
                skipped:         true,
                content_skipped: false,
              });
            }
            if let Some((key, settled, content)) = read_file_with_key(&path, opts.file_key, opts.key_settle) {
              if *recorded.content == *content {
                return Ok(TasksPhase {
                  tasks:           snapshot.tasks.clone(),
                  key:             Some(TasksKeyRecord { key, settled, content: recorded.content.clone() }),
                  mismatch:        false,
                  skipped:         true,
                  content_skipped: true,
                });
              }
            }
          }
        }
      }
    }
    self.read_tasks_recording(opts).await
  }

  /// ゴールに属さない問い合わせの段。縮退できる失敗は前回値にする。
  async fn standalone_phase(&mut self, prev: Option<&ProjectSnapshot>) -> Result<Vec<ParsedInquiry>, ToolError> {
    match self.list_standalone_inquiries().await {
      | Ok(entries) => Ok(entries),
      | Err(error) if degrades_to_previous(&error) => Ok(prev_inquiries(prev, |goal_id| goal_id.is_none())),
      | Err(error) => Err(error),
    }
  }

  /// 質問の段：ゴールに属さない問い合わせ（読み済み）とゴールごとの質問を合わせる。
  async fn questions_phase(
    &mut self,
    goals: &[GoalEntry],
    prev: Option<&ProjectSnapshot>,
    observed_at: DateTime<Utc>,
    standalone: Vec<ParsedInquiry>,
  ) -> Result<(Vec<InquiryEntry>, BTreeSet<GoalId>), ToolError> {
    let mut inquiries: Vec<ParsedInquiry> = standalone;
    let mut read_in_terminal = BTreeSet::new();
    for goal in goals {
      if is_unchanged_terminal_goal(goal, prev, |reads| &reads.questions) {
        inquiries.extend(prev_inquiries(prev, |goal_id| goal_id == Some(&goal.goal_id)));
        read_in_terminal.insert(goal.goal_id.clone());
        continue;
      }
      match self.list_goal_questions(&goal.goal_id).await {
        | Ok(mut entries) => {
          inquiries.append(&mut entries);
          if is_terminal(goal) {
            read_in_terminal.insert(goal.goal_id.clone());
          }
        },
        | Err(error) if degrades_to_previous(&error) => {
          inquiries.extend(prev_inquiries(prev, |goal_id| goal_id == Some(&goal.goal_id)))
        },
        | Err(error) => return Err(error),
      }
    }
    let inquiries = inquiries.into_iter().map(|parsed| resolve_inquiry(parsed, prev, observed_at)).collect();
    Ok((inquiries, read_in_terminal))
  }

  /// 登録案の段。縮退できる失敗は前回値にする（今の `read_snapshot` と同じ）。
  async fn proposals_phase(
    &mut self,
    prev: Option<&ProjectSnapshot>,
  ) -> Result<Vec<crate::model::RegistrationProposalEntry>, ToolError> {
    let known = prev.map(|snapshot| snapshot.proposals.as_slice()).unwrap_or_default();
    match self.list_goal_registration_proposals(known).await {
      | Ok(entries) => Ok(entries),
      | Err(error) if matches!(error, ToolError::Parse(_)) || degrades_to_previous(&error) => {
        Ok(prev.map(|snapshot| snapshot.proposals.clone()).unwrap_or_default())
      },
      | Err(error) => Err(error),
    }
  }

  /// 段つきの読み。`branches` は並べる枝の道具のまとまり（HTTP の読みだけ。
  /// 空なら直列に読む）。
  pub async fn read_snapshot_scoped(
    &mut self,
    prev: Option<&ProjectSnapshot>,
    run_logs: &RunLogHandle,
    branches: &mut [&mut ToolSetCore<'a>],
    opts: ScopedOptions,
  ) -> Result<ScopedRead, ToolError> {
    // 予算はこの読みの間だけ、全部の枝で共有します。終わり（成功・誤り・取り消し）では
    // 番人が必ず外すため、使い回した道具のまとまりへ次の読みで予算が残りません。
    self.shared.set(Some(opts.budget.clone()));
    for branch in branches.iter_mut() {
      branch.shared.set(Some(opts.budget.clone()));
    }
    let _budget_guard = BudgetGuard {
      slots: std::iter::once(self.shared.clone()).chain(branches.iter().map(|branch| branch.shared.clone())).collect(),
    };
    self.read_snapshot_scoped_body(prev, run_logs, branches, opts).await
  }

  /// 段つき読みの本体。予算の出し入れは [`Self::read_snapshot_scoped`] が担います。
  async fn read_snapshot_scoped_body(
    &mut self,
    prev: Option<&ProjectSnapshot>,
    run_logs: &RunLogHandle,
    branches: &mut [&mut ToolSetCore<'a>],
    opts: ScopedOptions,
  ) -> Result<ScopedRead, ToolError> {
    self.workflows = opts.workflows.clone();
    let observed_at = Utc::now();
    let goals_before: Option<GoalsKeyRecord> =
      if opts.use_keys { capture_goals(&self.cwd, opts.file_key, opts.key_settle) } else { None };

    // 速い段の始めに goal.json の鍵で上げるかを決める。
    let mut fast = opts.scope == ReadScope::Fast && prev.is_some();
    let mut goals_upgraded = false;
    if fast && opts.use_keys {
      let snapshot = prev.expect("fast は前回があるときだけです");
      let same = match (&snapshot.terminal_reads.goals_key, &goals_before) {
        | (Some(recorded), Some(now)) => goals_unchanged(recorded, now, &self.cwd, opts.file_key, opts.key_settle),
        | _ => false,
      };
      if !same {
        fast = false;
        goals_upgraded = true;
      }
    }
    let mut upgraded = goals_upgraded;
    // タスクを省くかは、周期の始めに決めた段で決める。goal.json の鍵で上げた
    // 周期でも tasks.yaml の鍵が同じなら省く（期限の起点は進めない）。
    let initial_fast = opts.scope == ReadScope::Fast && prev.is_some();

    let (mut goals, mut counts): (Vec<GoalEntry>, BTreeMap<GoalId, Option<u64>>) = if fast {
      let snapshot = prev.expect("fast は前回があるときだけです");
      let counts =
        snapshot.terminal_reads.notification_counts.iter().map(|(id, count)| (id.clone(), Some(*count))).collect();
      (snapshot.goals.clone(), counts)
    } else {
      self.list_goals_with_counts().await?
    };

    let mut tasks_phase: TasksPhase;
    let mut inquiries: Vec<InquiryEntry>;
    let mut questions_read: BTreeSet<GoalId>;
    let mut notifications_phase: NotificationsPhase;
    let proposals: Vec<crate::model::RegistrationProposalEntry>;
    let mut runs: Vec<crate::model::RunEntry>;
    let mut tasks_read_at: DateTime<Utc>;

    if !initial_fast {
      // 全部読み：ゴールが先に決まっているので、残りの段を並べられる。
      if branches.len() >= 3 {
        let (b0, rest) = branches.split_at_mut(1);
        let (b1, rest2) = rest.split_at_mut(1);
        // 中心の読み（タスク）が失敗したら、補助の読みを待たずに周期を終えます。
        // 補助の未来を落とすことで、その呼び出しを取り消します（周期の所要が
        // 前の直列より長くならないため）。
        let mut tasks_fut = Box::pin(self.tasks_phase(prev, false, &opts));
        let mut questions_fut = Box::pin(async {
          let standalone = b0[0].standalone_phase(prev).await?;
          b0[0].questions_phase(&goals, prev, observed_at, standalone).await
        });
        let mut notifications_fut = Box::pin(b1[0].list_notifications_scoped(&goals, &counts, prev));
        let mut proposals_fut = Box::pin(rest2[0].proposals_phase(prev));
        let mut tasks_result = None;
        let mut questions_result = None;
        let mut notifications_result = None;
        let mut proposals_result = None;
        loop {
          if tasks_result.is_some()
            && questions_result.is_some()
            && notifications_result.is_some()
            && proposals_result.is_some()
          {
            break;
          }
          tokio::select! {
            biased;
            result = &mut tasks_fut, if tasks_result.is_none() => {
              if let Err(error) = result {
                return Err(error);
              }
              tasks_result = Some(result);
            },
            result = &mut questions_fut, if questions_result.is_none() => {
              questions_result = Some(result);
            },
            result = &mut notifications_fut, if notifications_result.is_none() => {
              notifications_result = Some(result);
            },
            result = &mut proposals_fut, if proposals_result.is_none() => {
              proposals_result = Some(result);
            },
          }
        }
        drop(tasks_fut);
        drop(questions_fut);
        drop(notifications_fut);
        drop(proposals_fut);
        tasks_phase = tasks_result.expect("タスクの段は終わっています")?;
        (inquiries, questions_read) = questions_result.expect("質問の段は終わっています")?;
        notifications_phase = notifications_result.expect("通知の段は終わっています")?;
        tasks_read_at = Utc::now();
        // run と登録案の両方が輸送の誤りのときは、run の誤りを先に返します。
        runs = self.get_running_runs(&tasks_phase.tasks, prev, run_logs).await?;
        proposals = proposals_result.expect("登録案の段は終わっています")?;
      } else {
        tasks_phase = self.tasks_phase(prev, false, &opts).await?;
        let standalone = self.standalone_phase(prev).await?;
        (inquiries, questions_read) = self.questions_phase(&goals, prev, observed_at, standalone).await?;
        notifications_phase = self.list_notifications_scoped(&goals, &counts, prev).await?;
        tasks_read_at = Utc::now();
        runs = self.get_running_runs(&tasks_phase.tasks, prev, run_logs).await?;
        proposals = self.proposals_phase(prev).await?;
      }
    } else {
      // 速い段：タスクと問い合わせを並べ、上げるか決めてから残りを読む。
      let (tasks_result, standalone_result) = if !branches.is_empty() {
        // 中心の読み（タスク）が失敗したら、補助の読みを待たずに周期を終えます。
        let mut tasks_fut = Box::pin(self.tasks_phase(prev, true, &opts));
        let mut standalone_fut = Box::pin(branches[0].standalone_phase(prev));
        let mut tasks_done = None;
        let mut standalone_done = None;
        loop {
          if tasks_done.is_some() && standalone_done.is_some() {
            break;
          }
          tokio::select! {
            biased;
            result = &mut tasks_fut, if tasks_done.is_none() => {
              if let Err(error) = result {
                return Err(error);
              }
              tasks_done = Some(result);
            },
            result = &mut standalone_fut, if standalone_done.is_none() => {
              standalone_done = Some(result);
            },
          }
        }
        drop(tasks_fut);
        drop(standalone_fut);
        (tasks_done.expect("タスクの段は終わっています"), standalone_done.expect("問い合わせの段は終わっています"))
      } else {
        let tasks = self.tasks_phase(prev, true, &opts).await;
        let standalone = self.standalone_phase(prev).await;
        (tasks, standalone)
      };
      tasks_phase = tasks_result?;
      let standalone = standalone_result?;
      tasks_read_at = Utc::now();
      if fast {
        let snapshot = prev.expect("fast は前回があるときだけです");
        if goal_tasks_changed(snapshot, &tasks_phase.tasks) {
          let (new_goals, new_counts) = self.list_goals_with_counts().await?;
          goals = new_goals;
          counts = new_counts;
          fast = false;
          upgraded = true;
        }
      }
      if branches.len() >= 3 {
        let (b0, rest) = branches.split_at_mut(1);
        let (b1, rest2) = rest.split_at_mut(1);
        let (questions_result, notifications_result, proposals_result, runs_result) = tokio::join!(
          b0[0].questions_phase(&goals, prev, observed_at, standalone),
          async {
            if fast {
              Ok(empty_notifications())
            } else {
              b1[0].list_notifications_scoped(&goals, &counts, prev).await
            }
          },
          rest2[0].proposals_phase(prev),
          self.get_running_runs(&tasks_phase.tasks, prev, run_logs),
        );
        (inquiries, questions_read) = questions_result?;
        notifications_phase = notifications_result?;
        runs = runs_result?;
        proposals = proposals_result?;
      } else {
        (inquiries, questions_read) = self.questions_phase(&goals, prev, observed_at, standalone).await?;
        notifications_phase =
          if fast { empty_notifications() } else { self.list_notifications_scoped(&goals, &counts, prev).await? };
        runs = self.get_running_runs(&tasks_phase.tasks, prev, run_logs).await?;
        proposals = self.proposals_phase(prev).await?;
      }
    }

    // 省いた周期で補助の読みが時間切れになったら、その周期のうちに
    // `takt_list_tasks` を読む（設計 10 の規則 8）。
    let mut forced_tasks = false;
    if tasks_phase.skipped && opts.budget.timed_out() {
      tasks_phase.tasks = self.list_tasks().await?;
      // マージ待ちの起点は、強制で読んだタスクの応答が返った後の時刻で決めます。
      tasks_read_at = Utc::now();
      tasks_phase.key = None;
      tasks_phase.skipped = false;
      forced_tasks = true;
      runs = self.get_running_runs(&tasks_phase.tasks, prev, run_logs).await?;
      // 強制で読んだタスクも、ふつうに読んだタスクと同じ上げる判断を通します。
      // ゴールに属すタスクが変わっていたら、ゴール・通知を読み直して同じ
      // 周期に全部読みへ上げ、混ざった snapshot を採用しません。
      if let Some(snapshot) = prev {
        if goal_tasks_changed(snapshot, &tasks_phase.tasks) {
          let (new_goals, new_counts) = self.list_goals_with_counts().await?;
          // この周期に読めた補助の結果（standalone の答え、既知のゴールの答え）は
          // 捨てません。読み直すのは新しいゴールの質問だけで、それも予算が尽きて
          // 読めなかった分は次の周期で出ます。
          let known: BTreeSet<GoalId> = goals.iter().map(|goal| goal.goal_id.clone()).collect();
          let fresh_goals: Vec<GoalEntry> =
            new_goals.iter().filter(|goal| !known.contains(&goal.goal_id)).cloned().collect();
          if !fresh_goals.is_empty() {
            let (extra, extra_read) = if branches.is_empty() {
              self.questions_phase(&fresh_goals, prev, observed_at, Vec::new()).await?
            } else {
              branches[0].questions_phase(&fresh_goals, prev, observed_at, Vec::new()).await?
            };
            inquiries.extend(extra);
            questions_read.extend(extra_read);
          }
          goals = new_goals;
          counts = new_counts;
          notifications_phase = if branches.len() >= 2 {
            branches[1].list_notifications_scoped(&goals, &counts, prev).await?
          } else if branches.len() == 1 {
            branches[0].list_notifications_scoped(&goals, &counts, prev).await?
          } else {
            self.list_notifications_scoped(&goals, &counts, prev).await?
          };
          fast = false;
          upgraded = true;
        }
      }
    }
    let read = if fast { ReadScope::Fast } else { ReadScope::Full };

    let (notifications, notifications_read, counts_recorded, notifications_degraded) = if fast {
      let snapshot = prev.expect("fast は前回があるときだけです");
      (
        snapshot.notifications.clone(),
        snapshot.terminal_reads.notifications.clone(),
        snapshot.terminal_reads.notification_counts.clone(),
        false,
      )
    } else {
      let (notifications, awaiting_merge_at, read_in_terminal, recorded, degraded) = notifications_phase;
      for goal in &mut goals {
        goal.awaiting_merge_at = super::resolve_awaiting_merge_at(
          goal,
          awaiting_merge_at.get(&goal.goal_id).copied(),
          &tasks_phase.tasks,
          prev,
          tasks_read_at,
        );
      }
      (notifications, read_in_terminal, recorded, degraded)
    };
    if tasks_phase.skipped {
      // currentStep は省きの外：この周期に保存場所から読んだ run の値で埋める。
      for task in tasks_phase.tasks.iter_mut().filter(|task| task.status == TaskStatus::Running) {
        if let Some(run) =
          runs.iter().find(|run| Some(run.run_slug.as_str()) == task.run_slug.as_ref().map(|slug| slug.as_str()))
        {
          task.current_step = run.current_step.clone();
        }
      }
    }

    // goal.json の鍵の記録（全部読みで、通知が縮退しなかったときだけ）。
    // 落ち着く前の goal.json は、読みの前後で中身（バイト列）が違えば記録しません。
    let prev_terminal = prev.map(|snapshot| &snapshot.terminal_reads);
    let goals_key = if fast {
      goals_before.clone().or_else(|| prev_terminal.and_then(|reads| reads.goals_key.clone()))
    } else if opts.use_keys && !notifications_degraded {
      let after = capture_goals(&self.cwd, opts.file_key, opts.key_settle);
      match (goals_before.clone(), after) {
        | (Some(before), Some(after)) if before.keys == after.keys && before.unsettled == after.unsettled => {
          let local: BTreeSet<&str> = after.keys.keys().map(String::as_str).collect();
          let answered: BTreeSet<&str> = goals.iter().map(|goal| goal.goal_id.as_str()).collect();
          if local != answered {
            tasks_phase.mismatch = true;
            None
          } else {
            Some(after)
          }
        },
        | _ => None,
      }
    } else {
      None
    };

    let terminal_reads = TerminalReads {
      questions: questions_read,
      notifications: notifications_read,
      notification_counts: counts_recorded,
      tasks_key: tasks_phase.key.clone(),
      goals_key,
    };
    let snapshot =
      ProjectSnapshot { goals, tasks: tasks_phase.tasks, inquiries, runs, notifications, proposals, terminal_reads };
    let keys_usable = opts.use_keys
      && !tasks_phase.mismatch
      && goals_before.is_some()
      && std::fs::symlink_metadata(self.cwd.join(".takt").join("tasks.yaml"))
        .is_ok_and(|metadata| metadata.file_type().is_file());
    Ok(ScopedRead {
      snapshot,
      read,
      upgraded,
      goals_upgraded,
      tasks_skipped: tasks_phase.skipped,
      content_skipped: tasks_phase.content_skipped && tasks_phase.skipped,
      forced_tasks,
      local_mismatch: tasks_phase.mismatch,
      keys_usable,
      tool_skipped: opts.budget.skipped(),
      workflows: std::mem::take(&mut self.workflows),
      workflow_progress: std::mem::take(&mut self.workflow_progress),
    })
  }
}
