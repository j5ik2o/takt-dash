import type { ReactElement } from "react";
import type { ActivityEvent, ActivityKind, DailySummary, DashboardState, GetActivityResponse } from "../proto/taktdash";
import {
  activityKindSlug,
  activitySummary,
  groupActivityEvents,
  hasActivityFilter,
  projectDisplayName,
  serverDisplayName,
  type ActivityFilter,
} from "../state/activity";
import { ACTIVITY_KIND } from "../state/proto-values";
import { formatClock } from "../state/format";

// 文書経路が渡す候補フォームの形。pid のチェックボックスは最大6件までで、
// 正式名の確認と全候補の選択は候補画面で行う。未指定なら従来の名前ベース。
export type ActivityProjectPicker = {
  options: Array<{ pid: string; label: string; checked: boolean }>;
  href: string | undefined;
  // 候補を開く送信ボタンの値。候補参照と適用済みの pid を載せ、フォームの
  // 現在のチェック（未適用分）と別々に候補 GET へ渡す。
  openParams?: string;
  saveFailed: boolean;
  // 選択が多い場合は値を列挙せず、選択集合への参照と件数で表す。
  selectionRef?: string;
  selectionCount?: number;
};

type ActivityContentProps = {
  state: DashboardState;
  response: GetActivityResponse;
  now: Date;
  filter?: ActivityFilter;
  projectPicker?: ActivityProjectPicker;
  // 控えから復元した応答は本文の位置に確定した要約を持つため、二重に要約しない。
  preSummarized?: boolean;
};

const kindLabel = (kind: ActivityKind): string => {
  switch (kind) {
    case ACTIVITY_KIND.GOAL_CREATED:
      return "ゴール登録";
    case ACTIVITY_KIND.RUN_STARTED:
      return "run の開始";
    case ACTIVITY_KIND.TASK_COMPLETED:
      return "タスク完了";
    case ACTIVITY_KIND.INQUIRY:
      return "問い合わせ";
    case ACTIVITY_KIND.AWAITING_MERGE:
      return "人のマージ待ち";
    case ACTIVITY_KIND.PAUSED:
      return "一時停止";
    case ACTIVITY_KIND.BLOCKED:
      return "blocked 通知";
    case ACTIVITY_KIND.CONNECTION_LOST:
      return "接続の切断";
    case ACTIVITY_KIND.CONNECTION_RESTORED:
      return "接続の復帰";
    case ACTIVITY_KIND.TASK_FAILED:
      return "タスクの失敗";
    case ACTIVITY_KIND.TASK_EXCEEDED:
      return "タスクの上限超過";
    case ACTIVITY_KIND.TASK_PR_FAILED:
      return "PR 失敗";
    case ACTIVITY_KIND.RUN_FAILED:
      return "run の失敗";
    case ACTIVITY_KIND.RUN_ABORTED:
      return "run の中断";
    case ACTIVITY_KIND.BACKEND_STARTED:
      return "backend の起動";
    default:
      return "その他";
  }
};

const kindState = (kind: ActivityKind): "live" | "warn" | "idle" => {
  switch (kind) {
    case ACTIVITY_KIND.RUN_STARTED:
    case ACTIVITY_KIND.TASK_COMPLETED:
    case ACTIVITY_KIND.CONNECTION_RESTORED:
      return "live";
    case ACTIVITY_KIND.INQUIRY:
    case ACTIVITY_KIND.AWAITING_MERGE:
    case ACTIVITY_KIND.BLOCKED:
    case ACTIVITY_KIND.CONNECTION_LOST:
    case ACTIVITY_KIND.TASK_FAILED:
    case ACTIVITY_KIND.TASK_EXCEEDED:
    case ACTIVITY_KIND.TASK_PR_FAILED:
    case ACTIVITY_KIND.RUN_FAILED:
    case ACTIVITY_KIND.RUN_ABORTED:
      return "warn";
    default:
      return "idle";
  }
};

const serverLabel = (serverNames: ReadonlyMap<string, string>, serverId: string): string =>
  serverId === "" ? "taktDash" : (serverNames.get(serverId) ?? serverId);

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

