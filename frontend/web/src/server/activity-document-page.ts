// アクティビティ一覧の文書応答を組み立てる（#79）。
//
// 権威照合に通った複合区画の上で概要・活動・候補・選択を解決し、全行を HTML で描く。
// 応答返却の直前に権威を再照合し、世代が変わっていれば開示せずフェイルクローズする。
import { createElement, type ReactElement, type ReactNode } from "react";
import { ActivityContent, type ActivityProjectPicker } from "@/src/components/activity-content";
import { ActivityDocumentShell, renderActivityDocument } from "@/src/components/activity-document";
import { BackendUnavailableOver } from "@/src/components/backend-unavailable-notice";
import { readActivityAuthority, renderAuthorityUnavailable, sameActivityAuthority } from "@/src/server/activity-authority";
import { ACTIVITY_CHANGES_SCRIPT } from "@/src/server/activity-changes-script";
import {
  buildSnapshot,
  loadActivityInputs,
  savePartialCopies,
  type LoadedActivity,
} from "@/src/server/activity-document-data";
import {
  buildFilter,
  buildOpenParams,
  buildPickerOptions,
  buildPickerParams,
  foldLargeSelection,
  listingUrl,
  pickerHref,
  readActivityQuery,
  resolveSelection,
  type ActivityQuery,
} from "@/src/server/activity-document-selection";
import { findMatchingSnapshot, saveListingState, type CandidateSnapshot } from "@/src/state/activity-views";

type CandidateState = {
  snapshot: CandidateSnapshot | undefined;
  snapshotRef: string | undefined;
  failed: boolean;
};

function htmlResponse(html: string): Response {
  return new Response(html, {
    headers: { "content-type": "text/html; charset=utf-8", "cache-control": "private, no-store" },
  });
}

const shell = (loaded: LoadedActivity, children: ReactNode): ReactElement =>
  ActivityDocumentShell({
    state: loaded.state,
    snapshotLoaded: loaded.snapshotLoaded,
    currentPath: "/activity",
    children,
  });

/** 活動も概要も裏付けられないときは、行・候補・集計を出さず不通案内だけを返す。 */
async function renderUnavailable(
  authority: NonNullable<ReturnType<typeof readActivityAuthority>>,
  params: URLSearchParams,
  loaded: LoadedActivity,
): Promise<Response> {
  const html = await renderActivityDocument(
    "アクティビティ | taktDash",
    shell(loaded, createElement(BackendUnavailableOver, { situation: loaded.situation })),
  );
  if (!sameActivityAuthority(authority, readActivityAuthority())) {
    return renderAuthorityUnavailable(params);
  }
  return htmlResponse(html);
}

/** 候補を一括保存し、片側成功や両方失敗では一致する既発行参照だけを案内する。 */
function prepareCandidates(scope: string, loaded: LoadedActivity, now: Date): CandidateState {
  const serverNames = new Map(loaded.state.servers.map((server) => [server.serverId, server.name]));
  let snapshot: CandidateSnapshot | undefined;
  let failed = false;
  try {
    snapshot = buildSnapshot(loaded.response!, serverNames);
  } catch {
    failed = true;
  }
  let snapshotRef: string | undefined;
  if (loaded.bothFresh && snapshot !== undefined) {
    try {
      snapshotRef = saveListingState(
        scope,
        {
          overview: { state: loaded.state, readAt: now.toISOString() },
          activity: { response: loaded.response!, readAt: now.toISOString() },
        },
        snapshot,
      );
    } catch {
      failed = true;
    }
  } else if (snapshot !== undefined) {
    snapshotRef = findMatchingSnapshot(scope, snapshot);
  }
  return { snapshot, snapshotRef, failed };
}

function buildPicker(
  query: ActivityQuery,
  candidates: CandidateState,
  candidateByPid: ReadonlyMap<string, { name: string }>,
  selection: ReturnType<typeof resolveSelection>,
  params: URLSearchParams,
  failed: boolean,
): ActivityProjectPicker {
  const options = buildPickerOptions(
    query,
    candidates.snapshot,
    candidateByPid,
    selection.selectedNames,
    selection.selectionRefForForm,
  );
  const href =
    candidates.snapshotRef === undefined
      ? undefined
      : pickerHref(
          buildPickerParams(query, candidates.snapshotRef, selection.selectedPids, selection.selectionRefForForm),
        );
  return {
    options,
    href,
    openParams: buildOpenParams(params, candidates.snapshotRef),
    saveFailed: failed,
    ...(selection.selectionRefForForm !== undefined
      ? { selectionRef: selection.selectionRefForForm, selectionCount: selection.selectedNames.size }
      : {}),
  };
}

