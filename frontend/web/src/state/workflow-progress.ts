// workflow の定義グラフを主経路と枝に分類する純粋関数（issue #280）。
//
// 開始点から COMPLETE への最短経路を主経路とし、同着の場合は経路上の
// 規則番号列が辞書順で先のものを採る。主経路を除いた到達可能な残りは
// 無向の連結成分に分け、入口と出口が各1個で全メンバーが成分内を通って
// 出口へ届く成分だけを枝として確定する。それ以外と到達不能な step は
// 「そのほか」に置く。構造を確定できない定義は、理由を添えた線なしの
// 定義順一覧に縮退する。入力は変更しない。

export {
  projectCard,
  type CardEvidenceInput,
  type CardProjection,
  type CardRunStatus,
  type CardSection,
  type CardSectionState,
  type CardSnapshotInput,
  type CardStepEvidence,
  type CardTargetInput,
  type ProjectedBranch,
  type ProjectedWorkflowEdge,
  type WorkflowLayoutInput,
} from "./workflow-card-projection";

export type WorkflowRule = Readonly<{
  ruleIndex: number;
  next?: string;
  returnValue?: string;
}>;

export type WorkflowNode = Readonly<{
  id: string;
  name: string;
  kind: string;
  rules: readonly WorkflowRule[];
}>;

export type WorkflowGraph = Readonly<{
  definitionId: string;
  version: string;
  singleLevel: boolean;
  complete: boolean;
  startId: string | null;
  nodes: readonly WorkflowNode[];
}>;

export type WorkflowEdge = Readonly<{ from: string; to: string; ruleIndex: number }>;

export type WorkflowBranch = Readonly<{
  from: string;
  to: string;
  stepIds: readonly string[];
}>;

export type ClassifiedWorkflowLayout = Readonly<{
  kind: "classified";
  definitionId: string;
  version: string;
  stepNamesById: Readonly<Record<string, string>>;
  mainPath: readonly string[];
  selectedEdges: readonly WorkflowEdge[];
  directEdges: readonly WorkflowEdge[];
  branches: readonly WorkflowBranch[];
  otherStepIds: readonly string[];
}>;

export type FallbackWorkflowLayout = Readonly<{
  kind: "fallback";
  definitionId: string;
  version: string;
  stepNamesById: Readonly<Record<string, string>>;
  orderedStepIds: readonly string[];
  reason: string;
}>;

export type WorkflowLayout = ClassifiedWorkflowLayout | FallbackWorkflowLayout;

const COMPLETE = "COMPLETE";
const ABORT = "ABORT";
const KNOWN_KINDS = new Set(["agent", "system", "workflow_call"]);

function sortedRules(node: WorkflowNode): WorkflowRule[] {
  return [...node.rules].sort((a, b) => a.ruleIndex - b.ruleIndex);
}

function edgesFrom(nodeById: ReadonlyMap<string, WorkflowNode>, nodeId: string): WorkflowEdge[] {
  const node = nodeById.get(nodeId)!;
  const edges: WorkflowEdge[] = [];
  for (const rule of sortedRules(node)) {
    if (rule.next !== undefined) edges.push({ from: nodeId, to: rule.next, ruleIndex: rule.ruleIndex });
  }
  return edges;
}

type ValidatedGraph =
  | Readonly<{ ok: true; startId: string; nodeById: Map<string, WorkflowNode>; reachable: Set<string> }>
  | Readonly<{ ok: false; reason: string }>;

