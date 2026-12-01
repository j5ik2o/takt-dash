// アクティビティの閲覧範囲を確定する権威ファイルの読み取り（#79 A1）。
//
// Rust backend だけが排他ロックと権限 0600 の原子的リネームで権威ファイルを更新する。
// BFF は要求開始時と応答返却直前の 2 点でこのファイルを再照合し、欠落・読取不能・
// 版不一致・反映中・停止済み発行者を見つけたらフェイルクローズする。照合に通った
// 権威の dashboardId・generation・scope は、専用 DB の区切り衝突しない複合鍵になる。
import { existsSync, readFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { createElement } from "react";
import { renderActivityDocument } from "@/src/components/activity-document";

export const ACTIVITY_AUTHORITY_PATH_ENV = "TAKTDASH_ACTIVITY_AUTHORITY_PATH";

const AUTHORITY_FILE_NAME = "activity-authority.json";
const RECORD_VERSION = 1;

export type VerifiedActivityAuthority = {
  dashboardId: string;
  generation: number;
  scope: string;
  /** activity-views の 4 種すべてに使う複合鍵。 */
  compositeScope: string;
};

type AuthorityRecord = {
  version?: unknown;
  dashboardId?: unknown;
  publisherId?: unknown;
  publisherPid?: unknown;
  generation?: unknown;
  status?: unknown;
  scope?: unknown;
};

/** 環境変数があればそのパス。無ければ BFF の cwd 側、次に配置先ルート側の既定を使う。 */
export function activityAuthorityPath(env: NodeJS.ProcessEnv = process.env): string {
  const configured = env[ACTIVITY_AUTHORITY_PATH_ENV];
  if (configured !== undefined && configured !== "") {
    return configured;
  }
  const local = join(process.cwd(), "data", AUTHORITY_FILE_NAME);
  if (existsSync(local)) {
    return local;
  }
  return resolve(process.cwd(), "..", "..", "data", AUTHORITY_FILE_NAME);
}

/** 停止済みの発行者かどうか。EPERM は他ユーザーとして稼働中とみなす。 */
function publisherAlive(pid: number): boolean {
  try {
    process.kill(pid, 0);
    return true;
  } catch (error) {
    return (error as NodeJS.ErrnoException).code === "EPERM";
  }
}

const nonEmptyString = (value: unknown): value is string => typeof value === "string" && value !== "";
const positiveInteger = (value: unknown): value is number =>
  typeof value === "number" && Number.isSafeInteger(value) && value >= 1;

/**
 * 権威ファイルを読み、検証済みの値だけを返す。読めない・不正・反映中・停止済みの
 * いずれかでは undefined を返し、呼び出し側はフェイルクローズする。
 */
export function readActivityAuthority(
  env: NodeJS.ProcessEnv = process.env,
): VerifiedActivityAuthority | undefined {
  let raw: string;
  try {
    raw = readFileSync(activityAuthorityPath(env), "utf8");
  } catch {
    return undefined;
  }
  let parsed: AuthorityRecord;
  try {
    parsed = JSON.parse(raw) as AuthorityRecord;
  } catch {
    return undefined;
  }
  if (parsed === null || typeof parsed !== "object") {
    return undefined;
  }
  if (parsed.version !== RECORD_VERSION || parsed.status !== "active") {
    return undefined;
  }
  if (
    !nonEmptyString(parsed.dashboardId) ||
    !nonEmptyString(parsed.publisherId) ||
    !nonEmptyString(parsed.scope) ||
    !positiveInteger(parsed.publisherPid) ||
    !positiveInteger(parsed.generation)
  ) {
    return undefined;
  }
  if (!publisherAlive(parsed.publisherPid)) {
    return undefined;
  }
  return {
    dashboardId: parsed.dashboardId,
    generation: parsed.generation,
    scope: parsed.scope,
    compositeScope: JSON.stringify([1, parsed.dashboardId, parsed.generation, parsed.scope]),
  };
}

/** 2 点照合。同じ発行者・世代・閲覧範囲のままかだけを比べる。 */
export function sameActivityAuthority(
  expected: VerifiedActivityAuthority,
  current: VerifiedActivityAuthority | undefined,
): boolean {
  return (
    current !== undefined &&
    current.dashboardId === expected.dashboardId &&
    current.generation === expected.generation &&
    current.scope === expected.scope
  );
}

const CONDITION_KEYS = ["kind", "server", "project", "pid"] as const;

/** 明示条件だけを保った一覧の再試行 URL。不明な参照値は再掲しない。 */
export function authorityRetryHref(params: URLSearchParams): string {
  const retry = new URLSearchParams();
  for (const key of CONDITION_KEYS) {
    for (const value of params.getAll(key)) {
      retry.append(key, value);
    }
  }
  const query = retry.toString();
  return query === "" ? "/activity" : `/activity?${query}`;
}

/** 閲覧範囲を確認できない場合の文書。行・候補・集計・控えを一切出さない。 */
export async function renderAuthorityUnavailable(params: URLSearchParams): Promise<Response> {
  const href = authorityRetryHref(params);
  const body = createElement(
    "main",
    { className: "page" },
    createElement("h1", null, "アクティビティ"),
    createElement(
      "p",
      { className: "note" },
      "閲覧範囲を確認できません。しばらくしてから同じ条件で再試行してください。",
    ),
    createElement("p", null, createElement("a", { href }, "再試行")),
  );
  const html = await renderActivityDocument("アクティビティ | taktDash", body);
  return new Response(html, {
    headers: { "content-type": "text/html; charset=utf-8", "cache-control": "private, no-store" },
  });
}
