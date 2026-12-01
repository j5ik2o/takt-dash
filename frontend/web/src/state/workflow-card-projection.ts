// カードへの表示投影（issue #280 の2段目）。
//
// 分類結果と、対象 run の実行記録のスナップショットを照合できた場合だけ
// 段階・回数・通過を出す。照合は run ID、定義 ID と版、呼出経路のすべてが
// 双方で既知で一致することが条件で、値が欠けた同士を一致とは扱わない。
// 照合できない場合は、カード自身の現在名と run 状態だけを残す。
// 現在時刻の取得、副作用、共有状態は持たず、入力は変更しない。

import type { WorkflowBranch, WorkflowEdge } from "./workflow-progress";

export type CardRunStatus = "running" | "completed" | "failed" | "aborted";

export type WorkflowLayoutInput = Readonly<{
  kind: "classified" | "fallback";
  definitionId?: string;
  version?: string;
  stepNamesById?: Readonly<Record<string, string>>;
  mainPath?: readonly string[];
  selectedEdges?: readonly WorkflowEdge[];
  directEdges?: readonly WorkflowEdge[];
  branches?: readonly WorkflowBranch[];
  otherStepIds?: readonly string[];
  orderedStepIds?: readonly string[];
  reason?: string;
}>;

export type CardStepEvidence = Readonly<{
  latestExecution: number;
  result?: Readonly<{ execution: number; outcome: "completed" | "failed" | "aborted" }>;
}>;

export type CardSnapshotInput = Readonly<{
  runId?: string;
  callPath?: readonly string[];
  definitionId?: string;
  version?: string;
  current?: Readonly<{ stepId: string; execution?: number }>;
  stopStepId?: string;
  counts?: Readonly<{ complete: boolean; byStepId: Readonly<Partial<Record<string, number>>> }>;
  remoteCurrentCount?: Readonly<{ stepId: string; count: number }>;
  steps?: Readonly<Record<string, CardStepEvidence>>;
  transitions?: Readonly<{
    complete: boolean;
    passages: readonly (WorkflowEdge & Readonly<{ count: number }>)[];
  }>;
  arrivalTransition?: WorkflowEdge & Readonly<{ toExecution: number }>;
}>;

export type CardTargetInput = Readonly<{
  runId?: string;
  callPath?: readonly string[];
  currentName?: string;
  runStatus: CardRunStatus;
  iteration?: number;
}>;

export type CardEvidenceInput = Readonly<{
  card: CardTargetInput;
  snapshot?: CardSnapshotInput;
}>;

export type CardSectionState =
  | "running"
  | "completed"
  | "failed"
  | "aborted"
  | "unreached"
  | "skipped"
  | "reached-unknown"
  | "unknown";

export type CardSection = Readonly<{
  stepId: string;
  name: string;
  state: CardSectionState;
  count?: number;
  description: string;
}>;

export type ProjectedWorkflowEdge = WorkflowEdge &
  Readonly<{ passageCount?: number; lineStyle?: "solid" | "dotted" }>;

export type ProjectedBranch = Readonly<{
  from: string;
  to: string;
  totalCount?: number;
  description: string;
}>;

export type CardProjection = Readonly<{
  currentName?: string;
  runStatus: CardRunStatus;
  stage?: Readonly<{ index: number; total: number }>;
  sections: readonly CardSection[];
  edges: readonly ProjectedWorkflowEdge[];
  branches: readonly ProjectedBranch[];
  terminal?: "COMPLETE" | "ABORT";
  description: string;
}>;

const ABORT = "ABORT";

const RUN_STATUS_LABEL: Record<CardRunStatus, string> = {
  running: "実行中",
  completed: "完了",
  failed: "失敗",
  aborted: "中止",
};

const SECTION_MARK: Record<CardSectionState, string> = {
  running: "▶ 実行中",
  completed: "✓ 完了",
  failed: "× 失敗",
  aborted: "■ 中止",
  unreached: "○ 未到達",
  skipped: "— 通らなかった",
  "reached-unknown": "到達済み・結果不明",
  unknown: "記録なし",
};

function sameCallPath(
  left: readonly string[] | undefined,
  right: readonly string[] | undefined,
): boolean {
  if (left === undefined || right === undefined) return false;
  if (left.length !== right.length) return false;
  return left.every((value, index) => value === right[index]);
}

// 区切り文字の衝突を避けるため、配列の JSON 表現をキーにする。
const edgeKey = (edge: WorkflowEdge): string =>
  JSON.stringify([edge.from, edge.to, edge.ruleIndex]);

const ownValue = <T>(record: Readonly<Record<string, T>> | undefined, key: string): T | undefined =>
  record !== undefined && Object.hasOwn(record, key) ? record[key] : undefined;

