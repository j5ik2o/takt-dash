// ゴール・実行状態・タスク状態のラベルと仕上げタスク判定。
import type { ExecutionStatus, Goal, GoalStatus, PendingDecision, TaskStatus } from "../proto/taktdash";
import { EXECUTION_STATUS, GOAL_STATUS, PENDING_DECISION_TYPE, TASK_STATUS } from "./proto-values";

export const goalStatusLabel = (status: GoalStatus): string => {
  switch (status) {
    case GOAL_STATUS.CREATED:
      return "作成済み";
    case GOAL_STATUS.AWAITING_MERGE:
      return "人のマージ待ち";
    case GOAL_STATUS.COMPLETED:
      return "完了";
    default:
      return "不明";
  }
};

export const executionStatusLabel = (status: ExecutionStatus): string => {
  switch (status) {
    case EXECUTION_STATUS.ACTIVE:
      return "稼働中";
    case EXECUTION_STATUS.PAUSED:
      return "一時停止中";
    case EXECUTION_STATUS.ABORTED:
      return "中止";
    default:
      return "不明";
  }
};

export const taskStatusLabel = (status: TaskStatus): string => {
  switch (status) {
    case TASK_STATUS.PENDING:
      return "未着手";
    case TASK_STATUS.RUNNING:
      return "実行中";
    case TASK_STATUS.COMPLETED:
      return "完了";
    case TASK_STATUS.FAILED:
      return "失敗";
    case TASK_STATUS.EXCEEDED:
      return "上限超過";
    case TASK_STATUS.PR_FAILED:
      return "PR 失敗";
    default:
      return "不明";
  }
};

export function isHumanMergeWaiting(goal: Goal): boolean {
  if (goal.status !== GOAL_STATUS.AWAITING_MERGE) {
    return false;
  }
  return goal.mergeTaskLast !== TASK_STATUS.PENDING && goal.mergeTaskLast !== TASK_STATUS.RUNNING;
}

const mergeTaskFailureNoteForLast = (mergeTaskLast: TaskStatus | undefined): string | undefined => {
  switch (mergeTaskLast) {
    case TASK_STATUS.FAILED:
      return "仕上げタスクが失敗しました。";
    case TASK_STATUS.EXCEEDED:
      return "仕上げタスクが上限超過で止まりました。";
    case TASK_STATUS.PR_FAILED:
      return "仕上げタスクのプルリクエスト作成が失敗しました。";
    default:
      return undefined;
  }
};

export function mergeTaskFailureNote(goal: Goal): string | undefined {
  if (goal.status !== GOAL_STATUS.AWAITING_MERGE) {
    return undefined;
  }
  return mergeTaskFailureNoteForLast(goal.mergeTaskLast);
}

export function pendingDecisionMergeFailureNote(decision: PendingDecision): string | undefined {
  if (decision.type !== PENDING_DECISION_TYPE.AWAITING_MERGE) {
    return undefined;
  }
  return mergeTaskFailureNoteForLast(decision.mergeTaskLast);
}
