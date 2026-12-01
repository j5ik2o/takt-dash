// アクティビティ一覧の文書応答。/activity への GET は next.config の
// rewrite でここへ届く。通常画面は App Router のままにし、この URL だけを
// 文書として返すことで、概要状態（判断待ちの本文を含む）を埋め込まずに
// 全行を HTML へ描く。候補の保存と選択の復元は専用 DB の参照で行い、
// 候補画面の公開は今回の読みで作ったスナップショットに限る。
import { createElement, type ReactElement, type ReactNode } from "react";
import { ActivityContent, type ActivityProjectPicker } from "@/src/components/activity-content";
import { ActivityDocumentShell, renderActivityDocument } from "@/src/components/activity-document";
import { BackendUnavailableOver } from "@/src/components/backend-unavailable-notice";
import {
  BackendUnavailableError,
  backendUnavailableSituation,
  getBackendClient,
  resolveBackendAddress,
} from "@/src/grpc/client";
import { DashboardState, type GetActivityResponse } from "@/src/proto/taktdash";
import {
  projectDisplayName,
  projectPid,
  serverDisplayName,
  type ActivityFilter,
} from "@/src/state/activity";
import {
  ActivityViewsError,
  findMatchingSnapshot,
  readActivityCopy,
  readOverviewCopy,
  readSelection,
  saveActivityCopy,
  saveListingState,
  saveOverviewCopy,
  storeSelection,
  type CandidateSnapshot,
} from "@/src/state/activity-views";
import { resolveThresholds } from "@/src/state/dashboard";

export const dynamic = "force-dynamic";

const EMPTY_STATE = DashboardState.create({ thresholds: resolveThresholds(undefined) });
const MAX_LISTED_PIDS = 6;

const asUnavailable = (error: unknown): BackendUnavailableError =>
  error instanceof BackendUnavailableError
    ? error
    : new BackendUnavailableError(error, "server", "", "unreachable");

type FetchOutcome<T> = { ok: true; value: T } | { ok: false; error: BackendUnavailableError };

const attempt = async <T>(run: () => Promise<T>): Promise<FetchOutcome<T>> => {
  try {
    return { ok: true, value: await run() };
  } catch (error) {
    return { ok: false, error: asUnavailable(error) };
  }
};

const distinct = (values: readonly string[]): string[] => [...new Set(values)];

// 候補スナップショットを出来事から作る。pid の衝突は別名への割当てで
// ごまかさず、明示的な失敗として呼び出し側へ返す。
function buildSnapshot(
  response: GetActivityResponse,
  serverNames: ReadonlyMap<string, string>,
): CandidateSnapshot {
  const projects: CandidateSnapshot["projects"] = [];
  const byPid = new Map<string, string>();
  for (const event of response.events) {
    if (event.project === undefined) {
      continue;
    }
    const pid = projectPid(event.project);
    const known = byPid.get(pid);
    if (known === undefined) {
      byPid.set(pid, event.project);
      projects.push({ pid, name: event.project, short: projectDisplayName(event.project) });
    } else if (known !== event.project) {
      throw new ActivityViewsError("project pid collision");
    }
  }
  const servers: CandidateSnapshot["servers"] = [];
  const seenServers = new Set<string>();
  for (const event of response.events) {
    if (seenServers.has(event.serverId)) {
      continue;
    }
    seenServers.add(event.serverId);
    const name = event.serverId === "" ? "taktDash" : (serverNames.get(event.serverId) ?? event.serverId);
    servers.push({ id: event.serverId, name, short: serverDisplayName(event.serverId, name) });
  }
  return { projects, servers };
}

const listingUrl = (params: URLSearchParams): string => {
  const query = params.toString();
  return query === "" ? "/activity" : `/activity?${query}`;
};

const pickerUrl = (params: URLSearchParams): string => `/activity/projects?${params.toString()}`;

function htmlResponse(html: string): Response {
  return new Response(html, {
    headers: { "content-type": "text/html; charset=utf-8", "cache-control": "private, no-store" },
  });
}

