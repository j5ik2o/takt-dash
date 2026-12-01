import type { Project } from "../proto/taktdash";
import { toRunCount, toRunLimit, type RunCount, type RunLimit } from "./domain-primitives";
import type { ProjectLike } from "./project-like";
import { RUN_STATUS } from "./proto-values";
import { projectKey, type RunView } from "./run-view";

// 概要のプロジェクト行。プロジェクト自身の同時実行上限と、そのプロジェクトで
// 実行中の run の件数を対比できる形にする。上限が不明なプロジェクトは
// `concurrency` を undefined にし、0 件として表示・合計しない。
export type OverviewProjectView = Omit<Project, "concurrency"> & {
  concurrency: RunLimit | undefined;
  runningRuns: RunCount;
};

export type OverviewProjectInput = ProjectLike;

const knownConcurrency = (project: OverviewProjectInput): RunLimit | undefined =>
  project.concurrency === undefined || project.concurrencyUnknown === true
    ? undefined
    : toRunLimit(project.concurrency);

export function summarizeOverviewProjects(
  projects: readonly OverviewProjectInput[],
  runs: readonly RunView[],
) {
  const registeredRunningRuns = runs.filter(
    ({ server, run }) => server !== undefined && run.status === RUN_STATUS.RUNNING,
  );
  const limits = projects.map(knownConcurrency);
  // 1 件でも上限不明を含む（混在・全件不明の双方）ときは、既知分だけの部分合計を
  // 分母にせず、合計を不明にする。対象が 0 件のときだけ 0 を返す。
  const runLimit =
    projects.length === 0
      ? toRunLimit(0)
      : limits.some((limit) => limit === undefined)
        ? undefined
        : toRunLimit(limits.reduce((total, limit) => total + (limit ?? 0), 0));
  return {
    runningRuns: registeredRunningRuns.length,
    projects: projects.map((project, index): OverviewProjectView => ({
      ...project,
      concurrency: limits[index],
      runningRuns: toRunCount(
        registeredRunningRuns.filter(
          ({ run }) => projectKey(run.serverId, run.project) === projectKey(project.serverId, project.name),
        ).length,
      ),
    })),
    runLimit,
    completedTasks24h: projects.reduce((total, project) => total + project.completedTasks24h, 0),
  };
}
