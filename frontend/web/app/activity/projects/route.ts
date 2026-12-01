// プロジェクト候補画面の文書応答。一覧の読みで保存した候補スナップショットを
// 参照で引き、正式名の全候補と現在の選択を返す。backend への読み取りは行わない。
// 参照が不明・用途違い・対象外の場合は、理由を区別せず同じ応答にする。
// 期限切れは、適用済み条件を保ったまま一覧へ戻る導線を出す。
import { createElement, type ReactNode } from "react";
import { renderActivityDocument } from "@/src/components/activity-document";
import { resolveBackendAddress } from "@/src/grpc/client";
import {
  ActivityViewsError,
  readSelection,
  readSnapshot,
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

// 適用済み条件の取り出し。候補を開く送信（一覧の文書から届いた要求）では、
// applied の値だけが適用済みであり、載っていない条件は未指定として保つ。
// 値を持たない直接の URL では、通常の条件すべてが適用済みである。値を
// 持つ URL を直接開いた場合は、その URL が運んできた条件をすべて保つ。
const appliedParams = (params: URLSearchParams, fromForm: boolean): URLSearchParams => {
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
  if (!fromForm) {
    const seenPairs = new Set<string>();
    for (const source of [parsed, params]) {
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
  const seenPairs = new Set<string>();
  for (const [key, value] of parsed.entries()) {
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
  return applied;
};

const listingHref = (params: URLSearchParams): string => {
  const query = params.toString();
  return query === "" ? "/activity" : `/activity?${query}`;
};

export async function GET(request: Request): Promise<Response> {
  const url = new URL(request.url);
  const params = url.searchParams;
  const scope = resolveBackendAddress(process.env);
  const view = params.get("view") ?? new URLSearchParams(params.get("applied") ?? "").get("view") ?? "";
  // 一覧の文書から送信された要求かどうか。フォームの送信は一覧の文書を
  // 参照元として届き、取得失敗の再試行は候補の文書自身を参照元として
  // 届く。どちらも同じ送信の続きとして扱う。URL を直接開いた要求は、
  // その URL 自体の条件で扱う。
  let fromForm = false;
  const referer = request.headers.get("referer");
  if (referer !== null) {
    try {
      const refererPath = new URL(referer).pathname;
      fromForm = refererPath === "/activity" || refererPath === url.pathname;
    } catch {
      fromForm = false;
    }
  }
  const back = createElement(
    "p",
    null,
    createElement("a", { href: listingHref(appliedParams(params, fromForm)) }, "一覧に戻る"),
  );

  let snapshotResult;
  try {
    snapshotResult = readSnapshot(scope, view);
  } catch (error) {
    if (!(error instanceof ActivityViewsError)) {
      throw error;
    }
    // DB を読めない場合は一時的な取得失敗として、同じ要求の再試行を出す。
    // 再試行は同じサイト内の相対 URL とし、サーバー側で見えたホスト名へ
    // 飛ばさない。
    const retryHref = url.pathname + url.search;
    const html = await renderActivityDocument(
      "プロジェクト候補 | taktDash",
      page([
        createElement("h1", { key: "h" }, "プロジェクトを選ぶ"),
        createElement("p", { key: "m", className: "note" }, "候補を取得できません"),
        createElement(
          "p",
          { key: "r" },
          createElement("a", { href: retryHref }, "再試行"),
        ),
        back,
      ]),
    );
    return htmlResponse(html);
  }

  if (snapshotResult.status === "expired") {
    // 期限切れ。適用済みの条件と、まだ有効な選択集合は一覧への戻りへ残す。
    // 選択集合まで失った場合は、失効した参照を持ち越さず、その事実を
    // 印として回復先へ渡し、失った集合を全選択として適用しない。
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
    return htmlResponse(html);
  }

  if (snapshotResult.status !== "ok") {
    // 不明・用途違い・対象外は区別しない。
    const html = await renderActivityDocument(
      "プロジェクト候補 | taktDash",
      page([
        createElement("h1", { key: "h" }, "プロジェクトを選ぶ"),
        createElement("p", { key: "m", className: "note" }, "候補を表示できません。"),
        back,
      ]),
    );
    return htmlResponse(html);
  }

  const snapshot = snapshotResult.value;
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
  const knownNames = new Set(snapshot.projects.map((project) => project.name));
  const retainedProjects = distinct(params.getAll("project")).filter((name) => !knownNames.has(name));

  const form = createElement(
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
      form,
      createElement("h2", { key: "sh", className: "sec" }, "サーバー"),
      createElement(
        "ul",
        { key: "servers", className: "counts" },
        snapshot.servers.map((server) =>
          createElement("li", { key: server.id === "" ? "(empty)" : server.id }, server.name),
        ),
      ),
      back,
    ]),
  );
  return htmlResponse(html);
}