export async function GET(request: Request): Promise<Response> {
  const url = new URL(request.url);
  const params = url.searchParams;
  const scope = resolveBackendAddress(process.env);

  const [overviewOutcome, activityOutcome] = await Promise.all([
    attempt(() => getBackendClient().getOverview()),
    attempt(() => getBackendClient().getActivity()),
  ]);

  const now = new Date();
  let state: DashboardState;
  let snapshotLoaded = false;
  const overviewCopy = overviewOutcome.ok ? undefined : readOverviewCopy(scope);
  if (overviewOutcome.ok) {
    state = overviewOutcome.value;
    snapshotLoaded = true;
  } else {
    state = overviewCopy?.state ?? EMPTY_STATE;
    snapshotLoaded = overviewCopy !== undefined;
  }

  let response: GetActivityResponse | undefined;
  let readAt = now;
  let activityFresh = false;
  if (activityOutcome.ok) {
    response = activityOutcome.value;
    activityFresh = true;
  } else {
    const copy = readActivityCopy(scope);
    if (copy !== undefined) {
      response = copy.response;
      readAt = new Date(copy.readAt);
    }
  }

  // 控えの保存。両方を取得できた場合は候補と一緒に一括で確定するため、ここ
  // では片側だけの成功分だけを保存する。両成功の一括確定は候補を作った後に
  // 行う。
  const bothFresh = overviewOutcome.ok && activityOutcome.ok;
  if (!bothFresh) {
    if (overviewOutcome.ok) {
      try {
        saveOverviewCopy(scope, { state, readAt: now.toISOString() });
      } catch {
        // 控えの保存に失敗しても、今回の表示は続ける。
      }
    }
    if (activityOutcome.ok) {
      try {
        saveActivityCopy(scope, { response: activityOutcome.value, readAt: now.toISOString() });
      } catch {
        // 控えの保存に失敗しても、今回の表示は続ける。
      }
    }
  }

  const failure =
    (!overviewOutcome.ok && overviewOutcome.error) ||
    (!activityOutcome.ok && activityOutcome.error) ||
    undefined;
  const situation = failure === undefined ? undefined : backendUnavailableSituation(failure);

  // 静的描画専用の外枠のため、部品を関数として直接呼ぶ（フックは持たない）。
  const shell = (children: ReactNode): ReactElement =>
    ActivityDocumentShell({ state, snapshotLoaded, currentPath: "/activity", children });

  if (response === undefined) {
    // 活動も概要も読めず、控えも無い。切断の通知だけを文書で返す。
    const html = await renderActivityDocument(
      "アクティビティ | taktDash",
      shell(createElement(BackendUnavailableOver, { situation })),
    );
    return htmlResponse(html);
  }

  if (!overviewOutcome.ok && overviewCopy === undefined) {
    // 概要が読めず、検証済みの概要控えも無い。サーバー辞書を裏付けられない
    // ため、活動の行は出さず不通案内に縮退する。
    const html = await renderActivityDocument(
      "アクティビティ | taktDash",
      shell(createElement(BackendUnavailableOver, { situation })),
    );
    return htmlResponse(html);
  }

  // 候補の材料は、今回の応答が無ければ控えの応答から作る（発行はしない）。
  const serverNames = new Map(state.servers.map((server) => [server.serverId, server.name]));
  let snapshot: CandidateSnapshot | undefined;
  let snapshotFailed = false;
  try {
    snapshot = buildSnapshot(response, serverNames);
  } catch {
    snapshotFailed = true;
  }

  let snapshotRef: string | undefined;
  if (bothFresh) {
    // 両方を取得できた場合だけ新しい候補を発行し、控えと候補を依存ごと
    // 一括で確定する。容量へ収まらなければ控えも候補も残さない。
    try {
      snapshotRef = saveListingState(
        scope,
        {
          overview: { state, readAt: now.toISOString() },
          activity: { response, readAt: now.toISOString() },
        },
        snapshot,
      );
    } catch {
      snapshotFailed = true;
    }
  } else if (snapshot !== undefined) {
    // 片側だけの成功や両方の失敗では新規発行しない。表示中の候補表と一致する
    // 既発行の参照があれば、それだけを案内する。
    snapshotRef = findMatchingSnapshot(scope, snapshot);
  }

  // 条件の解決。kind と server はそのまま、プロジェクトは名前の集合へ直す。
  const kind = distinct(params.getAll("kind"));
  const server = params.has("server") ? distinct(params.getAll("server")) : undefined;
  const pidParams = distinct(params.getAll("pid"));
  const projectParams = distinct(params.getAll("project"));
  const selRef = params.get("sel") ?? undefined;

  const candidateByPid = new Map((snapshot?.projects ?? []).map((project) => [project.pid, project]));
  const selectedNames = new Set<string>(projectParams);
  const selectedPids = new Set<string>();
  let selectionRefForForm: string | undefined;

  // 候補側で選択集合の喪失が確認された印がある場合も、復元できない選択と
  // 同じ扱いにし、選び直しへの導線だけを出す。
  const selectionLost = selRef === undefined && params.has("selost");
  if (selRef !== undefined || selectionLost) {
    let selection: { namesByPid: Record<string, string>; extraNames: string[] } | undefined;
    if (selRef !== undefined) {
      try {
        const result = readSelection(scope, selRef);
        if (result.status === "ok") {
          selection = result.value;
        }
      } catch {
        selection = undefined;
      }
    }
    if (selection === undefined) {
      // 選択集合を復元できない。失効した参照を再取得の URL へ持ち越さず、
      // 選び直しへの導線だけを出す。
      const retry = new URLSearchParams();
      for (const value of kind) {
        retry.append("kind", value);
      }
      for (const value of server ?? []) {
        retry.append("server", value);
      }
      for (const value of projectParams) {
        retry.append("project", value);
      }
      for (const value of pidParams) {
        retry.append("pid", value);
      }
      const notice = createElement(
        "main",
        { className: "page" },
        createElement("h1", null, "アクティビティ"),
        createElement(
          "p",
          { className: "note" },
          "以前の選択を復元できません。プロジェクトを選び直してください。",
        ),
        snapshotRef !== undefined
          ? createElement(
              "p",
              null,
              createElement(
                "a",
                { href: pickerUrl(new URLSearchParams([["view", snapshotRef], ...retry])) },
                "プロジェクトを選び直す",
              ),
            )
          : createElement("p", null, createElement("a", { href: listingUrl(retry) }, "一覧へ戻る")),
      );
      return htmlResponse(await renderActivityDocument("アクティビティ | taktDash", shell(notice)));
    }
    for (const [pid, name] of Object.entries(selection.namesByPid)) {
      selectedPids.add(pid);
      selectedNames.add(name);
    }
    for (const name of selection.extraNames) {
      selectedNames.add(name);
    }
    selectionRefForForm = selRef;
  }

  for (const pid of pidParams) {
    const candidate = candidateByPid.get(pid);
    if (candidate !== undefined) {
      selectedPids.add(pid);
      selectedNames.add(candidate.name);
    }
  }

  // pid が多い選択は、URL に列挙せず選択集合の参照へ畳む。
  if (selRef === undefined && pidParams.length > MAX_LISTED_PIDS) {
    const namesByPid: Record<string, string> = {};
    for (const pid of pidParams) {
      const candidate = candidateByPid.get(pid);
      if (candidate !== undefined) {
        namesByPid[pid] = candidate.name;
      }
    }
    try {
      const ref = storeSelection(scope, { namesByPid, extraNames: projectParams });
      const canonical = new URLSearchParams();
      for (const value of kind) {
        canonical.append("kind", value);
      }
      for (const value of server ?? []) {
        canonical.append("server", value);
      }
      canonical.set("sel", ref);
      return new Response(null, {
        status: 303,
        headers: { location: listingUrl(canonical), "cache-control": "private, no-store" },
      });
    } catch {
      snapshotFailed = true;
    }
  }

  const hasProjectSelection =
    selRef !== undefined || pidParams.length > 0 || projectParams.length > 0;
  const filter: ActivityFilter = {
    ...(kind.length > 0 ? { kind } : {}),
    ...(hasProjectSelection ? { project: [...selectedNames] } : {}),
    ...(server !== undefined ? { server } : {}),
  };

  // 一覧フォームの候補。選択中を先に置き、最大6件まで列挙する。選択集合の
  // 参照で表されている場合は列挙せず、参照と件数で表す。
  const pickerParams = new URLSearchParams();
  if (snapshotRef !== undefined) {
    pickerParams.set("view", snapshotRef);
    for (const value of kind) {
      pickerParams.append("kind", value);
    }
    for (const value of server ?? []) {
      pickerParams.append("server", value);
    }
    for (const value of projectParams) {
      pickerParams.append("project", value);
    }
    for (const pid of selectedPids) {
      pickerParams.append("pid", pid);
    }
    if (selectionRefForForm !== undefined) {
      pickerParams.set("sel", selectionRefForForm);
    }
  }
  const options: ActivityProjectPicker["options"] = [];
  if (selectionRefForForm === undefined) {
    for (const project of snapshot?.projects ?? []) {
      if (selectedNames.has(project.name)) {
        options.push({ pid: project.pid, label: project.short, checked: true });
      }
    }
    for (const pid of pidParams) {
      if (!candidateByPid.has(pid)) {
        options.push({ pid, label: pid, checked: true });
      }
    }
    for (const project of snapshot?.projects ?? []) {
      if (!selectedNames.has(project.name) && options.length < MAX_LISTED_PIDS) {
        options.push({ pid: project.pid, label: project.short, checked: false });
      }
    }
  }
  // 候補を開く送信では、候補参照と、一覧が受け取った適用済み条件（旧 project・
  // 新 pid・種類・サーバー・選択参照）をそのままの並びでボタンの値に載せ、
  // フォームのチェック状態（未適用分）と混ぜない。
  const openParams = new URLSearchParams();
  if (snapshotRef !== undefined) {
    openParams.set("view", snapshotRef);
    const seenPairs = new Set<string>();
    for (const [key, value] of params.entries()) {
      if (key !== "kind" && key !== "server" && key !== "project" && key !== "pid" && key !== "sel") {
        continue;
      }
      const pair = `${key}=${value}`;
      if (seenPairs.has(pair)) {
        continue;
      }
      seenPairs.add(pair);
      openParams.append(key, value);
    }
  }
  const projectPicker: ActivityProjectPicker = {
    options: options.slice(0, MAX_LISTED_PIDS),
    href: snapshotRef !== undefined ? pickerUrl(pickerParams) : undefined,
    openParams: openParams.toString(),
    saveFailed: snapshotFailed,
    ...(selectionRefForForm !== undefined
      ? { selectionRef: selectionRefForForm, selectionCount: selectedNames.size }
      : {}),
  };

  const content = createElement(
    BackendUnavailableOver,
    { situation },
    createElement(ActivityContent, {
      state,
      response,
      now: readAt,
      filter,
      projectPicker,
      preSummarized: !activityFresh,
    }),
  );
  return htmlResponse(
    await renderActivityDocument("アクティビティ | taktDash", shell(content), ACTIVITY_CHANGES_SCRIPT),
  );
}

