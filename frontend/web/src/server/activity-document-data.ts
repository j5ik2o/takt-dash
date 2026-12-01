// アクティビティ一覧の文書が必要とする読み取りをまとめる（#79）。
//
// 概要と活動を独立に読み、片側だけ失敗したときは同じ区画の検証済み控えで補う。
// 秘密の本文や候補はここでは作らず、表示に要る値だけを返す。
import {
  BackendUnavailableError,
  backendUnavailableSituation,
  getBackendClient,
} from "@/src/grpc/client";
import { DashboardState, type GetActivityResponse } from "@/src/proto/taktdash";
import {
  saveActivityCopy,
  saveOverviewCopy,
  readActivityCopy,
  readOverviewCopy,
  type CandidateSnapshot,
  type StoredOverview,
} from "@/src/state/activity-views";
import {
  projectDisplayName,
  projectPid,
  serverDisplayName,
} from "@/src/state/activity";
import { resolveThresholds } from "@/src/state/dashboard";

export const EMPTY_STATE = DashboardState.create({ thresholds: resolveThresholds(undefined) });

type FetchOutcome<T> = { ok: true; value: T } | { ok: false; error: BackendUnavailableError };

const asUnavailable = (error: unknown): BackendUnavailableError =>
  error instanceof BackendUnavailableError
    ? error
    : new BackendUnavailableError(error, "server", "", "unreachable");

const attempt = async <T>(run: () => Promise<T>): Promise<FetchOutcome<T>> => {
  try {
    return { ok: true, value: await run() };
  } catch (error) {
    return { ok: false, error: asUnavailable(error) };
  }
};

export type LoadedActivity = {
  state: DashboardState;
  snapshotLoaded: boolean;
  overviewCopy: StoredOverview | undefined;
  response: GetActivityResponse | undefined;
  readAt: Date;
  activityFresh: boolean;
  overviewOk: boolean;
  activityOk: boolean;
  bothFresh: boolean;
  failure: BackendUnavailableError | undefined;
  situation: ReturnType<typeof backendUnavailableSituation> | undefined;
};

/** 概要と活動を読み、失敗した側だけ同じ区画の検証済み控えで補う。 */
export async function loadActivityInputs(scope: string, now: Date): Promise<LoadedActivity> {
  const [overviewOutcome, activityOutcome] = await Promise.all([
    attempt(() => getBackendClient().getOverview()),
    attempt(() => getBackendClient().getActivity()),
  ]);
  const overviewCopy = overviewOutcome.ok ? undefined : readOverviewCopy(scope);
  const state = overviewOutcome.ok ? overviewOutcome.value : (overviewCopy?.state ?? EMPTY_STATE);
  const activityCopy = activityOutcome.ok ? undefined : readActivityCopy(scope);
  const response = activityOutcome.ok ? activityOutcome.value : activityCopy?.response;
  const readAt = activityCopy === undefined ? now : new Date(activityCopy.readAt);
  let failure: BackendUnavailableError | undefined;
  if (!overviewOutcome.ok) {
    failure = overviewOutcome.error;
  } else if (!activityOutcome.ok) {
    failure = activityOutcome.error;
  }
  return {
    state,
    snapshotLoaded: overviewOutcome.ok || overviewCopy !== undefined,
    overviewCopy,
    response,
    readAt,
    activityFresh: activityOutcome.ok,
    overviewOk: overviewOutcome.ok,
    activityOk: activityOutcome.ok,
    bothFresh: overviewOutcome.ok && activityOutcome.ok,
    failure,
    situation: failure === undefined ? undefined : backendUnavailableSituation(failure),
  };
}

/** 片側だけ成功した控えを保存する。両成功の一括確定は候補を作った後に行う。 */
export function savePartialCopies(scope: string, loaded: LoadedActivity, now: Date): void {
  if (loaded.bothFresh) {
    return;
  }
  if (loaded.overviewOk) {
    try {
      saveOverviewCopy(scope, { state: loaded.state, readAt: now.toISOString() });
    } catch {
      // 控えの保存に失敗しても、今回の表示は続ける。
    }
  }
  if (loaded.activityOk && loaded.response !== undefined) {
    try {
      saveActivityCopy(scope, { response: loaded.response, readAt: now.toISOString() });
    } catch {
      // 控えの保存に失敗しても、今回の表示は続ける。
    }
  }
}

/** 候補スナップショットを出来事から作る。pid の衝突は呼び出し側へ失敗として返す。 */
export function buildSnapshot(
  response: GetActivityResponse,
  serverNames: ReadonlyMap<string, string>,
): CandidateSnapshot {
  const projects: CandidateSnapshot["projects"] = [];
  const byPid = new Map<string, string>();
  for (const event of response.events) {
    if (event.project === undefined) {
      continue;
    }
    const pid = projectPid(event.project);
    const known = byPid.get(pid);
    if (known === undefined) {
      byPid.set(pid, event.project);
      projects.push({ pid, name: event.project, short: projectDisplayName(event.project) });
    } else if (known !== event.project) {
      throw new Error("project pid collision");
    }
  }
  const servers: CandidateSnapshot["servers"] = [];
  const seenServers = new Set<string>();
  for (const event of response.events) {
    if (seenServers.has(event.serverId)) {
      continue;
    }
    seenServers.add(event.serverId);
    const name = event.serverId === "" ? "taktDash" : (serverNames.get(event.serverId) ?? event.serverId);
    servers.push({ id: event.serverId, name, short: serverDisplayName(event.serverId, name) });
  }
  return { projects, servers };
}
