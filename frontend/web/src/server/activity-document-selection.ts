// 一覧 URL の条件と、候補スナップショットに対する選択の解決（#79）。
//
// kind・server はそのまま、project は正式名の集合へ、pid は候補スナップショットの
// 選択値へ直す。選択集合の参照は、復元できない場合に失効として呼び出し側へ返す。
import type { ActivityProjectPicker } from "@/src/components/activity-content";
import type { ActivityFilter } from "@/src/state/activity";
import {
  readSelection,
  storeSelection,
  type CandidateSnapshot,
} from "@/src/state/activity-views";

export const MAX_LISTED_PIDS = 6;

const distinct = (values: readonly string[]): string[] => [...new Set(values)];

export type ActivityQuery = {
  kind: string[];
  server: string[] | undefined;
  pidParams: string[];
  projectParams: string[];
  selRef: string | undefined;
};

/** 一覧 URL から条件を取り出す。server の空値と未指定を区別し、重複はまとめる。 */
export function readActivityQuery(params: URLSearchParams): ActivityQuery {
  return {
    kind: distinct(params.getAll("kind")),
    server: params.has("server") ? distinct(params.getAll("server")) : undefined,
    pidParams: distinct(params.getAll("pid")),
    projectParams: distinct(params.getAll("project")),
    selRef: params.get("sel") ?? undefined,
  };
}

export type SelectionResolution = {
  selectedNames: Set<string>;
  selectedPids: Set<string>;
  selectionRefForForm: string | undefined;
  lost: boolean;
};

/** URL と選択集合の参照から、表示に使う正式名と pid の集合を作る。 */
export function resolveSelection(
  scope: string,
  query: ActivityQuery,
  candidateByPid: ReadonlyMap<string, { name: string }>,
  params: URLSearchParams,
): SelectionResolution {
  const selectedNames = new Set<string>(query.projectParams);
  const selectedPids = new Set<string>();
  let selectionRefForForm: string | undefined;
  const selectionLost = query.selRef === undefined && params.has("selost");
  let lost = false;
  if (query.selRef !== undefined || selectionLost) {
    const selection = query.selRef === undefined ? undefined : readSelectionOrUndefined(scope, query.selRef);
    if (selection === undefined) {
      lost = true;
    } else {
      for (const [pid, name] of Object.entries(selection.namesByPid)) {
        selectedPids.add(pid);
        selectedNames.add(name);
      }
      for (const name of selection.extraNames) {
        selectedNames.add(name);
      }
      selectionRefForForm = query.selRef;
    }
  }
  for (const pid of query.pidParams) {
    const candidate = candidateByPid.get(pid);
    if (candidate !== undefined) {
      selectedPids.add(pid);
      selectedNames.add(candidate.name);
    }
  }
  return { selectedNames, selectedPids, selectionRefForForm, lost };
}

function readSelectionOrUndefined(scope: string, ref: string) {
  try {
    const result = readSelection(scope, ref);
    return result.status === "ok" ? result.value : undefined;
  } catch {
    return undefined;
  }
}

/** 多数の pid を URL に列挙せず、選択集合の参照へ畳んだ 303 の宛先を返す。 */
export function foldLargeSelection(
  scope: string,
  query: ActivityQuery,
  candidateByPid: ReadonlyMap<string, { name: string }>,
): { location?: string; failed: boolean } {
  if (query.selRef !== undefined || query.pidParams.length <= MAX_LISTED_PIDS) {
    return { failed: false };
  }
  const namesByPid: Record<string, string> = {};
  for (const pid of query.pidParams) {
    const candidate = candidateByPid.get(pid);
    if (candidate !== undefined) {
      namesByPid[pid] = candidate.name;
    }
  }
  try {
    const ref = storeSelection(scope, { namesByPid, extraNames: query.projectParams });
    const canonical = new URLSearchParams();
    for (const value of query.kind) {
      canonical.append("kind", value);
    }
    for (const value of query.server ?? []) {
      canonical.append("server", value);
    }
    canonical.set("sel", ref);
    return { location: listingUrl(canonical), failed: false };
  } catch {
    return { failed: true };
  }
}

export function buildFilter(query: ActivityQuery, selectedNames: ReadonlySet<string>): ActivityFilter {
  const hasProjectSelection =
    query.selRef !== undefined || query.pidParams.length > 0 || query.projectParams.length > 0;
  return {
    ...(query.kind.length > 0 ? { kind: query.kind } : {}),
    ...(hasProjectSelection ? { project: [...selectedNames] } : {}),
    ...(query.server !== undefined ? { server: query.server } : {}),
  };
}

/** 一覧フォームに列挙する候補。選択中を先に置き、最大 6 件までにする。 */
export function buildPickerOptions(
  query: ActivityQuery,
  snapshot: CandidateSnapshot | undefined,
  candidateByPid: ReadonlyMap<string, { name: string }>,
  selectedNames: ReadonlySet<string>,
  selectionRefForForm: string | undefined,
): ActivityProjectPicker["options"] {
  const options: ActivityProjectPicker["options"] = [];
  if (selectionRefForForm !== undefined) {
    return options;
  }
  for (const project of snapshot?.projects ?? []) {
    if (selectedNames.has(project.name)) {
      options.push({ pid: project.pid, label: project.short, checked: true });
    }
  }
  for (const pid of query.pidParams) {
    if (!candidateByPid.has(pid)) {
      options.push({ pid, label: pid, checked: true });
    }
  }
  for (const project of snapshot?.projects ?? []) {
    if (!selectedNames.has(project.name) && options.length < MAX_LISTED_PIDS) {
      options.push({ pid: project.pid, label: project.short, checked: false });
    }
  }
  return options.slice(0, MAX_LISTED_PIDS);
}

export function pickerHref(params: URLSearchParams): string {
  return `/activity/projects?${params.toString()}`;
}

export function listingUrl(params: URLSearchParams): string {
  const query = params.toString();
  return query === "" ? "/activity" : `/activity?${query}`;
}

/** 候補画面を開く送信へ、候補参照と適用済み条件をそのままの並びで載せる。 */
export function buildOpenParams(params: URLSearchParams, snapshotRef: string | undefined): string {
  if (snapshotRef === undefined) {
    return "";
  }
  const openParams = new URLSearchParams();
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
  return openParams.toString();
}

export function buildPickerParams(
  query: ActivityQuery,
  snapshotRef: string,
  selectedPids: ReadonlySet<string>,
  selectionRefForForm: string | undefined,
): URLSearchParams {
  const pickerParams = new URLSearchParams();
  pickerParams.set("view", snapshotRef);
  for (const value of query.kind) {
    pickerParams.append("kind", value);
  }
  for (const value of query.server ?? []) {
    pickerParams.append("server", value);
  }
  for (const value of query.projectParams) {
    pickerParams.append("project", value);
  }
  for (const pid of selectedPids) {
    pickerParams.append("pid", pid);
  }
  if (selectionRefForForm !== undefined) {
    pickerParams.set("sel", selectionRefForForm);
  }
  return pickerParams;
}
