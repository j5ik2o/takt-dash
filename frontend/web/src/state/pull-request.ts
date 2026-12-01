// プルリクエスト状態の寛容デコードと一貫した表示ラベル（issue #498）。
//
// enumFromWire は未知値で throw する設計のため、旧 backend（state 欠落）や将来の
// 拡張値でも画面復元を落とさないよう、PullRequest.state 専用の寛容デコーダをここに置く。
import type { PullRequestState } from "../proto/taktdash";
import { PULL_REQUEST_STATE } from "./proto-values";

const WIRE_NAME_TO_STATE: Record<string, PullRequestState> = {
  PULL_REQUEST_STATE_UNSPECIFIED: PULL_REQUEST_STATE.UNSPECIFIED,
  PULL_REQUEST_STATE_OPEN: PULL_REQUEST_STATE.OPEN,
  PULL_REQUEST_STATE_CLOSED: PULL_REQUEST_STATE.CLOSED,
  PULL_REQUEST_STATE_MERGED: PULL_REQUEST_STATE.MERGED,
};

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
