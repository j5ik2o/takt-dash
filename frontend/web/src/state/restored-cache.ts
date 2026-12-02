// 再起動直後の永続化スナップショット復元表示の集計と文言生成（issue #181）。
// UI 上で示す鮮度時刻は既存の「最終読み取り時刻」と一貫させるため lastReadAt に統一する。
import type { GetRunDetailResponse } from "../proto/taktdash";
import type { ProjectLike } from "./project-like";
import { formatClock, formatDateTime } from "./format";

export type RestoredCacheSummary = {
  /** 復元表示中（restoredFromCache === true）のプロジェクト名一覧。 */
  restoredProjects: string[];
  /** 全プロジェクトが復元表示中か（プロジェクト 0 件のときは false）。 */
  allRestored: boolean;
  /** 復元表示中プロジェクトの最終読み取り時刻のうち最古のもの（鮮度の過大評価を防ぐ）。 */
  earliestLastReadAt: Date | undefined;
};

export function summarizeRestoredCache(projects: readonly ProjectLike[]): RestoredCacheSummary {
  const restored = projects.filter((project) => project.restoredFromCache === true);
  if (restored.length === 0) {
    return { restoredProjects: [], allRestored: false, earliestLastReadAt: undefined };
  }
  const times = restored
    .map((project) => project.lastReadAt)
    .filter((time): time is Date => time !== undefined)
    .map((time) => time.getTime());
  const earliestLastReadAt = times.length > 0 ? new Date(Math.min(...times)) : undefined;
  return {
    restoredProjects: restored.map((project) => project.name),
    allRestored: projects.length > 0 && restored.length === projects.length,
    earliestLastReadAt,
  };
}

export function restoredStateNoticeText(summary: RestoredCacheSummary): string | undefined {
  if (summary.restoredProjects.length === 0) {
    return undefined;
  }
  const timeText = summary.earliestLastReadAt
    ? `${formatClock(summary.earliestLastReadAt)}（${formatDateTime(summary.earliestLastReadAt)}）`
    : "時刻不明";
  if (summary.allRestored) {
    return `前回の保存状態を表示しています（最終読み取り: ${timeText}）。最新の読み取りが完了すると自動で切り替わります。`;
  }
  const names = summary.restoredProjects.join("・");
  return `一部のプロジェクト（${names}）は前回の保存状態を表示しています（最古の最終読み取り: ${timeText}）。最新の読み取りが完了すると自動で切り替わります。`;
}

export function sidebarRestoredNoticeText(projects: readonly ProjectLike[] | undefined): string | undefined {
  if (projects === undefined || projects.length === 0) {
    return undefined;
  }
  const summary = summarizeRestoredCache(projects);
  if (summary.restoredProjects.length === 0) {
    return undefined;
  }
  const timeText = summary.earliestLastReadAt ? formatClock(summary.earliestLastReadAt) : "時刻不明";
  return `前回の保存状態を表示中（最終読み取り ${timeText}）`;
}

export function runDetailRestoredNoticeText(
  detail: Pick<GetRunDetailResponse, "restoredFromCache" | "serverLastReadAt">,
): string | undefined {
  if (detail.restoredFromCache !== true) {
    return undefined;
  }
  const timeText = detail.serverLastReadAt
    ? `${formatClock(detail.serverLastReadAt)}（${formatDateTime(detail.serverLastReadAt)}）`
    : "時刻不明";
  return `前回の保存状態をもとに表示しています（最終読み取り: ${timeText}）。`;
}