function textOnlyProjection(card: CardTargetInput, statusLabel: string): CardProjection {
  const projection: {
    currentName?: string;
    runStatus: CardRunStatus;
    sections: readonly CardSection[];
    edges: readonly ProjectedWorkflowEdge[];
    branches: readonly ProjectedBranch[];
    description: string;
  } = {
    runStatus: card.runStatus,
    sections: [],
    edges: [],
    branches: [],
    description: card.currentName !== undefined ? `${card.currentName} ${statusLabel}` : statusLabel,
  };
  if (card.currentName !== undefined) projection.currentName = card.currentName;
  return projection;
}

function isSnapshotMatched(
  layout: WorkflowLayoutInput,
  card: CardTargetInput,
  snapshot: CardSnapshotInput,
): boolean {
  return (
    card.runId !== undefined &&
    snapshot.runId !== undefined &&
    card.runId === snapshot.runId &&
    layout.definitionId !== undefined &&
    snapshot.definitionId !== undefined &&
    layout.definitionId === snapshot.definitionId &&
    layout.version !== undefined &&
    snapshot.version !== undefined &&
    layout.version === snapshot.version &&
    sameCallPath(card.callPath, snapshot.callPath)
  );
}

function countForStep(snapshot: CardSnapshotInput, stepId: string): number | undefined {
  const counts = snapshot.counts;
  if (counts !== undefined) {
    const explicit = ownValue(counts.byStepId, stepId);
    if (explicit !== undefined) return explicit;
  }
  const remote = snapshot.remoteCurrentCount;
  const current = snapshot.current;
  if (
    remote !== undefined &&
    current !== undefined &&
    remote.stepId === stepId &&
    current.stepId === stepId &&
    remote.count > 0
  ) {
    return remote.count;
  }
  if (counts !== undefined && counts.complete) return 0;
  return undefined;
}

function resolveSectionState(
  card: CardTargetInput,
  snapshot: CardSnapshotInput,
  branchOfCurrent: WorkflowBranch | undefined,
  stepId: string,
  count: number | undefined,
): CardSectionState {
  if (
    (card.runStatus === "failed" || card.runStatus === "aborted") &&
    snapshot.stopStepId !== undefined &&
    snapshot.stopStepId === stepId
  ) {
    return card.runStatus;
  }
  const isCurrent = snapshot.current !== undefined && snapshot.current.stepId === stepId;
  const isBranchOrigin = branchOfCurrent !== undefined && branchOfCurrent.from === stepId;
  if (card.runStatus === "running" && (isCurrent || isBranchOrigin)) return "running";
  const info = ownValue(snapshot.steps, stepId);
  if (info !== undefined && info.result !== undefined && info.result.execution === info.latestExecution) {
    return info.result.outcome;
  }
  if (count !== undefined) {
    if (count > 0) return "reached-unknown";
    return card.runStatus === "running" ? "unreached" : "skipped";
  }
  if (info !== undefined) return "reached-unknown";
  return "unknown";
}

function projectEdges(layout: WorkflowLayoutInput, snapshot: CardSnapshotInput): ProjectedWorkflowEdge[] {
  const edges: ProjectedWorkflowEdge[] = [];
  const seenEdges = new Set<string>();
  const passageByKey = new Map<string, number>();
  if (snapshot.transitions !== undefined) {
    for (const passage of snapshot.transitions.passages) {
      passageByKey.set(edgeKey(passage), passage.count);
    }
  }
  const candidates: WorkflowEdge[] = [...(layout.directEdges ?? []), ...(layout.selectedEdges ?? [])];
  for (const candidate of candidates) {
    if (candidate.to === ABORT) continue;
    const key = edgeKey(candidate);
    if (seenEdges.has(key)) continue;
    seenEdges.add(key);
    const projected: {
      from: string;
      to: string;
      ruleIndex: number;
      passageCount?: number;
      lineStyle?: "solid" | "dotted";
    } = { from: candidate.from, to: candidate.to, ruleIndex: candidate.ruleIndex };
    if (snapshot.transitions !== undefined) {
      const passage = passageByKey.get(key);
      if (passage !== undefined) {
        projected.passageCount = passage;
        projected.lineStyle = passage > 0 ? "solid" : "dotted";
      } else if (snapshot.transitions.complete) {
        projected.passageCount = 0;
        projected.lineStyle = "dotted";
      }
    }
    edges.push(projected);
  }
  return edges;
}

