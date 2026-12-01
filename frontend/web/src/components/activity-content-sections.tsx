// アクティビティ一覧の表示部品（#79）。純粋な表示変換だけを持ち、
// 一覧の条件解決や控えの保存は文書経路の責務にする。
import type { ReactElement } from "react";
import type { ActivityEvent, ActivityKind, DailySummary, GetActivityResponse } from "../proto/taktdash";
import { activitySummary, projectDisplayName, serverDisplayName, type ActivityFilter } from "../state/activity";
import { ACTIVITY_KIND } from "../state/proto-values";
import { formatClock } from "../state/format";

export type ActivityProjectPicker = {
  options: Array<{ pid: string; label: string; checked: boolean }>;
  href: string | undefined;
  openParams?: string;
  saveFailed: boolean;
  selectionRef?: string;
  selectionCount?: number;
};

type KindOption = { slug: string; label: string };

export const activityKindLabel = (kind: ActivityKind): string => {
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

/** 種類の固定名。一覧の絞り込み候補と同じ対応を共有する。 */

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

const JST_MS = 9 * 3600_000;
const jstParts = (date: Date) => {
  const jst = new Date(date.getTime() + JST_MS);
  return { year: jst.getUTCFullYear(), month: jst.getUTCMonth() + 1, day: jst.getUTCDate() };
};
const sameJstDay = (a: Date, b: Date): boolean => {
  const x = jstParts(a);
  const y = jstParts(b);
  return x.year === y.year && x.month === y.month && x.day === y.day;
};
const pad2 = (v: number): string => String(v).padStart(2, "0");
const dayHeading = (date: Date | undefined, now: Date): string => {
  if (date === undefined) return "日付不明";
  const d = jstParts(date);
  const n = jstParts(now);
  const year = d.year === n.year ? "" : `${d.year}年`;
  const today = sameJstDay(date, now) ? "（今日）" : "";
  return `${year}${d.month}月${d.day}日${today}`;
};
const dayKey = (date: Date | undefined): string => {
  if (date === undefined) return "unknown";
  const d = jstParts(date);
  return `${d.year}-${d.month}-${d.day}`;
};

export type ActivityGroupView = {
  count: number;
  newest: ActivityEvent;
  oldest: ActivityEvent;
};

type DayGroup = { key: string; heading: string; items: ActivityGroupView[]; count: number };

const dayGroupsOf = (groups: readonly ActivityGroupView[], now: Date): DayGroup[] => {
  const dayGroups: DayGroup[] = [];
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
  return dayGroups;
};

function KindFieldset({ kindOptions, filter }: { kindOptions: KindOption[]; filter?: ActivityFilter }): ReactElement {
  return (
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
  );
}

function ProjectFieldset({
  projectOptions,
  projectPicker,
  filter,
}: {
  projectOptions: string[];
  projectPicker?: ActivityProjectPicker;
  filter?: ActivityFilter;
}): ReactElement {
  return (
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
  );
}

function ServerFieldset({
  serverOptions,
  serverNames,
  filter,
}: {
  serverOptions: string[];
  serverNames: ReadonlyMap<string, string>;
  filter?: ActivityFilter;
}): ReactElement {
  return (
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
  );
}

export function ActivityFilterForm({
  kindOptions,
  projectOptions,
  serverOptions,
  serverNames,
  filter,
  projectPicker,
}: {
  kindOptions: KindOption[];
  projectOptions: string[];
  serverOptions: string[];
  serverNames: ReadonlyMap<string, string>;
  filter?: ActivityFilter;
  projectPicker?: ActivityProjectPicker;
}): ReactElement {
  return (
    <form method="get" action="/activity" className="activity-filter" autoComplete="off">
      <KindFieldset kindOptions={kindOptions} filter={filter} />
      <ProjectFieldset projectOptions={projectOptions} projectPicker={projectPicker} filter={filter} />
      <ServerFieldset serverOptions={serverOptions} serverNames={serverNames} filter={filter} />
      <button type="submit">適用</button>
      <a href="/activity">すべて解除</a>
    </form>
  );
}

// 一覧の要約関数は状態側の正本をそのまま使う。ここでは参照だけを束ねる。
function ActivityRow({
  group,
  index,
  serverNames,
  preSummarized,
}: {
  group: ActivityGroupView;
  index: number;
  serverNames: ReadonlyMap<string, string>;
  preSummarized: boolean;
}): ReactElement {
  const newest = group.newest;
  const single = group.count === 1;
  const rowState = kindState(newest.kind);
  const attention = rowState === "warn";
  const clockOf = (event: ActivityEvent): string => (event.occurredAt ? formatClock(event.occurredAt) : "—");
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
        {single ? activityKindLabel(newest.kind) : `${activityKindLabel(newest.kind)}（${group.count}件）`}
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
      <small className="sv">{serverDisplayName(newest.serverId, serverLabel(serverNames, newest.serverId))}</small>
    </li>
  );
}

export function ActivityEventList({
  groups,
  now,
  serverNames,
  preSummarized,
  filtered,
  eventCount,
}: {
  groups: readonly ActivityGroupView[];
  now: Date;
  serverNames: ReadonlyMap<string, string>;
  preSummarized: boolean;
  filtered: boolean;
  eventCount: number;
}): ReactElement {
  if (groups.length === 0) {
    return (
      <p className="note">
        {filtered && eventCount > 0 ? "条件に合う出来事はありません。" : "出来事はありません。"}
      </p>
    );
  }
  return (
    <>
      {dayGroupsOf(groups, now).map((dayGroup) => (
        <div className="events-day" key={dayGroup.key}>
          <h2 className="day-head">{dayGroup.heading}</h2>
          <p className="day-count">表示 {dayGroup.count} 件</p>
          <ul className="events">
            {dayGroup.items.map((group, index) => (
              <ActivityRow
                key={`${group.newest.serverId}-${index}`}
                group={group}
                index={index}
                serverNames={serverNames}
                preSummarized={preSummarized}
              />
            ))}
          </ul>
        </div>
      ))}
    </>
  );
}

export function ActivitySummaries({
  dailySummaries,
  todayCountsByServer,
  serverNames,
}: {
  dailySummaries: readonly DailySummary[];
  todayCountsByServer: GetActivityResponse["todayCountsByServer"];
  serverNames: ReadonlyMap<string, string>;
}): ReactElement {
  return (
    <>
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
        {todayCountsByServer.length === 0 ? (
          <p className="note">今日の出来事はまだありません。</p>
        ) : (
          <ul className="counts">
            {todayCountsByServer.map((count) => (
              <li key={count.serverId}>
                <span>{serverNames.get(count.serverId) ?? count.serverId}</span>
                <b>{count.count}件</b>
              </li>
            ))}
          </ul>
        )}
      </section>
    </>
  );
}
