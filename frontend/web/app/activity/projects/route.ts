// プロジェクト候補画面の文書応答。一覧の読みで保存した候補スナップショットを
// 参照で引き、正式名の全候補と現在の選択を返す。backend への読み取りは行わない。
// 参照が不明・用途違い・対象外の場合は、理由を区別せず同じ応答にする。
// 期限切れは、適用済み条件を保ったまま一覧へ戻る導線を出す。閲覧範囲は
// Rust 発行者の権威ファイルと要求の 2 点で照合し、確認できなければフェイルクローズする。
import { createElement, type ReactNode } from "react";
import { renderActivityDocument } from "@/src/components/activity-document";
import {
  readActivityAuthority,
  renderAuthorityUnavailable,
  sameActivityAuthority,
  type VerifiedActivityAuthority,
} from "@/src/server/activity-authority";
import {
  readSelection,
  readSnapshot,
  ActivityViewsError,
  type CandidateSnapshot,
} from "@/src/state/activity-views";

export const dynamic = "force-dynamic";

const distinct = (values: readonly string[]): string[] => [...new Set(values)];

function htmlResponse(html: string): Response {
  return new Response(html, {
    headers: { "content-type": "text/html; charset=utf-8", "cache-control": "private, no-store" },
  });
}

const page = (children: ReactNode): ReactNode =>
  createElement("main", { className: "page" }, children);

// 候補を開く送信は、適用済み条件一式を applied の値に載せて届き、通常の
// 条件は開く直前の未適用チェックである。そのため戻り先と失効回復では、
// 送信として届いた要求と URL を直接開いた要求を区別して条件を取り出す。
const CONDITION_KEYS = ["kind", "server", "project", "pid", "sel"] as const;

const isConditionKey = (key: string): boolean =>
  (CONDITION_KEYS as readonly string[]).includes(key);

function appliedParams(params: URLSearchParams, fromForm: boolean): URLSearchParams {
  const field = params.get("applied");
  const applied = new URLSearchParams();
  if (field === null) {
    for (const key of ["kind", "server", "project", "pid"]) {
      for (const value of distinct(params.getAll(key))) {
        applied.append(key, value);
      }
    }
    const sel = params.get("sel");
    if (sel !== null && sel !== "") {
      applied.set("sel", sel);
    }
    return applied;
  }
  const parsed = new URLSearchParams(field);
  const seenPairs = new Set<string>();
  for (const source of fromForm ? [parsed] : [parsed, params]) {
    for (const [key, value] of source.entries()) {
      if (!isConditionKey(key)) {
        continue;
      }
      const pair = `${key}=${value}`;
      if (seenPairs.has(pair)) {
        continue;
      }
      seenPairs.add(pair);
      applied.append(key, value);
    }
  }
  return applied;
}

const listingHref = (params: URLSearchParams): string => {
  const query = params.toString();
  return query === "" ? "/activity" : `/activity?${query}`;
};

const isFormSubmission = (request: Request, url: URL): boolean => {
  const referer = request.headers.get("referer");
  if (referer === null) {
    return false;
  }
  try {
    const refererPath = new URL(referer).pathname;
    return refererPath === "/activity" || refererPath === url.pathname;
  } catch {
    return false;
  }
};

async function finish(
  markup: string,
  authority: VerifiedActivityAuthority,
  params: URLSearchParams,
): Promise<Response> {
  if (!sameActivityAuthority(authority, readActivityAuthority())) {
    return renderAuthorityUnavailable(params);
  }
  return htmlResponse(markup);
}

function backLink(params: URLSearchParams, fromForm: boolean): ReactNode {
  return createElement(
    "p",
    { key: "back" },
    createElement("a", { href: listingHref(appliedParams(params, fromForm)) }, "一覧に戻る"),
  );
}

async function renderDbError(
  url: URL,
  params: URLSearchParams,
  fromForm: boolean,
  authority: VerifiedActivityAuthority,
): Promise<Response> {
  const retryHref = url.pathname + url.search;
  const html = await renderActivityDocument(
    "プロジェクト候補 | taktDash",
    page([
      createElement("h1", { key: "h" }, "プロジェクトを選ぶ"),
      createElement("p", { key: "m", className: "note" }, "候補を取得できません"),
      createElement("p", { key: "r" }, createElement("a", { href: retryHref }, "再試行")),
      backLink(params, fromForm),
    ]),
  );
  return finish(html, authority, params);
}

async function renderExpired(
  scope: string,
  params: URLSearchParams,
  fromForm: boolean,
  authority: VerifiedActivityAuthority,
): Promise<Response> {
  const recovery = appliedParams(params, fromForm);
  let selectionLost = false;
  const sel = recovery.get("sel");
  if (sel !== null && sel !== "") {
    let keep = false;
    try {
      keep = readSelection(scope, sel).status === "ok";
    } catch {
      // 選択集合を確認できない場合は持ち越さない。
    }
    if (!keep) {
      recovery.delete("sel");
      selectionLost = true;
      recovery.set("selost", "1");
    }
  }
  const html = await renderActivityDocument(
    "プロジェクト候補 | taktDash",
    page([
      createElement("h1", { key: "h" }, "プロジェクトを選ぶ"),
      createElement("p", { key: "m", className: "note" }, "候補の期限が切れました"),
      selectionLost
        ? createElement(
            "p",
            { key: "lost", className: "note" },
            "以前の選択を復元できません。プロジェクトを選び直してください。",
          )
        : null,
      createElement(
        "p",
        { key: "r" },
        createElement("a", { href: listingHref(recovery) }, "一覧へ戻って候補を取り直す"),
      ),
    ]),
  );
  return finish(html, authority, params);
}

