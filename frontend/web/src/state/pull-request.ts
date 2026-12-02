// プルリクエスト状態の寛容デコード、一貫した表示ラベル（issue #498）、
// およびマージ可能 PR 滞留の復元・ビュー変換（issue #135）。
import type {
  PullRequest as ProtoPullRequest,
  PullRequestState,
  StaleMergeablePullRequest as ProtoStaleMergeablePullRequest,
} from "../proto/taktdash";
import {
  toGoalId,
  toProjectName,
  toPullRequestNumber,
  toServerId,
  type GoalId,
  type ProjectName,
  type PullRequestNumber,
  type ServerId,
} from "./domain-primitives";
import { PULL_REQUEST_STATE } from "./proto-values";
import { toDate } from "./restore-detail";

/** 旧 backend（thresholds.mergeable_pr_stale_minutes 未送出）との後方互換専用フォールバック（分）。 */
export const LEGACY_DEFAULT_MERGEABLE_PR_STALE_MINUTES = 30;

export type DashboardPullRequest = Omit<ProtoPullRequest, "number"> & {
  number: PullRequestNumber;
};

export type DashboardStaleMergeablePr = Omit<
  ProtoStaleMergeablePullRequest,
  "serverId" | "project" | "number" | "goalId"
> & {
  serverId: ServerId;
  project: ProjectName;
  number: PullRequestNumber;
  goalId: GoalId | undefined;
};

export type StaleMergeablePrInput = Omit<ProtoStaleMergeablePullRequest, "goalId"> & {
  goalId?: string | undefined;
};

export type StaleMergeablePrView = StaleMergeablePrInput & {
  staleMinutes: number;
};

const WIRE_NAME_TO_STATE: Record<string, PullRequestState> = {
  PULL_REQUEST_STATE_UNSPECIFIED: PULL_REQUEST_STATE.UNSPECIFIED,
  PULL_REQUEST_STATE_OPEN: PULL_REQUEST_STATE.OPEN,
  PULL_REQUEST_STATE_CLOSED: PULL_REQUEST_STATE.CLOSED,
  PULL_REQUEST_STATE_MERGED: PULL_REQUEST_STATE.MERGED,
};

const recordOf = (value: unknown): Record<string, unknown> =>
  value !== null && typeof value === "object" ? (value as Record<string, unknown>) : {};

/**
 * wire 上の PullRequest.state を寛容に復号する。
 * 既知の数値・名称だけを受理し、欠落・null・UNSPECIFIED・未知の数値／名称・不正型は
 * すべて PULL_REQUEST_STATE.UNSPECIFIED (0) へ安全に畳み込む。
 */
export function pullRequestStateFromWire(value: unknown): PullRequestState {
  if (
    value === PULL_REQUEST_STATE.OPEN ||
    value === PULL_REQUEST_STATE.CLOSED ||
    value === PULL_REQUEST_STATE.MERGED
  ) {
    return value;
  }
  if (typeof value === "string" && Object.hasOwn(WIRE_NAME_TO_STATE, value)) {
    return WIRE_NAME_TO_STATE[value];
  }
  return PULL_REQUEST_STATE.UNSPECIFIED;
}

/** 確認済み PR 状態の表示ラベル。未確認・未知値は undefined（表示省略）。 */
export function pullRequestStateLabel(state: number | undefined): string | undefined {
  switch (state) {
    case PULL_REQUEST_STATE.OPEN:
      return "オープン";
    case PULL_REQUEST_STATE.CLOSED:
      return "クローズ";
    case PULL_REQUEST_STATE.MERGED:
      return "マージ済み";
    default:
      return undefined;
  }
}

export function toPullRequest(raw: unknown): DashboardPullRequest | undefined {
  if (raw === undefined || raw === null || typeof raw !== "object") {
    return undefined;
  }
  const value = recordOf(raw);
  return {
    number: toPullRequestNumber(value.number),
    url: String(value.url ?? ""),
    state: pullRequestStateFromWire(value.state),
  };
}

export function toStaleMergeablePullRequest(raw: unknown): DashboardStaleMergeablePr {
  const value = recordOf(raw);
  const goalIdRaw = value.goalId;
  const goalId =
    goalIdRaw === undefined || goalIdRaw === null || goalIdRaw === "" ? undefined : toGoalId(goalIdRaw);
  return {
    serverId: toServerId(value.serverId),
    project: toProjectName(value.project),
    number: toPullRequestNumber(value.number),
    url: String(value.url ?? ""),
    title: String(value.title ?? ""),
    goalId,
    mergeableSince: toDate(value.mergeableSince),
  };
}

export function buildStaleMergeablePrViews(
  items: readonly StaleMergeablePrInput[] | undefined,
  now: Date,
): StaleMergeablePrView[] {
  if (items === undefined || items.length === 0) {
    return [];
  }
  return items
    .map((item) => {
      const staleMinutes = item.mergeableSince
        ? Math.max(0, (now.getTime() - item.mergeableSince.getTime()) / 60_000)
        : 0;
      return { ...item, staleMinutes };
    })
    .sort((a, b) => {
      const timeDiff = (a.mergeableSince?.getTime() ?? 0) - (b.mergeableSince?.getTime() ?? 0);
      if (timeDiff !== 0) {
        return timeDiff;
      }
      const projectDiff = a.project.localeCompare(b.project);
      return projectDiff !== 0 ? projectDiff : a.number - b.number;
    });
}
