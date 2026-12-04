import type { Goal } from "../proto/taktdash";
import type { RunInput } from "./run-view";
import { goalTaskProgress } from "./goal-summary";
import { EXECUTION_STATUS, GOAL_STATUS, RUN_STATUS } from "./proto-values";

export type GoalBadgeKind =
  | "needs_attention"
  | "waiting"
  | "tasks_done"
  | "running"
  | "untouched"
  | "awaiting_merge"
  | "paused"
  | "completed"
  | "aborted";
export type GoalBadgeTone = "live" | "warn" | "idle";

export type GoalBadge = {
  kind: GoalBadgeKind;
  label: string;
  tone: GoalBadgeTone;
};

type GoalState = Pick<Goal, "status" | "executionStatus" | "taskCounts">;
export type GoalSection = "inProgress" | "needs_attention" | "waiting" | "tasks_done" | "paused" | "untouched" | "completed" | "aborted";

export function hasRunningGoalRun(goal: Pick<Goal, "serverId" | "project" | "goalId">, runs: readonly RunInput[]): boolean {
  return goal.goalId !== "" && runs.some((run) =>
    run.status === RUN_STATUS.RUNNING && run.serverId === goal.serverId &&
    run.project === goal.project && run.goalId === goal.goalId,
  );
}

export function goalSection(kind: GoalBadgeKind): GoalSection {
  switch (kind) {
    case "running":
      return "inProgress";
    case "awaiting_merge":
      return "waiting";
    default:
      return kind;
  }
}

export function goalBadge(goal: GoalState, hasRunningRun: boolean): GoalBadge {
  if (goal.executionStatus === EXECUTION_STATUS.ABORTED) {
    return { kind: "aborted", label: "中止", tone: "warn" };
  }
  if (goal.status === GOAL_STATUS.COMPLETED) {
    return { kind: "completed", label: "完了", tone: "idle" };
  }
  if (goal.executionStatus === EXECUTION_STATUS.PAUSED) {
    return { kind: "paused", label: "一時停止", tone: "idle" };
  }
  if (hasRunningRun) {
    return { kind: "running", label: "実行中", tone: "live" };
  }
  if (goal.status === GOAL_STATUS.AWAITING_MERGE) {
    return { kind: "awaiting_merge", label: "マージ待ち", tone: "warn" };
  }
  const progress = goalTaskProgress(goal);
  if (progress.total === 0) {
    return { kind: "untouched", label: "未着手", tone: "idle" };
  }
  if (progress.completed === progress.total) {
    return { kind: "tasks_done", label: "全タスク完了", tone: "idle" };
  }
  if (progress.failed > 0 && progress.completed + progress.failed === progress.total) {
    return { kind: "needs_attention", label: "要対応", tone: "warn" };
  }
  return { kind: "waiting", label: "実行中の run は未確認", tone: "idle" };
}

// 詳細の応答には run 一覧がない。タスクの保存状態から現在の実行を推定しない。
export function goalStateSentence(goal: GoalState, hasRunningRun = false): string {
  const running = goal.taskCounts?.running ?? 0;
  switch (goalBadge(goal, hasRunningRun).kind) {
    case "aborted":
      return "ゴールは中止されました。";
    case "completed":
      return running > 0
        ? `ゴールは完了しています。実行中のタスクが ${running} 件残っています。`
        : "ゴールは完了しています。";
    case "paused":
      return goal.status === GOAL_STATUS.AWAITING_MERGE
        ? "ゴールは人のマージ待ちで、実行は一時停止しています。"
        : "ゴールは作成済みで、実行は一時停止しています。";
    case "running":
      return "このゴールの run が実行中です。";
    case "awaiting_merge":
      return "ゴールは人のマージ待ちです。";
    case "untouched":
      return "ゴールは作成済みで、タスクはまだ登録されていません。";
    case "needs_attention":
      return "成功していないタスクが残っており、対応が必要です。";
    case "tasks_done":
      return "登録されたタスクはすべて完了しています。ゴールは未完了です。";
    case "waiting":
      return running > 0 ? `実行中として記録されたタスクが ${running} 件あります。` : "ゴールは未完了です。";
  }
}