const JST_MS = 9 * 3600_000;
const jstParts = (date: Date) => {
  const jst = new Date(date.getTime() + JST_MS);
  return { year: jst.getUTCFullYear(), month: jst.getUTCMonth() + 1, day: jst.getUTCDate() };
};
const sameJstDay = (a: Date, b: Date): boolean => {
  const x = jstParts(a); const y = jstParts(b);
  return x.year === y.year && x.month === y.month && x.day === y.day;
};
const pad2 = (v: number): string => String(v).padStart(2, "0");
const dayHeading = (date: Date | undefined, now: Date): string => {
  if (date === undefined) return "日付不明";
  const d = jstParts(date); const n = jstParts(now);
  const year = d.year === n.year ? "" : `${d.year}年`;
  const today = sameJstDay(date, now) ? "（今日）" : "";
  return `${year}${d.month}月${d.day}日${today}`;
};
const dayKey = (date: Date | undefined): string => {
  if (date === undefined) return "unknown";
  const d = jstParts(date);
  return `${d.year}-${d.month}-${d.day}`;
};

const distinctInOrder = (values: readonly string[]): string[] => [...new Set(values)];

export function ActivityContent({ state, response, now, filter, projectPicker, preSummarized = false }: ActivityContentProps): ReactElement {
  const serverNames = new Map(state.servers.map((server) => [server.serverId, server.name]));
  const events = toNewestFirst(response.events);
  const allGroups = groupActivityEvents(events);
  const groups = allGroups.filter((group) => {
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
  const dailySummaries = toNewestDayFirst(response.dailySummaries);
  const filtered = hasActivityFilter(filter);

  const kindOptions: Array<{ slug: string; label: string }> = (() => {
    const options: Array<{ slug: string; label: string }> = [];
    const seen = new Set<string>();
    const push = (slug: string, label: string) => {
      if (!seen.has(slug)) {
        seen.add(slug);
        options.push({ slug, label });
      }
    };
    for (const event of events) {
      push(activityKindSlug(event.kind), kindLabel(event.kind));
    }
    for (const slug of filter?.kind ?? []) {
      push(slug, slug === "other" ? "その他" : slug);
    }
    return options;
  })();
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

      <p className="note">最新の取得 {response.events.length} 件のうち {displayedCount} 件を表示</p>

      <form method="get" action="/activity" className="activity-filter" autoComplete="off">
        <fieldset>
          <legend>種類</legend>
          {kindOptions.map((option) => {
            const checked = filter?.kind?.includes(option.slug) ?? false;
            return (
              <label key={option.slug}>
                <input
                  key={`${option.slug}-${checked ? "on" : "off"}`}
                  type="checkbox"
                  name="kind"
                  value={option.slug}
                  defaultChecked={checked}
                />
                {option.label}
              </label>
            );
          })}
        </fieldset>
        <fieldset>
          <legend>プロジェクト</legend>
          {projectPicker !== undefined ? (
            <>
              {projectPicker.selectionRef !== undefined ? (
                <>
                  <input type="hidden" name="sel" value={projectPicker.selectionRef} />
                  <p className="note">{projectPicker.selectionCount ?? 0} 件のプロジェクトを選択しています</p>
                </>
              ) : null}
              {projectPicker.options.map((option) => (
                <label key={option.pid}>
                  <input
                    key={`${option.pid}-${option.checked ? "on" : "off"}`}
                    type="checkbox"
                    name="pid"
                    value={option.pid}
                    defaultChecked={option.checked}
                  />
                  {option.label}
                </label>
              ))}
              {projectPicker.href !== undefined ? (
                <>
                  <button
                    type="submit"
                    formAction="/activity/projects"
                    name="applied"
                    value={projectPicker.openParams ?? ""}
                  >
                    全プロジェクトを選ぶ
                  </button>
                  <a href={projectPicker.href} hidden>
                    全プロジェクトを選ぶ
                  </a>
                </>
              ) : (
                <button type="button" disabled>
                  全プロジェクトを選ぶ
                </button>
              )}
              {projectPicker.saveFailed ? <p className="note">候補を保存できません</p> : null}
            </>
          ) : (
            projectOptions.map((project) => {
              const checked = filter?.project?.includes(project) ?? false;
              return (
                <label key={project}>
                  <input
                    key={`${project}-${checked ? "on" : "off"}`}
                    type="checkbox"
                    name="project"
                    value={project}
                    defaultChecked={checked}
                  />
                  {project}
                </label>
              );
            })
          )}
        </fieldset>
        <fieldset>
          <legend>サーバー</legend>
          {serverOptions.map((serverId) => {
            const checked = filter?.server?.includes(serverId) ?? false;
            return (
              <label key={serverId}>
                <input
                  key={`${serverId}-${checked ? "on" : "off"}`}
                  type="checkbox"
                  name="server"
                  value={serverId}
                  defaultChecked={checked}
                />
                {serverLabel(serverNames, serverId)}
              </label>
            );
          })}
        </fieldset>
        <button type="submit">適用</button>
        <a href="/activity">すべて解除</a>
      </form>

      <section aria-label="出来事の一覧">
        {groups.length === 0 ? (
          filtered && response.events.length > 0 ? (
            <p className="note">条件に合う出来事はありません。</p>
          ) : (
            <p className="note">出来事はありません。</p>
          )
        ) : (
          (() => {
            type G = (typeof groups)[number];
            const dayGroups: Array<{ key: string; heading: string; items: G[]; count: number }> = [];
            for (const group of groups) {
              const key = dayKey(group.newest.occurredAt);
              const last = dayGroups.at(-1);
              if (last !== undefined && last.key === key) {
                last.items.push(group);
                last.count += group.count;
              } else {
                dayGroups.push({ key, heading: dayHeading(group.newest.occurredAt, now), items: [group], count: group.count });
              }
            }
            return dayGroups.map((dayGroup) => (
              <div className="events-day" key={dayGroup.key}>
                <h2 className="day-head">{dayGroup.heading}</h2>
                <p className="day-count">表示 {dayGroup.count} 件</p>
                <ul className="events">
                  {dayGroup.items.map((group, index) => {
                    const newest = group.newest;
                    const single = group.count === 1;
                    const rowState = kindState(newest.kind);
                    const attention = rowState === "warn";
                    const clockOf = (event: ActivityEvent): string =>
                      event.occurredAt ? formatClock(event.occurredAt) : "—";
                    let timeText: string;
                    if (single) {
                      timeText = clockOf(newest);
                    } else if (newest.occurredAt === undefined) {
                      timeText = "— 〜 —";
                    } else if (group.oldest.occurredAt === undefined) {
                      timeText = `— 〜 ${clockOf(newest)}`;
                    } else if (sameJstDay(group.oldest.occurredAt, newest.occurredAt)) {
                      timeText = `${clockOf(group.oldest)} 〜 ${clockOf(newest)}`;
                    } else {
                      const from = jstParts(group.oldest.occurredAt);
                      const to = jstParts(newest.occurredAt);
                      const datePart =
                        from.year === to.year
                          ? `${pad2(from.month)}-${pad2(from.day)}`
                          : `${from.year}-${pad2(from.month)}-${pad2(from.day)}`;
                      timeText = `${datePart} ${clockOf(group.oldest)} 〜 ${clockOf(newest)}`;
                    }
                    return (
                      <li className={`ev ${attention ? "warn" : ""}`} key={`${newest.serverId}-${index}`}>
                        <time dateTime={newest.occurredAt ? newest.occurredAt.toISOString() : undefined}>{timeText}</time>
                        <b className={`kl ${rowState}`}>
                          {single ? kindLabel(newest.kind) : `${kindLabel(newest.kind)}（${group.count}件）`}
                        </b>
                        <div className="msg">
                          {newest.project ? <b>{projectDisplayName(newest.project)}：</b> : null}
                          {preSummarized ? newest.body : activitySummary(newest.body, newest.kind)}
                        </div>
                        {newest.kind === ACTIVITY_KIND.INQUIRY ? (
                          <a className="act" href="/decisions">
                            判断待ち一覧を見る
                          </a>
                        ) : null}
                        <small className="sv">
                          {serverDisplayName(newest.serverId, serverLabel(serverNames, newest.serverId))}
                        </small>
                      </li>
                    );
                  })}
                </ul>
              </div>
            ));
          })()
        )}
      </section>

      <h2 className="sec">全体の集計</h2>

      <section aria-labelledby="h-daily">
        <h2 className="sec" id="h-daily">
          日ごとの出来事
        </h2>
        {dailySummaries.every((day) => day.total === 0) ? (
          <p className="note">この 7 日間の出来事はまだありません。</p>
        ) : (
          <ul className="daily">
            {dailySummaries.map((day) => (
              <li key={day.date} className={day.attention > 0 ? "warn" : ""}>
                <span className="day">{day.date}</span>
                <span className="total">{day.total}件</span>
                {day.attention > 0 ? <span className="attention">うち要対応 {day.attention}件</span> : null}
              </li>
            ))}
          </ul>
        )}
      </section>

      <section aria-labelledby="h-today">
        <h2 className="sec" id="h-today">
          今日の出来事（サーバー別）
        </h2>
        {response.todayCountsByServer.length === 0 ? (
          <p className="note">今日の出来事はまだありません。</p>
        ) : (
          <ul className="counts">
            {response.todayCountsByServer.map((count) => (
              <li key={count.serverId}>
                <span>{serverNames.get(count.serverId) ?? count.serverId}</span>
                <b>{count.count}件</b>
              </li>
            ))}
          </ul>
        )}
      </section>
    </main>
  );
}