function projectBranches(
  layoutBranches: readonly WorkflowBranch[],
  snapshot: CardSnapshotInput,
): ProjectedBranch[] {
  return layoutBranches.map((branch) => {
    // counts が未定義でも、remoteCurrentCount などから全メンバーの回数が
    // 分かる枝は合計する。1つでも不明なら合計は出さない。
    let total: number | undefined;
    let sum = 0;
    let allKnown = true;
    for (const stepId of branch.stepIds) {
      const count = countForStep(snapshot, stepId);
      if (count === undefined) {
        allKnown = false;
        break;
      }
      sum += count;
    }
    if (allKnown) total = sum;
    const projected: { from: string; to: string; totalCount?: number; description: string } = {
      from: branch.from,
      to: branch.to,
      description: total !== undefined ? `枝の step 実行 計 ${total} 回` : "枝の step 実行 回数不明",
    };
    if (total !== undefined) projected.totalCount = total;
    return projected;
  });
}

function resolveStage(
  isClassified: boolean,
  runStatus: CardRunStatus,
  current: CardSnapshotInput["current"],
  mainPath: readonly string[],
  mainIndex: ReadonlyMap<string, number>,
  branchOfCurrent: WorkflowBranch | undefined,
): { index: number; total: number } | undefined {
  if (!isClassified || runStatus !== "running" || current === undefined) return undefined;
  if (mainIndex.has(current.stepId)) {
    return { index: mainIndex.get(current.stepId)! + 1, total: mainPath.length };
  }
  if (branchOfCurrent !== undefined && mainIndex.has(branchOfCurrent.from)) {
    return { index: mainIndex.get(branchOfCurrent.from)! + 1, total: mainPath.length };
  }
  return undefined;
}

export function projectCard(
  layout: WorkflowLayoutInput | null,
  evidence: CardEvidenceInput,
): CardProjection {
  const { card, snapshot } = evidence;
  const statusLabel = RUN_STATUS_LABEL[card.runStatus];
  if (layout === null || layout === undefined || snapshot === undefined || !isSnapshotMatched(layout, card, snapshot)) {
    return textOnlyProjection(card, statusLabel);
  }

  const names = layout.stepNamesById;
  const nameOf = (stepId: string): string => ownValue(names, stepId) ?? stepId;
  const isClassified = layout.kind === "classified";
  const mainPath: readonly string[] = isClassified ? (layout.mainPath ?? []) : [];
  const mainIndex = new Map(mainPath.map((id, index) => [id, index] as const));
  const layoutBranches: readonly WorkflowBranch[] = isClassified ? (layout.branches ?? []) : [];
  const sectionIds: readonly string[] = isClassified ? mainPath : (layout.orderedStepIds ?? []);
  const current = snapshot.current;
  const currentName = current !== undefined ? nameOf(current.stepId) : card.currentName;
  const branchOfCurrent =
    current !== undefined && !mainIndex.has(current.stepId)
      ? layoutBranches.find((branch) => branch.stepIds.includes(current.stepId))
      : undefined;

  const sections: CardSection[] = sectionIds.map((stepId) => {
    const count = countForStep(snapshot, stepId);
    const state = resolveSectionState(card, snapshot, branchOfCurrent, stepId, count);
    const name = nameOf(stepId);
    let description = `${name} ${SECTION_MARK[state]}`;
    if (count !== undefined) {
      description += state === "running" ? ` ${count} 回目` : ` ${count} 回`;
    } else if (state === "running") {
      description += " 回数不明";
    }
    return count !== undefined
      ? { stepId, name, state, count, description }
      : { stepId, name, state, description };
  });

  const stage = resolveStage(isClassified, card.runStatus, current, mainPath, mainIndex, branchOfCurrent);
  const arrival = snapshot.arrivalTransition;
  const returned =
    arrival !== undefined &&
    current !== undefined &&
    current.execution !== undefined &&
    arrival.to === current.stepId &&
    arrival.toExecution === current.execution;

  const parts: string[] = [];
  if (!isClassified) parts.push("経路不明");
  if (stage !== undefined) parts.push(`${stage.total} 段階中 ${stage.index} つ目`);
  parts.push(currentName !== undefined ? `${currentName} ${statusLabel}` : statusLabel);
  if (returned) parts.push(`${nameOf(arrival!.from)} から戻った`);

  const projection: {
    currentName?: string;
    runStatus: CardRunStatus;
    stage?: { index: number; total: number };
    sections: readonly CardSection[];
    edges: readonly ProjectedWorkflowEdge[];
    branches: readonly ProjectedBranch[];
    terminal?: "COMPLETE" | "ABORT";
    description: string;
  } = {
    runStatus: card.runStatus,
    sections,
    edges: isClassified ? projectEdges(layout, snapshot) : [],
    branches: isClassified ? projectBranches(layoutBranches, snapshot) : [],
    description: parts.join("、"),
  };
  if (currentName !== undefined) projection.currentName = currentName;
  if (stage !== undefined) projection.stage = stage;
  if (card.runStatus === "completed") projection.terminal = "COMPLETE";
  else if (card.runStatus === "aborted") projection.terminal = "ABORT";
  return projection;
}