// アクティビティ専用通知の decoder。バージョン・種類・フィールド集合が
// すべて一致するフレームだけを受理し、それ以外（状態 JSON、型違い、
// 余分なフィールド）は無視する。通常用の状態復元とは分けて持つ。
// 受理した通知は短時間にまとめてから、現在の URL を文書として取り直し、
// 本文だけを差し替える。その際、フィルターフォームにある未適用の選択と
// キーボードフォーカスは差し替え後のフォームへ引き継ぐ。古い応答は捨て、
// 取得に失敗したら表示を保つ。
const ACTIVITY_CHANGES_SCRIPT = `(() => {
  var timer = 0;
  var sequence = 0;
  var controlKey = function (control) {
    var kind = control.type === "checkbox" || control.type === "radio" ? control.value : "";
    return control.name + "\\n" + kind;
  };
  var revalidate = function () {
    var ticket = ++sequence;
    fetch(location.href, { headers: { Accept: "text/html" } })
      .then(function (response) { return response.ok ? response.text() : null; })
      .then(function (html) {
        if (html === null || ticket !== sequence) { return; }
        var next = new DOMParser().parseFromString(html, "text/html");
        replaceBody(next);
      })
      .catch(function () {});
  };
  // 本文を差し替える前に、フィルターフォームの未適用の状態とフォーカスを
  //控えておき、差し替え後のフォームへ戻す。行や件数は新しい文書の値になる。
  var replaceBody = function (next) {
    var form = document.querySelector("form.activity-filter");
    var saved = [];
    var focusKey = null;
    if (form !== null) {
      var controls = form.querySelectorAll("input, select, textarea");
      for (var i = 0; i < controls.length; i++) {
        var control = controls[i];
        if (control.name === "") { continue; }
        saved.push({ key: controlKey(control), checked: control.checked, value: control.value });
        if (document.activeElement === control) { focusKey = controlKey(control); }
      }
    }
    var scrollY = window.scrollY;
    document.body.replaceWith(document.adoptNode(next.body));
    var nextForm = document.querySelector("form.activity-filter");
    if (nextForm !== null) {
      var nextControls = nextForm.querySelectorAll("input, select, textarea");
      for (var j = 0; j < nextControls.length; j++) {
        var nextControl = nextControls[j];
        for (var k = 0; k < saved.length; k++) {
          if (saved[k].key !== controlKey(nextControl)) { continue; }
          if (nextControl.type === "checkbox" || nextControl.type === "radio") {
            nextControl.checked = saved[k].checked;
          } else {
            nextControl.value = saved[k].value;
          }
          if (focusKey === saved[k].key) { nextControl.focus(); }
          break;
        }
      }
    }
    window.scrollTo(0, scrollY);
  };
  var source = new EventSource("/api/activity/changes/v1");
  source.addEventListener("message", function (event) {
    var value;
    try { value = JSON.parse(event.data); } catch (error) { return; }
    if (value === null || typeof value !== "object" || Array.isArray(value)) { return; }
    var keys = Object.keys(value);
    if (keys.length !== 2 || value.v !== 1 || value.type !== "activity-changed") { return; }
    window.clearTimeout(timer);
    timer = window.setTimeout(revalidate, 1000);
  });
})();`;
