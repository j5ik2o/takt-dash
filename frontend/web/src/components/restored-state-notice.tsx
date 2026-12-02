import type { ReactElement } from "react";
import { restoredStateNoticeText, type RestoredCacheSummary } from "../state/restored-cache";

type RestoredStateNoticeProps = {
  summary: RestoredCacheSummary;
};

// 再起動直後に永続化スナップショットを復元表示している間の鮮度注記（issue #181）。
// 概要の header.page-head 内に .stale-note として配置し、既存の 3 タイル・サーバー 1 行レイアウトを壊さない。
export function RestoredStateNotice({ summary }: RestoredStateNoticeProps): ReactElement | null {
  const text = restoredStateNoticeText(summary);
  if (text === undefined) {
    return null;
  }
  return (
    <p className="stale-note" role="status">
      {text}
    </p>
  );
}
