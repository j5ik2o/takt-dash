import type { NextRequest } from "next/server";
import { getBackendClient, markBackendResponded } from "@/src/grpc/client";
import { sharedScreenStreams } from "@/src/server/shared-screen-streams";
import { relayStateStream } from "@/src/server/state-relay";
import { parseStreamTicket } from "@/src/state/stream-ticket";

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
// 通常の /api/state と同じ画面接続の登録簿を共有し、同じ画面のより新しい試行が
// どちらの経路に届いても、古い WatchState を閉じて解放する（#79 A1）。
export function GET(request: NextRequest): Response {
  const ticket = parseStreamTicket(request.nextUrl.searchParams);
  const body = relayStateStream({
    // 共有クライアントはストリームを閉じても破棄しない。SSE ごとに作成・close しない。
    openStream: () =>
      getBackendClient().watchState({
        refreshRate: 0,
        screen: ticket?.screen ?? "",
        attempt: ticket?.attempt ?? 0,
      }),
    signal: request.signal,
    admit: ticket === undefined ? undefined : (close) => sharedScreenStreams.admit(ticket, close),
    ticket,
    encode: () => ACTIVITY_CHANGED_FRAME,
    onState: markBackendResponded,
  });
  if (body === undefined) {
    // 同じ画面のもっと新しい試行が別の経路で開いている。WatchState は開かない。
    return new Response(null, { status: 204, headers: { "Cache-Control": "no-cache, no-transform" } });
  }
  return new Response(body, { headers: SSE_HEADERS });
}

// HEAD で backend を購読しないよう、本文を持たない応答を返す（/api/state と同じ）。
export function HEAD(): Response {
  return new Response(null, { headers: SSE_HEADERS });
}
