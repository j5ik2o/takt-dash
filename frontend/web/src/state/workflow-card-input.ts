// workflow 進行図への供給をそろえる純粋関数（issue #280）。
//
// 取得時の MCP 定義はそのまま保持し、カードのグラフは対象 run の実行版
// だけから作る。実行版の採用には、対象 run の保存先に由来し整合性検査に
// 通った bundle と、実行時に採取した対応記録が、サーバー・プロジェクト・
// run と manifest のダイジェストで一致することが必要である。記録の採用
// には、同じ run と版の照合に加え、カードと記録の双方で最上位の呼出箇所
// （空列）が確認できることが必要である。版を作らない取得時の定義だけや、
// 照合できない記録からは、段階や回数を出さない文字表示に縮退させる。
// bundle は静的な定義の証拠であり、開始回数や辺の通過は証明しない。
// 通過は、保存時の規則の行き先と一致した確定済みの観測だけから数える。
// 入力は変更しない。

import {
  classifyWorkflow,
  type CardEvidenceInput,
  type CardSnapshotInput,
  type CardTargetInput,
  type WorkflowGraph,
  type WorkflowNode,
  type WorkflowRule,
} from "./workflow-progress";

export type RunIdentity = Readonly<{
  serverId: string;
  projectId: string;
  runId: string;
}>;

export type FetchedWorkflowDefinition = Readonly<{
  initialStep: string;
  complete: boolean;
  singleLevel?: boolean;
  steps: readonly Readonly<{
    name: string;
    kind: string;
    rules?: readonly WorkflowRule[];
  }>[];
}>;

export type WorkflowBundleInput = Readonly<{
  owner: RunIdentity;
  manifestDigest: string;
  manifestVerified: boolean;
  definitionsVerified: boolean;
  formatVersion: number;
  rootDefinitionId: string;
  definition: Readonly<{
    startId: string | null;
    singleLevel: boolean;
    complete: boolean;
    nodes: readonly WorkflowNode[];
  }>;
}>;

export type RuntimeBindingInput = Readonly<{
  run: RunIdentity;
  manifestDigest: string;
}>;

export type TransitionObservation = Readonly<{
  from: string;
  ruleIndex: number;
  fromExecution: number;
  result?: Readonly<{
    kind: "traversed" | "gate-failed";
    stepId: string;
    execution: number;
  }>;
}>;

export type RuntimeRecordsInput = Readonly<{
  run: RunIdentity;
  manifestDigest?: string;
  callPath?: readonly string[];
  current?: CardSnapshotInput["current"];
  remoteCurrentCount?: CardSnapshotInput["remoteCurrentCount"];
  history?: Readonly<{
    complete: boolean;
    observations: readonly TransitionObservation[];
  }>;
}>;

export type WorkflowCardSupplyInput = Readonly<{
  card: Omit<CardTargetInput, "runId"> & Readonly<{ run: RunIdentity }>;
  fetchedDefinition?: FetchedWorkflowDefinition;
  bundle?: WorkflowBundleInput;
  runtimeBinding?: RuntimeBindingInput;
  records?: RuntimeRecordsInput;
}>;

export type WorkflowCardSupply = Readonly<{
  fetchedDefinition?: FetchedWorkflowDefinition;
  graph: WorkflowGraph | null;
  evidence: CardEvidenceInput;
}>;

const sameRun = (left: RunIdentity, right: RunIdentity): boolean =>
  left.serverId === right.serverId &&
  left.projectId === right.projectId &&
  left.runId === right.runId;

// サーバー・プロジェクト・run の組を、区切り文字の衝突なく1つの ID にする。
const runIdOf = (run: RunIdentity): string =>
  JSON.stringify([run.serverId, run.projectId, run.runId]);

const isTopLevel = (callPath: readonly string[] | undefined): boolean =>
  callPath !== undefined && callPath.length === 0;