function validateGraph(graph: WorkflowGraph): ValidatedGraph {
  if (!graph.singleLevel) return { ok: false, reason: "単一階層を確認できない" };
  if (!graph.complete) return { ok: false, reason: "定義が不完全である" };
  if (graph.nodes.length === 0) return { ok: false, reason: "定義が空である" };

  const nodeById = new Map<string, WorkflowNode>();
  for (const node of graph.nodes) {
    if (nodeById.has(node.id)) return { ok: false, reason: "step IDが重複している" };
    if (node.id === COMPLETE || node.id === ABORT) {
      return { ok: false, reason: "step IDが予約終端と衝突している" };
    }
    nodeById.set(node.id, node);
  }
  if (graph.startId === null || graph.startId === undefined) {
    return { ok: false, reason: "開始IDが欠けている" };
  }
  const startId = graph.startId;
  if (!nodeById.has(startId)) return { ok: false, reason: "開始IDが未知である" };

  const reachable = new Set<string>([startId]);
  const queue: string[] = [startId];
  for (let head = 0; head < queue.length; head += 1) {
    const node = nodeById.get(queue[head]!)!;
    for (const rule of node.rules) {
      if (rule.next !== undefined && nodeById.has(rule.next) && !reachable.has(rule.next)) {
        reachable.add(rule.next);
        queue.push(rule.next);
      }
    }
  }

  for (const id of reachable) {
    const node = nodeById.get(id)!;
    if (!KNOWN_KINDS.has(node.kind)) return { ok: false, reason: "意味を確定できないkindがある" };
    const seenRuleIndexes = new Set<number>();
    for (const rule of node.rules) {
      if (seenRuleIndexes.has(rule.ruleIndex)) return { ok: false, reason: "到達可能なstepの規則番号が重複している" };
      seenRuleIndexes.add(rule.ruleIndex);
      if (rule.returnValue !== undefined) return { ok: false, reason: "到達可能なstepに未対応の規則形がある" };
      if (rule.next === undefined) return { ok: false, reason: "到達可能なstepに行き先のない規則がある" };
      if (rule.next !== COMPLETE && rule.next !== ABORT && !nodeById.has(rule.next)) {
        return { ok: false, reason: "到達可能なstepに未知の行き先がある" };
      }
    }
  }
  return { ok: true, startId, nodeById, reachable };
}

function findShortestCompletePath(
  startId: string,
  nodeById: ReadonlyMap<string, WorkflowNode>,
): WorkflowEdge[] | null {
  type Parent = { from: string; ruleIndex: number };
  const parent = new Map<string, Parent>();
  const visited = new Set<string>([startId]);
  const bfsQueue: string[] = [startId];
  let selectedEdges: WorkflowEdge[] | null = null;

  for (let head = 0; head < bfsQueue.length; head += 1) {
    const current = bfsQueue[head]!;
    for (const edge of edgesFrom(nodeById, current)) {
      if (edge.to === ABORT) continue;
      if (edge.to === COMPLETE) {
        if (selectedEdges === null) {
          const pathEdges: WorkflowEdge[] = [];
          let cursor = current;
          while (cursor !== startId) {
            const p = parent.get(cursor)!;
            pathEdges.unshift({ from: p.from, to: cursor, ruleIndex: p.ruleIndex });
            cursor = p.from;
          }
          pathEdges.push(edge);
          selectedEdges = pathEdges;
        }
        continue;
      }
      if (!visited.has(edge.to)) {
        visited.add(edge.to);
        parent.set(edge.to, { from: current, ruleIndex: edge.ruleIndex });
        bfsQueue.push(edge.to);
      }
    }
  }
  return selectedEdges;
}

function undirectedComponents(
  remaining: readonly string[],
  nodeById: ReadonlyMap<string, WorkflowNode>,
): string[][] {
  const remainingSet = new Set(remaining);
  const undirected = new Map<string, Set<string>>();
  for (const id of remaining) undirected.set(id, new Set());
  for (const id of remaining) {
    for (const edge of edgesFrom(nodeById, id)) {
      if (remainingSet.has(edge.to)) {
        undirected.get(id)!.add(edge.to);
        undirected.get(edge.to)!.add(id);
      }
    }
  }
  const components: string[][] = [];
  const seen = new Set<string>();
  for (const id of remaining) {
    if (seen.has(id)) continue;
    const component: string[] = [];
    const stack: string[] = [id];
    seen.add(id);
    while (stack.length > 0) {
      const cur = stack.pop()!;
      component.push(cur);
      for (const neighbor of undirected.get(cur)!) {
        if (!seen.has(neighbor)) {
          seen.add(neighbor);
          stack.push(neighbor);
        }
      }
    }
    components.push(component);
  }
  return components;
}

function canReachExit(
  member: string,
  componentSet: ReadonlySet<string>,
  exitTo: string,
  nodeById: ReadonlyMap<string, WorkflowNode>,
): boolean {
  const seen = new Set<string>([member]);
  const stack: string[] = [member];
  while (stack.length > 0) {
    const cur = stack.pop()!;
    for (const edge of edgesFrom(nodeById, cur)) {
      if (edge.to === exitTo) return true;
      if (componentSet.has(edge.to) && !seen.has(edge.to)) {
        seen.add(edge.to);
        stack.push(edge.to);
      }
    }
  }
  return false;
}

