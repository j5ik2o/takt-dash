import type { NextRequest } from "next/server";
import * as grpc from "@grpc/grpc-js";
import { BackendUnavailableError, getBackendClient, RunNotFoundError } from "../../../../../src/grpc/client";
import { GetRunUpdatesResponse } from "../../../../../src/proto/taktdash";
import { DomainPrimitiveError, toRunSlug, type RunSlug } from "../../../../../src/state/domain-primitives";
import type { RunLogCursor } from "../../../../../src/state/run-log-stream";
import { toBackendUnavailableResponse } from "../../../error-response";

export const dynamic = "force-dynamic";

type RunUpdatesRouteContext = {
  params: Promise<{ slug: string }>;
};

const NO_STORE = { "Cache-Control": "no-store" };

const errorResponse = (message: string, status: number): Response =>
  Response.json({ error: message }, { status, headers: NO_STORE });

const classifiedResponse = (message: string, failure: string, status: number): Response =>
  Response.json({ error: message, failure }, { status, headers: NO_STORE });

const DECIMAL = /^\d+$/;

// ?epoch= と ?after= は両方あるか両方無いかのどちらかで、どちらも 10 進の負でない整数に限る。
// 位置が無いことは undefined、指定の誤りは null で返す。
const parseCursor = (params: URLSearchParams): RunLogCursor | undefined | null => {
  const epoch = params.get("epoch");
  const after = params.get("after");
  if (epoch === null && after === null) {
    return undefined;
  }
  if (epoch === null || after === null || !DECIMAL.test(epoch) || !DECIMAL.test(after)) {
    return null;
  }
  const cursor = { epoch: Number(epoch), sequence: Number(after) };
  return Number.isSafeInteger(cursor.epoch) && Number.isSafeInteger(cursor.sequence) ? cursor : null;
};

// ?record_version= は省略か 0 か 1 だけを受ける。重複（同値も）・空・符号・小数・未知の版は
// 指定の誤りとして null で返す（issue #80 A1）。
const parseRecordVersion = (params: URLSearchParams): number | null => {
  const values = params.getAll("record_version");
  if (values.length === 0) {
    return 0;
  }
  if (values.length > 1) {
    return null;
  }
  const value = values[0];
  if (value === "0") {
    return 0;
  }
  if (value === "1") {
    return 1;
  }
  return null;
};

const parseRunSlug = (slug: string): RunSlug | undefined => {
  try {
    return toRunSlug(slug);
  } catch (error) {
    if (error instanceof DomainPrimitiveError) {
      return undefined;
    }
    throw error;
  }
};

/** 開いている run 詳細のログの追記分を、前回の続きの位置から返す。 */
export async function GET(request: NextRequest, context: RunUpdatesRouteContext): Promise<Response> {
  const { slug } = await context.params;
  const runSlug = parseRunSlug(slug);
  const cursor = parseCursor(request.nextUrl.searchParams);
  const recordVersion = parseRecordVersion(request.nextUrl.searchParams);
  if (runSlug === undefined || cursor === null || recordVersion === null) {
    return errorResponse("run と続きの位置（epoch と after の両方か、どちらも無し）を正しく指定してください。", 400);
  }
  try {
    // ブラウザーの切断は backend の呼び出しへ転送し、backend 側の待ち手を離脱させる。
    const updates = await getBackendClient().getRunUpdates(runSlug, cursor, recordVersion, request.signal);
    return Response.json(GetRunUpdatesResponse.toJSON(updates), { headers: NO_STORE });
  } catch (error) {
    if (request.signal.aborted) {
      return new Response(null, { status: 499, headers: NO_STORE });
    }
    if (error instanceof RunNotFoundError) {
      return errorResponse("run が見つかりません。", 404);
    }
    // backend が分類を付けた失敗は、分類ごとの固定の応答で返す（issue #80 A1）。
    // 元の文面や詳細は応答へ写さない。
    if (error instanceof BackendUnavailableError && error.failureClass === "upstream-slow") {
      return classifiedResponse("takt-mcp からの取得に時間がかかっています。", "upstream-slow", 504);
    }
    if (error instanceof BackendUnavailableError && error.failureClass === "upstream-failed") {
      return classifiedResponse("takt-mcp から取得できませんでした。", "upstream-failed", 503);
    }
    const code = (error as grpc.ServiceError | undefined)?.code;
    if (code === grpc.status.RESOURCE_EXHAUSTED) {
      return Response.json(
        { error: "同時に開ける記録の窓が上限に達しています。", failure: "capacity" },
        { status: 429, headers: { ...NO_STORE, "Retry-After": "5" } },
      );
    }
    if (code === grpc.status.INVALID_ARGUMENT) {
      return errorResponse("run と続きの位置（epoch と after の両方か、どちらも無し）を正しく指定してください。", 400);
    }
    // 分類の無い期限終了は、この経路自身の期限に達したものであり、接続不能とは
    // 表示を分けます。明示された上流の遅れは上の分岐で固定の 504 にしています
    // （issue #80 A1）。
    if (error instanceof BackendUnavailableError && error.failure === "no-response") {
      return errorResponse("backend が応答しません。", 503);
    }
    return toBackendUnavailableResponse(error);
  }
}