async function renderUnknown(
  params: URLSearchParams,
  fromForm: boolean,
  authority: VerifiedActivityAuthority,
): Promise<Response> {
  const html = await renderActivityDocument(
    "プロジェクト候補 | taktDash",
    page([
      createElement("h1", { key: "h" }, "プロジェクトを選ぶ"),
      createElement("p", { key: "m", className: "note" }, "候補を表示できません。"),
      backLink(params, fromForm),
    ]),
  );
  return finish(html, authority, params);
}

function checkedNamesOf(
  scope: string,
  params: URLSearchParams,
  snapshot: CandidateSnapshot,
): { checkedNames: Set<string>; selectionLost: boolean } {
  const checkedNames = new Set<string>(distinct(params.getAll("project")));
  for (const pid of distinct(params.getAll("pid"))) {
    const candidate = snapshot.projects.find((project) => project.pid === pid);
    if (candidate !== undefined) {
      checkedNames.add(candidate.name);
    }
  }
  let selectionLost = false;
  const sel = params.get("sel");
  if (sel !== null && sel !== "") {
    try {
      const result = readSelection(scope, sel);
      if (result.status === "ok") {
        for (const name of Object.values(result.value.namesByPid)) {
          checkedNames.add(name);
        }
        for (const name of result.value.extraNames) {
          checkedNames.add(name);
        }
      } else {
        selectionLost = true;
      }
    } catch {
      selectionLost = true;
    }
  }
  return { checkedNames, selectionLost };
}

function candidateForm(
  params: URLSearchParams,
  snapshot: CandidateSnapshot,
  checkedNames: ReadonlySet<string>,
): ReactNode {
  const knownNames = new Set(snapshot.projects.map((project) => project.name));
  const retainedProjects = distinct(params.getAll("project")).filter((name) => !knownNames.has(name));
  return createElement(
    "form",
    { method: "get", action: "/activity", className: "activity-filter", autoComplete: "off" },
    [
      ...distinct(params.getAll("kind")).map((value, index) =>
        createElement("input", { key: `kind-${index}`, type: "hidden", name: "kind", value }),
      ),
      ...distinct(params.getAll("server")).map((value, index) =>
        createElement("input", { key: `server-${index}`, type: "hidden", name: "server", value }),
      ),
      ...retainedProjects.map((value, index) =>
        createElement("input", { key: `project-${index}`, type: "hidden", name: "project", value }),
      ),
      createElement(
        "fieldset",
        { key: "projects" },
        createElement("legend", null, "プロジェクト"),
        createElement(
          "ul",
          { className: "candidates" },
          snapshot.projects.map((project) =>
            createElement(
              "li",
              { key: project.pid },
              createElement(
                "label",
                null,
                createElement("input", {
                  type: "checkbox",
                  name: "pid",
                  value: project.pid,
                  defaultChecked: checkedNames.has(project.name),
                }),
                project.name,
              ),
              project.short !== project.name
                ? createElement("span", { className: "note" }, `（表示名: ${project.short}）`)
                : null,
            ),
          ),
        ),
      ),
      createElement("button", { key: "apply", type: "submit" }, "適用"),
    ],
  );
}

async function renderCandidates(
  scope: string,
  params: URLSearchParams,
  snapshot: CandidateSnapshot,
  fromForm: boolean,
  authority: VerifiedActivityAuthority,
): Promise<Response> {
  const { checkedNames, selectionLost } = checkedNamesOf(scope, params, snapshot);
  const html = await renderActivityDocument(
    "プロジェクト候補 | taktDash",
    page([
      createElement("h1", { key: "h" }, "プロジェクトを選ぶ"),
      selectionLost
        ? createElement(
            "p",
            { key: "lost", className: "note" },
            "以前の選択を復元できません。プロジェクトを選び直してください。",
          )
        : null,
      candidateForm(params, snapshot, checkedNames),
      createElement("h2", { key: "sh", className: "sec" }, "サーバー"),
      createElement(
        "ul",
        { key: "servers", className: "counts" },
        snapshot.servers.map((server) =>
          createElement("li", { key: server.id === "" ? "(empty)" : server.id }, server.name),
        ),
      ),
      backLink(params, fromForm),
    ]),
  );
  return finish(html, authority, params);
}

export async function GET(request: Request): Promise<Response> {
  const url = new URL(request.url);
  const params = url.searchParams;
  const authority = readActivityAuthority();
  if (authority === undefined) {
    return renderAuthorityUnavailable(params);
  }
  const view = params.get("view") ?? new URLSearchParams(params.get("applied") ?? "").get("view") ?? "";
  const fromForm = isFormSubmission(request, url);
  let result;
  try {
    result = readSnapshot(authority.compositeScope, view);
  } catch (error) {
    if (!(error instanceof ActivityViewsError)) {
      throw error;
    }
    return renderDbError(url, params, fromForm, authority);
  }
  if (result.status === "expired") {
    return renderExpired(authority.compositeScope, params, fromForm, authority);
  }
  if (result.status !== "ok") {
    return renderUnknown(params, fromForm, authority);
  }
  return renderCandidates(authority.compositeScope, params, result.value, fromForm, authority);
}