function partitionBranches(
  graph: WorkflowGraph,
  mainPath: readonly string[],
  reachable: ReadonlySet<string>,
  nodeById: ReadonlyMap<string, WorkflowNode>,
): { branches: WorkflowBranch[]; otherStepIds: string[] } {
  const mainSet = new Set(mainPath);
  const definitionOrder = new Map(graph.nodes.map((node, index) => [node.id, index] as const));
  const byDefinitionOrder = (a: string, b: string) =>
    (definitionOrder.get(a) ?? 0) - (definitionOrder.get(b) ?? 0);

  const remaining = graph.nodes.map((n) => n.id).filter((id) => reachable.has(id) && !mainSet.has(id));
  const otherIds = new Set<string>(graph.nodes.filter((n) => !reachable.has(n.id)).map((n) => n.id));
  const branchGroups = new Map<string, { from: string; to: string; stepIds: string[] }>();

  for (const component of undirectedComponents(remaining, nodeById)) {
    const componentSet = new Set(component);
    const entries = new Set<string>();
    const exits = new Set<string>();
    for (const node of graph.nodes) {
      if (!mainSet.has(node.id)) continue;
      for (const edge of edgesFrom(nodeById, node.id)) {
        if (componentSet.has(edge.to)) entries.add(node.id);
      }
    }
    for (const id of component) {
      for (const edge of edgesFrom(nodeById, id)) {
        if (edge.to !== ABORT && (mainSet.has(edge.to) || edge.to === COMPLETE)) exits.add(edge.to);
      }
    }
    const isBranch =
      entries.size === 1 &&
      exits.size === 1 &&
      component.every((member) => canReachExit(member, componentSet, [...exits][0]!, nodeById));
    if (!isBranch) {
      for (const id of component) otherIds.add(id);
      continue;
    }
    const from = [...entries][0]!;
    const to = [...exits][0]!;
    // NUL を含む ID 同士でも衝突しないよう、配列の JSON 表現をキーにする。
    const key = JSON.stringify([from, to]);
    const existing = branchGroups.get(key);
    if (existing) existing.stepIds.push(...component);
    else branchGroups.set(key, { from, to, stepIds: [...component] });
  }

  const mainIndex = new Map(mainPath.map((id, index) => [id, index] as const));
  const branches: WorkflowBranch[] = [...branchGroups.values()]
    .map((group) => ({ from: group.from, to: group.to, stepIds: [...group.stepIds].sort(byDefinitionOrder) }))
    .sort((a, b) => {
      const fromOrder = (mainIndex.get(a.from) ?? 0) - (mainIndex.get(b.from) ?? 0);
      if (fromOrder !== 0) return fromOrder;
      const toOrderA = a.to === COMPLETE ? mainPath.length : (mainIndex.get(a.to) ?? 0);
      const toOrderB = b.to === COMPLETE ? mainPath.length : (mainIndex.get(b.to) ?? 0);
      return toOrderA !== toOrderB ? toOrderA - toOrderB : byDefinitionOrder(a.stepIds[0]!, b.stepIds[0]!);
    });

  return { branches, otherStepIds: [...otherIds].sort(byDefinitionOrder) };
}

export function classifyWorkflow(graph: WorkflowGraph): WorkflowLayout {
  // 表示名（node.name）を本番の投影へ伝えるため、分類結果にも ID と名前の対応を残す。
  const stepNamesById: Readonly<Record<string, string>> = Object.fromEntries(
    graph.nodes.map((node) => [node.id, node.name] as const),
  );
  const fallback = (reason: string): FallbackWorkflowLayout => ({
    kind: "fallback",
    definitionId: graph.definitionId,
    version: graph.version,
    stepNamesById,
    orderedStepIds: graph.nodes.map((node) => node.id),
    reason,
  });

  const validated = validateGraph(graph);
  if (!validated.ok) return fallback(validated.reason);
  const { startId, nodeById, reachable } = validated;

  const selectedEdges = findShortestCompletePath(startId, nodeById);
  if (selectedEdges === null) return fallback("COMPLETEに到達できない");

  const mainPath: string[] = selectedEdges.map((edge) => edge.from);
  const mainSet = new Set(mainPath);
  const directEdges: WorkflowEdge[] = [];
  for (const node of graph.nodes) {
    if (!mainSet.has(node.id)) continue;
    for (const edge of edgesFrom(nodeById, node.id)) {
      if (edge.to !== ABORT && (mainSet.has(edge.to) || edge.to === COMPLETE)) directEdges.push(edge);
    }
  }

  const { branches, otherStepIds } = partitionBranches(graph, mainPath, reachable, nodeById);
  return {
    kind: "classified",
    definitionId: graph.definitionId,
    version: graph.version,
    stepNamesById,
    mainPath,
    selectedEdges,
    directEdges,
    branches,
    otherStepIds,
  };
}
