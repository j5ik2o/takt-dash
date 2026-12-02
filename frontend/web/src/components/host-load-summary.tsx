import type { ReactElement } from "react";
import type { HostLoad } from "../proto/taktdash";
import { formatClock, formatDateTime } from "../state/format";
import { formatHostLoadDisplay } from "../state/host-load";
import { HOST_LOAD_STATUS } from "../state/proto-values";

type HostLoadSummaryProps = {
  hostLoad: HostLoad | undefined;
};

/** 概要画面のサーバーカード内に表示するローカルホスト負荷行（issue #192）。 */
export function HostLoadSummary({ hostLoad }: HostLoadSummaryProps): ReactElement | null {
  if (hostLoad === undefined || hostLoad.status === HOST_LOAD_STATUS.UNSPECIFIED) {
    return null;
  }

  if (hostLoad.status === HOST_LOAD_STATUS.UNAVAILABLE) {
    return (
      <p className="host-load host-load-unavailable" role="status">
        ホスト負荷を取得できません
        {hostLoad.sampledAt ? (
          <>
            （
            <time dateTime={hostLoad.sampledAt.toISOString()} title={formatDateTime(hostLoad.sampledAt)}>
              {formatClock(hostLoad.sampledAt)} 時点
            </time>
            ）
          </>
        ) : null}
      </p>
    );
  }

  const display = formatHostLoadDisplay(hostLoad);
  return (
    <div
      className={`host-load${display.high ? " host-load-high" : ""}`}
      aria-label={display.high ? "ホスト負荷が高水準です" : "ホスト負荷"}
    >
      {display.high ? (
        <span className="host-load-alert" role="status">
          高負荷
        </span>
      ) : null}
      <span className={display.cpuHigh ? "host-load-metric metric-high" : "host-load-metric"}>
        {display.cpuText}
      </span>
      <span
        className={display.memoryHigh ? "host-load-metric metric-high" : "host-load-metric"}
        title="使用済みメモリ（App + Wired + Compressed、ファイルキャッシュ除く）"
      >
        {display.memoryText}
      </span>
      <span className={display.loadHigh ? "host-load-metric metric-high" : "host-load-metric"}>
        {display.loadText}
      </span>
      {hostLoad.sampledAt ? (
        <span className="host-load-sampled-at">
          取得{" "}
          <time dateTime={hostLoad.sampledAt.toISOString()} title={formatDateTime(hostLoad.sampledAt)}>
            {formatClock(hostLoad.sampledAt)}
          </time>
        </span>
      ) : null}
    </div>
  );
}
