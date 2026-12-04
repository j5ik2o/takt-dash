import type { ReactElement } from "react";
import type { DashboardState, Goal } from "../proto/taktdash";
import { projectAnchorId } from "../state/anchors";
import { goalIdentity, runningGoals, unassignedRunText } from "../state/running-goals";
import { goalBadge, goalSection, type GoalBadge, type GoalSection } from "../state/goal-badge";
import { goalDisplayName, goalListHeading, goalTaskProgress } from "../state/goal-summary";
import { RUN_STATUS } from "../state/proto-values";
import { pullRequestStateLabel } from "../state/pull-request";
import { readCountText, readCoverage } from "../state/read-coverage";
import { FAILED_TASK_KINDS_LABEL, projectKey, resolveThresholds, sortPendingDecisions, toRunView } from "../state/dashboard";

type ProjectsContentProps = {
  state: DashboardState;
  now: Date;
};

type GoalRowProps = { goal: Goal; badge: GoalBadge };

function GoalRow({ goal, badge }: GoalRowProps): ReactElement {
  const progress = goalTaskProgress(goal);
  const pullRequest = goal.pullRequest;
  return (
    <li>
      <h4 className="goal-head">{goalListHeading(goal)}</h4>
      <span className={`goal-badge ${badge.tone}`}>{badge.label}</span>
      {badge.kind === "paused" && goal.pausedReason !== undefined ? (
        <p className="goal-why">一時停止の理由: {goal.pausedReason}</p>
      ) : null}
      <details className="goal-full">
        <summary>このゴールの目的の全文を表示します。</summary>
        <p className="goal-text">{goalDisplayName(goal)}</p>
      </details>
      {progress.total === 0 ? (
        <p className="goal-progress">タスクはまだ登録されていません。</p>
      ) : (
        <p className="goal-progress">タスクは完了 {progress.completed} / 全体 {progress.total} です。</p>
      )}
      {progress.failed > 0 ? (
        <p className="goal-failed warn">{FAILED_TASK_KINDS_LABEL}のタスクが {progress.failed}件あります。</p>
      ) : null}
      {pullRequest !== undefined && pullRequest.url !== "" ? (() => {
        const stateLabel = pullRequestStateLabel(pullRequest.state);
        return (
          <p className="goal-pr">
            <a href={pullRequest.url}>プルリクエスト #{pullRequest.number} を開く</a>
            {stateLabel !== undefined ? `（${stateLabel}）` : null}
          </p>
        );
      })() : null}
    </li>
  );
}

// 区画ごとの折りたたみ。スタイルは globals.css の .goal-done（折りたたんだゴールの
// 区画）へそろえ、区画を区別するクラスを併記する。
function GoalFold({
  className,
  title,
  goals,
}: {
  className: string;
  title: string;
  goals: GoalRowProps[];
}): ReactElement | null {
  if (goals.length === 0) {
    return null;
  }
  return (
    <details className={className}>
      <summary>
        {title} {goals.length}件を表示します。
      </summary>
      <ul className="goals">
        {goals.map(({ goal, badge }) => (
          <GoalRow goal={goal} badge={badge} key={goal.goalId} />
        ))}
      </ul>
    </details>
  );
}

export function ProjectsContent({ state, now }: ProjectsContentProps): ReactElement {
  const serverById = new Map(state.servers.map((server) => [server.serverId, server]));
  const projectByKey = new Map(
    state.projects.map((project) => [projectKey(project.serverId, project.name), project]),
  );
  const thresholds = resolveThresholds(state.thresholds);
  const pending = sortPendingDecisions(state.pendingDecisions, now, {
    staleThresholdMinutes: thresholds.pendingDecisionStaleMinutes,
  });

  return (
    <main className="page">
      <header className="page-head">
        <div>
          <h1>プロジェクト</h1>
          <p>{state.projects.length}件のプロジェクトを集約しています。</p>
        </div>
      </header>
      <div className="cards">
        {state.projects.map((project) => {
          const runs = state.runs.filter((run) =>
            run.serverId === project.serverId && run.project === project.name && run.status === RUN_STATUS.RUNNING,
          );
          const activeGoals = runningGoals(runs);
          const sections: Record<GoalSection, GoalRowProps[]> = {
            inProgress: [], needs_attention: [], waiting: [], tasks_done: [], paused: [], completed: [], aborted: [], untouched: [],
          };
          for (const goal of state.goals) {
            if (goal.serverId === project.serverId && goal.project === project.name) {
              const badge = goalBadge(goal, activeGoals.includes(goalIdentity(goal)));
              sections[goalSection(badge.kind)].push({ goal, badge });
            }
          }
          const projectPending = pending.filter((decision) => decision.project === project.name);
          const coverage = readCoverage([project]);
          return (
            <article className="card" id={projectAnchorId(project.name)} key={project.name}>
              <div className="card-head">
                <h3>{project.name}</h3>
                <span className="about">{project.about}</span>
              </div>
              <p className="k">判断待ち {readCountText(projectPending.length, coverage)}</p>
              <div>

                <p className="k">走っている run{runs.length > 0 ? `（${readCountText(runs.length, coverage)}）` : ""}</p>
                <ul className="mini-runs">
                  {runs.map((run) => {
                    const view = toRunView(run, serverById, thresholds, now, undefined, projectByKey);
                    return (
                      <li key={run.runSlug}>
                        <span className="tn">{run.taskName}</span>
                        <span>{view.label}</span>
                        <a className="view mono" href={`/runs/${encodeURIComponent(run.runSlug)}`}>
                          {run.runSlug}
                        </a>
                      </li>
                    );
                  })}
                  {runs.length === 0 ? <li className="empty">{coverage === "unread" ? "まだ読めていないため、run の件数は不明です。" : "走っている run はありません。"}</li> : null}
                </ul>
              </div>
              <div>
                <p className="k">進行中のゴール{sections.inProgress.length > 0 ? `（${readCountText(sections.inProgress.length, coverage)}）` : ""}</p>
                <ul className="goals">
                  {sections.inProgress.map(({ goal, badge }) => (
                    <GoalRow goal={goal} badge={badge} key={goal.goalId} />
                  ))}
                  {sections.inProgress.length === 0 && activeGoals.unassigned === 0 ? (
                    <li className="empty">{coverage === "unread" ? "まだ読めていないため、ゴールの件数は不明です。" : "進行中のゴールはありません。"}</li>
                  ) : null}
                </ul>
                {activeGoals.unassigned > 0 ? <p>{unassignedRunText(activeGoals.unassigned)}</p> : null}
              </div>
              <GoalFold className="goal-done goal-attention" title="対応が必要なゴール" goals={sections.needs_attention} />
              <GoalFold className="goal-done goal-paused" title="一時停止中のゴール" goals={sections.paused} />
              <GoalFold className="goal-done goal-waiting" title="待機中のゴール" goals={sections.waiting} />
              <GoalFold className="goal-done goal-tasks-done" title="全タスクが完了した未完了のゴール" goals={sections.tasks_done} />
              <GoalFold className="goal-done" title="完了したゴール" goals={sections.completed} />
              <GoalFold className="goal-done goal-aborted" title="中止したゴール" goals={sections.aborted} />
              <GoalFold className="goal-done goal-untouched" title="未着手のゴール" goals={sections.untouched} />
            </article>
          );
        })}
      </div>
    </main>
  );
}
