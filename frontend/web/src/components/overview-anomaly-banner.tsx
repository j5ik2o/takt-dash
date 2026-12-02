import type { ReactElement } from "react";
import type { OverviewView } from "../state/dashboard";

type OverviewAnomalyBannerProps = {
  view: OverviewView;
};

export function OverviewAnomalyBanner({ view }: OverviewAnomalyBannerProps): ReactElement | null {
  if (!view.hasAnomalies) {
    return null;
  }
  const { pendingCounts } = view;
  return (
    <div className="health attention" role="status">
      {pendingCounts.total > 0 ? <p>判断待ちが {pendingCounts.total}件あります。</p> : null}
      {view.unresponsiveServers.map((server) => (
        <p key={`server-${server.serverId}`}>{server.name} から応答がありません。</p>
      ))}
      {view.unresponsiveProjects.map((project) => (
        <p key={`project-${project.name}`}>{project.name} から応答がありません。</p>
      ))}
      {view.highLoadServers.map((server) => (
        <p key={`host-load-${server.serverId}`}>{server.name} のホスト負荷が高水準です。</p>
      ))}
      {view.silentRunCount > 0 ? (
        <p>ログが止まっている run が {view.silentRunCount}件あります。</p>
      ) : null}
      {view.staleMergeablePrs.length > 0 ? (
        <p>マージ可能なまま滞留しているプルリクエストが {view.staleMergeablePrs.length}件あります。</p>
      ) : null}
    </div>
  );
}
