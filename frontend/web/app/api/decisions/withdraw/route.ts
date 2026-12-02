import type { NextRequest } from "next/server";
import { badRequest, isNonEmptyString, readIdempotencyKey, readJsonObject, runWrite } from "../_shared";

// 問い合わせの取り下げ。ゴールに属する質問・ゴールに属さない問い合わせの両方を受け付け、
// そのまま WithdrawInquiry へ渡す。
export async function POST(request: NextRequest): Promise<Response> {
  const read = await readJsonObject(request);
  if (read.kind === "error") {
    return read.response;
  }
  const body = read.body;

  const { serverId, project, inquiryId } = body;
  if (!isNonEmptyString(serverId)) {
    return badRequest("serverId がありません。");
  }
  if (!isNonEmptyString(project)) {
    return badRequest("project がありません。");
  }
  if (!isNonEmptyString(inquiryId)) {
    return badRequest("inquiryId がありません。");
  }

  if (body.goalId !== undefined && !isNonEmptyString(body.goalId)) {
    return badRequest("goalId が正しくありません。");
  }
  const goalId = body.goalId as string | undefined;

  let reason: string | undefined;
  if (body.reason !== undefined) {
    if (typeof body.reason !== "string") {
      return badRequest("reason は文字列で指定してください。");
    }
    const trimmed = body.reason.trim();
    if (trimmed !== "") {
      reason = trimmed;
    }
  }

  const key = readIdempotencyKey(body);
  if (key.kind === "error") {
    return key.response;
  }
  const { idempotencyKey } = key;

  return runWrite((client) =>
    client.withdrawInquiry({ serverId, project, goalId, inquiryId, reason, idempotencyKey }),
  );
}
