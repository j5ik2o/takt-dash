// アクティビティの表示控えの保存形式と復元（#79）。
//
// 活動の控えは本文そのものを持たず、行の再絞り込みと再表示に十分な表示値
// （確定した要約・種類・所属・日時）と集計の数値だけを持つ。概要の控えは
// 判断の原文・選択肢・ゴール詳細を残さない。形式を検証できない控えは使わない。
import type { ActivityKind, DashboardState, GetActivityResponse } from "../proto/taktdash";
import { activitySummary } from "./activity";
import { ActivityViewsError } from "./activity-views-store";

export type StoredActivity = { response: GetActivityResponse; readAt: string };
export type StoredOverview = { state: DashboardState; readAt: string };

export const COPY_FORMAT = 2;

export const copyRef = (purpose: string, scope: string): string => `copy:${purpose}:${scope}`;

type StoredActivityRow = {
  occurredAt?: string;
  kind: ActivityKind;
  project?: string;
  serverId: string;
  summary: string;
};
type StoredActivityPayload = {
  format: number;
  readAt: string;
  events: StoredActivityRow[];
  dailySummaries: { date: string; total: number; attention: number }[];
  todayCountsByServer: { serverId: string; count: number }[];
};

export function activityCopyPayload(copy: StoredActivity): string {
  const payload: StoredActivityPayload = {
    format: COPY_FORMAT,
    readAt: copy.readAt,
    events: copy.response.events.map((event) => ({
      occurredAt: event.occurredAt === undefined ? undefined : event.occurredAt.toISOString(),
      kind: event.kind,
      project: event.project,
      serverId: event.serverId,
      summary: activitySummary(event.body, event.kind),
    })),
    dailySummaries: copy.response.dailySummaries.map((day) => ({
      date: day.date,
      total: day.total,
      attention: day.attention,
    })),
    todayCountsByServer: copy.response.todayCountsByServer.map((count) => ({
      serverId: count.serverId,
      count: count.count,
    })),
  };
  return JSON.stringify(payload);
}

export function overviewCopyPayload(copy: StoredOverview): string {
  return JSON.stringify({
    format: COPY_FORMAT,
    readAt: copy.readAt,
    state: {
      ...copy.state,
      goals: [],
      pendingDecisions: copy.state.pendingDecisions.map((decision) => ({
        ...decision,
        body: "",
        options: [],
      })),
    },
  });
}

/** 保存した活動控えを応答の形へ戻す。本文の位置には確定した要約を置く。 */
export function reviveActivity(payload: StoredActivityPayload): StoredActivity {
  if (payload.format !== COPY_FORMAT) {
    throw new ActivityViewsError("activity copy format is not verified");
  }
  const response: GetActivityResponse = {
    state: undefined,
    events: payload.events.map((event) => ({
      occurredAt: event.occurredAt === undefined ? undefined : new Date(event.occurredAt),
      kind: event.kind,
      project: event.project,
      serverId: event.serverId,
      body: event.summary,
    })),
    dailySummaries: payload.dailySummaries,
    todayCountsByServer: payload.todayCountsByServer,
  };
  return { readAt: payload.readAt, response };
}

export function reviveOverview(copy: StoredOverview): StoredOverview {
  return {
    readAt: copy.readAt,
    state: {
      ...copy.state,
      readAt: copy.state.readAt === undefined ? undefined : new Date(copy.state.readAt),
    },
  };
}

/** 概要控えの保存形式を検証してから復元する。 */
export function reviveOverviewPayload(payload: string): StoredOverview {
  const parsed = JSON.parse(payload) as { format?: number; readAt: string; state: DashboardState };
  if (parsed.format !== COPY_FORMAT) {
    throw new ActivityViewsError("activity overview copy format is not verified");
  }
  return reviveOverview({ readAt: parsed.readAt, state: parsed.state });
}

/** 活動控えの保存形式を検証してから復元する。 */
export function reviveActivityPayload(payload: string): StoredActivity {
  return reviveActivity(JSON.parse(payload) as StoredActivityPayload);
}