/** 選択集合を復元できないときに、失効した参照を持ち越さず選び直しへ案内する。 */
async function renderSelectionLost(
  authority: NonNullable<ReturnType<typeof readActivityAuthority>>,
  loaded: LoadedActivity,
  query: ActivityQuery,
  params: URLSearchParams,
  snapshotRef: string | undefined,
): Promise<Response> {
  const retry = new URLSearchParams();
  for (const value of query.kind) retry.append("kind", value);
  for (const value of query.server ?? []) retry.append("server", value);
  for (const value of query.projectParams) retry.append("project", value);
  for (const value of query.pidParams) retry.append("pid", value);
  const notice = createElement(
    "main",
    { className: "page" },
    createElement("h1", null, "アクティビティ"),
    createElement("p", { className: "note" }, "以前の選択を復元できません。プロジェクトを選び直してください。"),
    snapshotRef !== undefined
      ? createElement(
          "p",
          null,
          createElement(
            "a",
            { href: pickerHref(new URLSearchParams([["view", snapshotRef], ...retry])) },
            "プロジェクトを選び直す",
          ),
        )
      : createElement("p", null, createElement("a", { href: listingUrl(retry) }, "一覧へ戻る")),
  );
  const html = await renderActivityDocument("アクティビティ | taktDash", shell(loaded, notice));
  if (!sameActivityAuthority(authority, readActivityAuthority())) {
    return renderAuthorityUnavailable(params);
  }
  return htmlResponse(html);
}

/** 権威照合済みの一覧文書を返す。応答直前の再照合で不一致なら何も開示しない。 */
export async function renderActivityPage(
  authority: NonNullable<ReturnType<typeof readActivityAuthority>>,
  params: URLSearchParams,
  now: Date,
): Promise<Response> {
  const scope = authority.compositeScope;
  const loaded = await loadActivityInputs(scope, now);
  if (!sameActivityAuthority(authority, readActivityAuthority())) {
    return renderAuthorityUnavailable(params);
  }
  savePartialCopies(scope, loaded, now);
  if (loaded.response === undefined || (!loaded.overviewOk && loaded.overviewCopy === undefined)) {
    return renderUnavailable(authority, params, loaded);
  }
  const candidates = prepareCandidates(scope, loaded, now);
  const query = readActivityQuery(params);
  const candidateByPid = new Map((candidates.snapshot?.projects ?? []).map((project) => [project.pid, project]));
  // 折畳みは選択集合の新規保存を伴うため、確定の直前にも権威を再照合する。
  if (!sameActivityAuthority(authority, readActivityAuthority())) {
    return renderAuthorityUnavailable(params);
  }
  const fold = foldLargeSelection(scope, query, candidateByPid);
  // 303 を返す直前に再照合し、世代が切り替わっていれば保存済みでも開示しない。
  if (!sameActivityAuthority(authority, readActivityAuthority())) {
    return renderAuthorityUnavailable(params);
  }
  if (fold.location !== undefined) {
    return new Response(null, {
      status: 303,
      headers: { location: fold.location, "cache-control": "private, no-store" },
    });
  }
  const selection = resolveSelection(scope, query, candidateByPid, params);
  if (selection.lost) {
    return renderSelectionLost(authority, loaded, query, params, candidates.snapshotRef);
  }
  const content = createElement(
    BackendUnavailableOver,
    { situation: loaded.situation },
    createElement(ActivityContent, {
      state: loaded.state,
      response: loaded.response,
      now: loaded.readAt,
      filter: buildFilter(query, selection.selectedNames),
      projectPicker: buildPicker(query, candidates, candidateByPid, selection, params, candidates.failed || fold.failed),
      preSummarized: !loaded.activityFresh,
    }),
  );
  const html = await renderActivityDocument(
    "アクティビティ | taktDash",
    shell(loaded, content),
    ACTIVITY_CHANGES_SCRIPT,
  );
  if (!sameActivityAuthority(authority, readActivityAuthority())) {
    return renderAuthorityUnavailable(params);
  }
  return htmlResponse(html);
}
