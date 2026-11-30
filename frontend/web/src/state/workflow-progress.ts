// workflow の定義グラフを主経路と枝に分類する純粋関数（issue #280）。
//
// 開始点から COMPLETE への最短経路を主経路とし、同着の場合は経路上の
// 規則番号列が辞書順で先のものを採る。主経路を除いた到達可能な残りは
// 無向の連結成分に分け、入口と出口が各1個で全メンバーが成分内を通って
// 出口へ届く成分だけを枝として確定する。それ以外と到達不能な step は
// 「そのほか」に置く。構造を確定できない定義は、理由を添えた線なしの
// 定義順一覧に縮退する。入力は変更しない。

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

export function classifyWorkflow(graph: WorkflowGraph): WorkflowLayout {
  const fallback = (reason: string): FallbackWorkflowLayout => ({
    kind: "fallback",
    definitionId: graph.definitionId,
    version: graph.version,
    orderedStepIds: graph.nodes.map((node) => node.id),
    reason,
  });

  if (!graph.singleLevel) return fallback("単一階層を確認できない");
  if (!graph.complete) return fallback("定義が不完全である");
  if (graph.nodes.length === 0) return fallback("定義が空である");

  const nodeById = new Map<string, WorkflowNode>();
  for (const node of graph.nodes) {
    if (nodeById.has(node.id)) return fallback("step IDが重複している");
    if (node.id === COMPLETE || node.id === ABORT) {
      return fallback("step IDが予約終端と衝突している");
    }
    nodeById.set(node.id, node);
  }

  if (graph.startId === null || graph.startId === undefined) {
    return fallback("開始IDが欠けている");
  }
  const startId = graph.startId;
  if (!nodeById.has(startId)) return fallback("開始IDが未知である");

  // 開始点から到達できるノードの集合。到達不能なノードの未知形は
  // 縮退の理由にせず、そのほかに置くためにここでは辿るだけにする。
  const reachable = new Set<string>([startId]);
  {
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
  }

  // 到達可能なノードだけを検証する。
  for (const id of reachable) {
    const node = nodeById.get(id)!;
    if (!KNOWN_KINDS.has(node.kind)) return fallback("意味を確定できないkindがある");
    const seenRuleIndexes = new Set<number>();
    for (const rule of node.rules) {
      if (seenRuleIndexes.has(rule.ruleIndex)) {
        return fallback("到達可能なstepの規則番号が重複している");
      }
      seenRuleIndexes.add(rule.ruleIndex);
      if (rule.returnValue !== undefined) {
        return fallback("到達可能なstepに未対応の規則形がある");
      }
      if (rule.next === undefined) {
        return fallback("到達可能なstepに行き先のない規則がある");
      }
      if (rule.next !== COMPLETE && rule.next !== ABORT && !nodeById.has(rule.next)) {
        return fallback("到達可能なstepに未知の行き先がある");
      }
    }
  }

  // 幅優先で最短の COMPLETE 経路を探す。キューは到達した規則番号列の
  // 辞書順に並ぶため、最初に見つけた COMPLETE が同着順でも先になる。
  // 経路が決まった後も、枝の到達集合を取りこぼさないよう探索は続ける。
  type Parent = { from: string; ruleIndex: number };
  const parent = new Map<string, Parent>();
  const visited = new Set<string>([startId]);
  const bfsQueue: string[] = [startId];
  let selectedEdges: WorkflowEdge[] | null = null;

  const edgesTo = (nodeId: string): WorkflowEdge[] => {
    const node = nodeById.get(nodeId)!;
    const edges: WorkflowEdge[] = [];
    for (const rule of sortedRules(node)) {
      if (rule.next !== undefined) edges.push({ from: nodeId, to: rule.next, ruleIndex: rule.ruleIndex });
    }
    return edges;
  };

  for (let head = 0; head < bfsQueue.length; head += 1) {
    const current = bfsQueue[head]!;
    for (const edge of edgesTo(current)) {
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

  if (selectedEdges === null) return fallback("COMPLETEに到達できない");

  const mainPath: string[] = selectedEdges.map((edge) => edge.from);
  const mainSet = new Set(mainPath);

  // 主経路間の直接辺は、採用した辺以外も同宛先の別番号を含めて保持する。
  const directEdges: WorkflowEdge[] = [];
  for (const node of graph.nodes) {
    if (!mainSet.has(node.id)) continue;
    for (const edge of edgesTo(node.id)) {
      if (edge.to === ABORT) continue;
      if (mainSet.has(edge.to) || edge.to === COMPLETE) directEdges.push(edge);
    }
  }

  // 残りの到達可能なノードを無向の連結成分に分ける。
  const remaining = graph.nodes.map((n) => n.id).filter((id) => reachable.has(id) && !mainSet.has(id));
  const remainingSet = new Set(remaining);
  const undirected = new Map<string, Set<string>>();
  for (const id of remaining) undirected.set(id, new Set());
  for (const id of remaining) {
    for (const edge of edgesTo(id)) {
      if (remainingSet.has(edge.to)) {
        undirected.get(id)!.add(edge.to);
        undirected.get(edge.to)!.add(id);
      }
    }
  }

  const definitionOrder = new Map(graph.nodes.map((node, index) => [node.id, index] as const));
  const byDefinitionOrder = (a: string, b: string) =>
    (definitionOrder.get(a) ?? 0) - (definitionOrder.get(b) ?? 0);

  const components: string[][] = [];
  const seenComponent = new Set<string>();
  for (const id of remaining) {
    if (seenComponent.has(id)) continue;
    const component: string[] = [];
    const stack: string[] = [id];
    seenComponent.add(id);
    while (stack.length > 0) {
      const cur = stack.pop()!;
      component.push(cur);
      for (const neighbor of undirected.get(cur)!) {
        if (!seenComponent.has(neighbor)) {
          seenComponent.add(neighbor);
          stack.push(neighbor);
        }
      }
    }
    components.push(component);
  }

  // 成分内を通って出口へ届くかを、メンバーごとに有向辺で確かめる。
  const canReachExit = (member: string, componentSet: Set<string>, exitTo: string): boolean => {
    const seen = new Set<string>([member]);
    const stack: string[] = [member];
    while (stack.length > 0) {
      const cur = stack.pop()!;
      for (const edge of edgesTo(cur)) {
        if (edge.to === exitTo) return true;
        if (componentSet.has(edge.to) && !seen.has(edge.to)) {
          seen.add(edge.to);
          stack.push(edge.to);
        }
      }
    }
    return false;
  };

  const otherIds = new Set<string>();
  for (const node of graph.nodes) {
    if (!reachable.has(node.id)) otherIds.add(node.id);
  }

  type BranchGroup = { from: string; to: string; stepIds: string[] };
  const branchGroups = new Map<string, BranchGroup>();

  for (const component of components) {
    const componentSet = new Set(component);
    const entries = new Set<string>();
    const exits = new Set<string>();
    for (const node of graph.nodes) {
      if (!mainSet.has(node.id)) continue;
      for (const edge of edgesTo(node.id)) {
        if (componentSet.has(edge.to)) entries.add(node.id);
      }
    }
    for (const id of component) {
      for (const edge of edgesTo(id)) {
        if (edge.to === ABORT) continue;
        if (mainSet.has(edge.to) || edge.to === COMPLETE) exits.add(edge.to);
      }
    }
    let isBranch = entries.size === 1 && exits.size === 1;
    if (isBranch) {
      const exitTo = [...exits][0]!;
      for (const member of component) {
        if (!canReachExit(member, componentSet, exitTo)) {
          isBranch = false;
          break;
        }
      }
    }
    if (!isBranch) {
      for (const id of component) otherIds.add(id);
      continue;
    }
    const from = [...entries][0]!;
    const to = [...exits][0]!;
    const key = `${from} ${to}`;
    const existing = branchGroups.get(key);
    if (existing) {
      existing.stepIds.push(...component);
    } else {
      branchGroups.set(key, { from, to, stepIds: [...component] });
    }
  }

  const mainIndex = new Map(mainPath.map((id, index) => [id, index] as const));
  const branches: WorkflowBranch[] = [...branchGroups.values()]
    .map((group) => ({
      from: group.from,
      to: group.to,
      stepIds: [...group.stepIds].sort(byDefinitionOrder),
    }))
    .sort((a, b) => {
      const fromOrder = (mainIndex.get(a.from) ?? 0) - (mainIndex.get(b.from) ?? 0);
      if (fromOrder !== 0) return fromOrder;
      const toOrderA = a.to === COMPLETE ? mainPath.length : (mainIndex.get(a.to) ?? 0);
      const toOrderB = b.to === COMPLETE ? mainPath.length : (mainIndex.get(b.to) ?? 0);
      if (toOrderA !== toOrderB) return toOrderA - toOrderB;
      return byDefinitionOrder(a.stepIds[0]!, b.stepIds[0]!);
    });

  const otherStepIds = [...otherIds].sort(byDefinitionOrder);

  return {
    kind: "classified",
    definitionId: graph.definitionId,
    version: graph.version,
    mainPath,
    selectedEdges,
    directEdges,
    branches,
    otherStepIds,
  };
}
