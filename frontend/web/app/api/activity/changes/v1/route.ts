import type { NextRequest } from "next/server";
import { getBackendClient, markBackendResponded } from "@/src/grpc/client";
import { relayStateStream } from "@/src/server/state-relay";

export const dynamic = "force-dynamic";

const SSE_HEADERS = {
  "Content-Type": "text/event-stream; charset=utf-8",
  "Cache-Control": "no-cache, no-transform",
  Connection: "keep-alive",
} as const;

// アクティビティ専用の通知フレーム。有効な状態を受けたことだけを示し、
// 元状態の JSON は作らない。サーバーはこの定数をそのまま書き出す。
const ACTIVITY_CHANGED_FRAME = new TextEncoder().encode('data: {"v":1,"type":"activity-changed"}\n\n');

// 既存の通知源（WatchState）を購読し、固定フレームだけを流す専用経路。
// 通常の /api/state へは rewrite・redirect せず、画面の登録簿（共有購読）
// にも登録しない。旧 BFF ではこのパス自体が未実装として購読不成立になる。
export function GET(request: NextRequest): Response {
  const body = relayStateStream({
    // 共有クライアントはストリームを閉じても破棄しない。SSE ごとに作成・close しない。
    openStream: () => getBackendClient().watchState({ refreshRate: 0, screen: "", attempt: 0 }),
    signal: request.signal,
    encode: () => ACTIVITY_CHANGED_FRAME,
    onState: markBackendResponded,
  });
  if (body === undefined) {
    return new Response(null, { status: 204, headers: { "Cache-Control": "no-cache, no-transform" } });
  }
  return new Response(body, { headers: SSE_HEADERS });
}

// HEAD で backend を購読しないよう、本文を持たない応答を返す（/api/state と同じ）。
export function HEAD(): Response {
  return new Response(null, { headers: SSE_HEADERS });
}
