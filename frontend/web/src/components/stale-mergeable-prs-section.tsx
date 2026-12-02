import type { ReactElement } from "react";
import { pullRequestLinkUrl } from "../state/decision-action-builders";
import { formatDuration } from "../state/format";
import type { StaleMergeablePrView } from "../state/pull-request";

type StaleMergeablePrsSectionProps = {
  items: readonly StaleMergeablePrView[];
};

const staleDurationText = (staleMinutes: number): string =>
  `${formatDuration(Math.round(staleMinutes * 60))} 滞留`;

export function StaleMergeablePrsSection({
  items,
}: StaleMergeablePrsSectionProps): ReactElement | null {
  if (items.length === 0) {
    return null;
  }
  return (
    <section className="callout stale-pr-callout" aria-labelledby="h-stale-mergeable-prs">
      <h2 id="h-stale-mergeable-prs" className="callout-title">
        マージ可能なまま滞留しているプルリクエスト
      </h2>
      <ul className="callout-list">
        {items.map((item) => {
          const safeUrl = pullRequestLinkUrl(item.url);
          const key = `${item.serverId}:${item.project}:${item.number}`;
          return (
            <li className="stale" key={key}>
              <span className="proj">{item.project}</span>
              <span className="pr-title">
                PR #{item.number}
                {item.title !== "" ? ` ${item.title}` : ""}
              </span>
              <span className="wait">{staleDurationText(item.staleMinutes)}</span>
              {safeUrl !== undefined ? (
                <a
                  className="view"
                  href={safeUrl}
                  target="_blank"
                  rel="noopener noreferrer"
                  aria-label={`${item.project} のプルリクエスト #${item.number} を GitHub で開く`}
                >
                  PR #{item.number} を開く
                </a>
              ) : (
                <span className="view">PR #{item.number}</span>
              )}
            </li>
          );
        })}
      </ul>
    </section>
  );
}
