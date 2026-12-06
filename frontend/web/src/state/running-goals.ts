import type { Goal } from "../proto/taktdash";
import { toGoalId, toProjectName, toServerId } from "./domain-primitives";
import { RUN_STATUS } from "./proto-values";
import type { DashboardGoal } from "./restore-state";
import type { RunInput } from "./run-view";

type GoalIdentity = Pick<DashboardGoal, "serverId" | "project" | "goalId">;

export function goalIdentity(goal: Pick<Goal, keyof GoalIdentity>): GoalIdentity {
  return { serverId: toServerId(goal.serverId), project: toProjectName(goal.project), goalId: toGoalId(goal.goalId) };
}

// 各識別子の検証で制御文字は除外済み。
function key(goal: GoalIdentity): string {
  return [goal.serverId, goal.project, goal.goalId].join("\u0000");
}

export function runningGoals(runs: readonly RunInput[]) {
  const keys = new Set<string>();
  let unassigned = 0;
  for (const run of runs) {
    if (run.status !== RUN_STATUS.RUNNING) continue;
    if (run.goalId === undefined || run.goalId === "") {
      unassigned++;
    } else {
      keys.add(key(goalIdentity({ serverId: run.serverId, project: run.project, goalId: run.goalId })));
    }
  }
  return { includes: (goal: GoalIdentity) => keys.has(key(goal)), unassigned };
}

export function unassignedRunText(count: number): string {
  return `所属ゴールを確認できていない実行中の run が ${count} 件あります。`;
}
