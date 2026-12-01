import type { ReactElement } from "react";
import type { ActivityEvent, DailySummary, DashboardState, GetActivityResponse } from "../proto/taktdash";
import { activityKindSlug, groupActivityEvents, hasActivityFilter, type ActivityFilter } from "../state/activity";
import { formatClock } from "../state/format";
import {
  ActivityEventList,
  ActivityFilterForm,
  ActivitySummaries,
  activityKindLabel,
  type ActivityProjectPicker,
} from "./activity-content-sections";

export type { ActivityProjectPicker } from "./activity-content-sections";

type ActivityContentProps = {
  state: DashboardState;
  response: GetActivityResponse;
  now: Date;
  filter?: ActivityFilter;
  projectPicker?: ActivityProjectPicker;
  // 控えから復元した応答は本文の位置に確定した要約を持つため、二重に要約しない。
  preSummarized?: boolean;
};

// 日時のある出来事を新しい順に並べ、日時欠落は後ろに置く。同時刻同士と欠落同士は
// 応答内の順序を保つ。epoch（0ミリ秒）は有効な日時として扱い、欠落と区別する。
const toNewestFirst = (events: readonly ActivityEvent[]): ActivityEvent[] =>
  events
    .map((event, index) => ({ event, index }))
    .sort((a, b) => {
      const aTime = a.event.occurredAt;
      const bTime = b.event.occurredAt;
      if (aTime === undefined && bTime === undefined) {
        return a.index - b.index;
      }
      if (aTime === undefined) {
        return 1;
      }
      if (bTime === undefined) {
        return -1;
      }
      const diff = bTime.getTime() - aTime.getTime();
      return diff !== 0 ? diff : a.index - b.index;
    })
    .map(({ event }) => event);

const toNewestDayFirst = (days: readonly DailySummary[]): DailySummary[] =>
  [...days].sort((a, b) => b.date.localeCompare(a.date));

const distinctInOrder = (values: readonly string[]): string[] => [...new Set(values)];

// 種類の固定名は状態側の正本と同じ対応を使う。未知・未定義は「その他」にまとめる。
const kindOptionsOf = (events: readonly ActivityEvent[], filter?: ActivityFilter) => {
  const options: Array<{ slug: string; label: string }> = [];
  const seen = new Set<string>();
  const push = (slug: string, label: string) => {
    if (!seen.has(slug)) {
      seen.add(slug);
      options.push({ slug, label });
    }
  };
  for (const event of events) {
    push(activityKindSlug(event.kind), activityKindLabel(event.kind));
  }
  for (const slug of filter?.kind ?? []) {
    push(slug, slug === "other" ? "その他" : slug);
  }
  return options;
};

export function ActivityContent({
  state,
  response,
  now,
  filter,
  projectPicker,
  preSummarized = false,
}: ActivityContentProps): ReactElement {
  const serverNames = new Map(state.servers.map((server) => [server.serverId, server.name]));
  const events = toNewestFirst(response.events);
  const groups = groupActivityEvents(events).filter((group) => {
    const newest = group.newest;
    if (filter?.kind !== undefined && !filter.kind.includes(activityKindSlug(newest.kind))) {
      return false;
    }
    if (filter?.project !== undefined && (newest.project === undefined || !filter.project.includes(newest.project))) {
      return false;
    }
    if (filter?.server !== undefined && !filter.server.includes(newest.serverId)) {
      return false;
    }
    return true;
  });
  const displayedCount = groups.reduce((sum, group) => sum + group.count, 0);
  const projectOptions = distinctInOrder([
    ...events.map((event) => event.project).filter((project): project is string => project !== undefined),
    ...(filter?.project ?? []),
  ]);
  const serverOptions = distinctInOrder([...events.map((event) => event.serverId), ...(filter?.server ?? [])]);
  return (
    <main className="page">
      <header className="page-head">
        <div>
          <h1>アクティビティ</h1>
          <p>全サーバーで起きた出来事を、新しいものから並べています。最終更新は {formatClock(now)} です。</p>
        </div>
      </header>
      <p className="note">
        最新の取得 {response.events.length} 件のうち {displayedCount} 件を表示
      </p>
      <ActivityFilterForm
        kindOptions={kindOptionsOf(events, filter)}
        projectOptions={projectOptions}
        serverOptions={serverOptions}
        serverNames={serverNames}
        filter={filter}
        projectPicker={projectPicker}
      />
      <section aria-label="出来事の一覧">
        <ActivityEventList
          groups={groups}
          now={now}
          serverNames={serverNames}
          preSummarized={preSummarized}
          filtered={hasActivityFilter(filter)}
          eventCount={response.events.length}
        />
      </section>
      <ActivitySummaries
        dailySummaries={toNewestDayFirst(response.dailySummaries)}
        todayCountsByServer={response.todayCountsByServer}
        serverNames={serverNames}
      />
    </main>
  );
}