export function prepareWorkflowCardInput(input: WorkflowCardSupplyInput): WorkflowCardSupply {
  const { card, bundle, runtimeBinding, records } = input;

  const bundleAdopted =
    bundle !== undefined &&
    runtimeBinding !== undefined &&
    sameRun(bundle.owner, card.run) &&
    bundle.manifestVerified &&
    bundle.definitionsVerified &&
    sameRun(runtimeBinding.run, card.run) &&
    runtimeBinding.manifestDigest === bundle.manifestDigest;

  const graph: WorkflowGraph | null = bundleAdopted
    ? {
        definitionId: bundle.rootDefinitionId,
        version: bundle.manifestDigest,
        startId: bundle.definition.startId,
        singleLevel: bundle.definition.singleLevel,
        complete: bundle.definition.complete,
        nodes: bundle.definition.nodes,
      }
    : null;

  const recordsAdopted =
    graph !== null &&
    bundle !== undefined &&
    records !== undefined &&
    sameRun(records.run, card.run) &&
    records.manifestDigest !== undefined &&
    records.manifestDigest === bundle.manifestDigest &&
    isTopLevel(card.callPath) &&
    isTopLevel(records.callPath);

  const evidenceCard: CardTargetInput = {
    runId: runIdOf(card.run),
    callPath: card.callPath,
    currentName: card.currentName,
    runStatus: card.runStatus,
    iteration: card.iteration,
  };

  let snapshot: CardSnapshotInput | undefined;
  if (records !== undefined) {
    const base: {
      runId?: string;
      callPath?: readonly string[];
      definitionId?: string;
      version?: string;
      current?: CardSnapshotInput["current"];
      remoteCurrentCount?: CardSnapshotInput["remoteCurrentCount"];
      transitions?: CardSnapshotInput["transitions"];
      arrivalTransition?: CardSnapshotInput["arrivalTransition"];
    } = {
      runId: runIdOf(records.run),
      callPath: records.callPath,
      current: records.current,
      remoteCurrentCount: records.remoteCurrentCount,
    };
    if (recordsAdopted && graph !== null && bundle !== undefined) {
      base.definitionId = bundle.rootDefinitionId;
      base.version = bundle.manifestDigest;
      if (records.history !== undefined) {
        const derived = deriveTransitions(graph, records);
        base.transitions = derived.transitions;
        if (derived.arrivalTransition !== undefined) {
          base.arrivalTransition = derived.arrivalTransition;
        }
      }
    }
    snapshot = base;
  }

  const supply: {
    fetchedDefinition?: FetchedWorkflowDefinition;
    graph: WorkflowGraph | null;
    evidence: CardEvidenceInput;
  } = {
    fetchedDefinition: input.fetchedDefinition,
    graph,
    evidence: snapshot === undefined ? { card: evidenceCard } : { card: evidenceCard, snapshot },
  };
  return supply;
}

type Passage = { from: string; to: string; ruleIndex: number; count: number };

// 確定した観測だけを通過として数える。行き先は保存時の規則と照合し、
// 規則番号だけの候補、ゲート失敗、行き先の異なる到着は数えない。
// 今回の差し戻しは、主経路を前進する採用辺ではなく、現在の到達と
// 到着 ID と実行番号が一致する確定した戻りの辺だけに付ける。
function deriveTransitions(
  graph: WorkflowGraph,
  records: RuntimeRecordsInput,
): {
  transitions: NonNullable<CardSnapshotInput["transitions"]>;
  arrivalTransition?: CardSnapshotInput["arrivalTransition"];
} {
  const history = records.history!;
  const nodeById = new Map(graph.nodes.map((node) => [node.id, node] as const));
  const passages: Passage[] = [];
  const passageByKey = new Map<string, Passage>();
  const confirmed: { edge: Passage; execution: number }[] = [];

  for (const observation of history.observations) {
    const result = observation.result;
    if (result === undefined || result.kind !== "traversed") continue;
    const node = nodeById.get(observation.from);
    const rule = node?.rules.find((candidate) => candidate.ruleIndex === observation.ruleIndex);
    if (rule === undefined || rule.next === undefined || rule.next !== result.stepId) continue;
    const key = JSON.stringify([observation.from, result.stepId, observation.ruleIndex]);
    let passage = passageByKey.get(key);
    if (passage === undefined) {
      passage = { from: observation.from, to: result.stepId, ruleIndex: observation.ruleIndex, count: 0 };
      passageByKey.set(key, passage);
      passages.push(passage);
    }
    passage.count += 1;
    confirmed.push({ edge: passage, execution: result.execution });
  }

  let arrivalTransition: CardSnapshotInput["arrivalTransition"];
  const current = records.current;
  if (current !== undefined && current.execution !== undefined) {
    const layout = classifyWorkflow(graph);
    if (layout.kind === "classified") {
      const selectedKeys = new Set(
        layout.selectedEdges.map((edge) => JSON.stringify([edge.from, edge.to, edge.ruleIndex])),
      );
      const mainIndex = new Map(layout.mainPath.map((id, index) => [id, index] as const));
      const branchOriginIndex = new Map<string, number>();
      for (const branch of layout.branches) {
        const origin = mainIndex.get(branch.from);
        if (origin === undefined) continue;
        for (const stepId of branch.stepIds) branchOriginIndex.set(stepId, origin);
      }
      for (const { edge, execution } of confirmed) {
        if (edge.to !== current.stepId || execution !== current.execution) continue;
        const key = JSON.stringify([edge.from, edge.to, edge.ruleIndex]);
        if (selectedKeys.has(key)) continue;
        const toIndex = mainIndex.get(edge.to);
        if (toIndex === undefined) continue;
        const fromIndex = mainIndex.get(edge.from) ?? branchOriginIndex.get(edge.from);
        if (fromIndex === undefined || toIndex > fromIndex) continue;
        arrivalTransition = {
          from: edge.from,
          to: edge.to,
          ruleIndex: edge.ruleIndex,
          toExecution: execution,
        };
        break;
      }
    }
  }

  return {
    transitions: { complete: history.complete, passages },
    arrivalTransition,
  };
}
