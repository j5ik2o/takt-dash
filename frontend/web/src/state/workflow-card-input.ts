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

export type TransitionObservationScope = Readonly<{
  executionGeneration?: string;
  callPath?: readonly string[];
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
  scope?: TransitionObservationScope;
}>;

export type RuntimeRecordsInput = Readonly<{
  run: RunIdentity;
  manifestDigest?: string;
  executionGeneration?: string;
  callPath?: readonly string[];
  current?: CardSnapshotInput["current"];
  stopStepId?: CardSnapshotInput["stopStepId"];
  counts?: CardSnapshotInput["counts"];
  remoteCurrentCount?: CardSnapshotInput["remoteCurrentCount"];
  steps?: CardSnapshotInput["steps"];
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

function buildSnapshot(
  records: RuntimeRecordsInput,
  recordsAdopted: boolean,
  graph: WorkflowGraph | null,
  bundle: WorkflowBundleInput | undefined,
): CardSnapshotInput {
  const base: {
    runId?: string;
    callPath?: readonly string[];
    definitionId?: string;
    version?: string;
    current?: CardSnapshotInput["current"];
    stopStepId?: CardSnapshotInput["stopStepId"];
    counts?: CardSnapshotInput["counts"];
    remoteCurrentCount?: CardSnapshotInput["remoteCurrentCount"];
    steps?: CardSnapshotInput["steps"];
    transitions?: CardSnapshotInput["transitions"];
    arrivalTransition?: CardSnapshotInput["arrivalTransition"];
  } = {
    runId: runIdOf(records.run),
    callPath: records.callPath,
    current: records.current,
    stopStepId: records.stopStepId,
    counts: records.counts,
    remoteCurrentCount: records.remoteCurrentCount,
    steps: records.steps,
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
  return base;
}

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

  const snapshot =
    records === undefined ? undefined : buildSnapshot(records, recordsAdopted, graph, bundle);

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

// 案 A の観測上限。件数または見積もりバイト数を超えたら、超えた分を打ち切って
// 履歴を不完全にする（未確認の辺は回数・線種とも未指定へ縮退させる）。
const MAX_WORKFLOW_OBSERVATIONS = 256;
const MAX_WORKFLOW_OBSERVATION_BYTES = 32 * 1024;
const utf8 = new TextEncoder();

function selectObservations(observations: readonly TransitionObservation[]): {
  selected: readonly TransitionObservation[];
  exceeded: boolean;
} {
  const selected: TransitionObservation[] = [];
  let bytes = 0;
  let exceeded = false;
  for (const observation of observations) {
    // UTF-16 の `.length` ではなく UTF-8 バイト数で上限を判定する。
    const estimate = utf8.encode(JSON.stringify(observation)).length;
    if (selected.length >= MAX_WORKFLOW_OBSERVATIONS || bytes + estimate > MAX_WORKFLOW_OBSERVATION_BYTES) {
      exceeded = true;
      break;
    }
    bytes += estimate;
    selected.push(observation);
  }
  return { selected, exceeded };
}

type ScopeStatus = "in" | "out" | "uncertain";

const sameCallPath = (
  left: readonly string[] | undefined,
  right: readonly string[] | undefined,
): boolean =>
  left !== undefined &&
  right !== undefined &&
  left.length === right.length &&
  left.every((segment, index) => segment === right[index]);

// 観測の範囲（実行世代と呼出箇所）が対象の範囲とどう関係するかを判定する。
// 判明した別範囲は対象から除く。範囲の一部が未知で、対象に含まれ得る
// 観測は未判定として扱う。範囲そのものを持たない観測は、従来どおり
// 対象の範囲に属するものとして扱う。
function scopeStatus(
  observation: TransitionObservation,
  records: RuntimeRecordsInput,
): ScopeStatus {
  const scope = observation.scope;
  // 実 run の接続では、範囲そのものを持たない観測を対象の範囲に属すると
  // 昇格させない。既知の別範囲は除外し、範囲の一部が欠けた観測だけを未確定にする。
  if (scope === undefined) return "uncertain";
  let uncertain = false;
  if (scope.executionGeneration === undefined) {
    uncertain = true;
  } else if (records.executionGeneration === undefined) {
    uncertain = true;
  } else if (scope.executionGeneration !== records.executionGeneration) {
    return "out";
  }
  if (scope.callPath === undefined) {
    uncertain = true;
  } else if (records.callPath === undefined) {
    uncertain = true;
  } else if (!sameCallPath(scope.callPath, records.callPath)) {
    return "out";
  }
  return uncertain ? "uncertain" : "in";
}

type ArrivalCandidate = {
  from: string;
  to: string;
  ruleIndex: number;
  toExecution: number;
  status: ScopeStatus;
};

// 確定した観測だけを通過として数える。行き先は保存時の規則と照合し、
// 規則番号だけの候補、ゲート失敗、行き先の異なる到着は数えない。
// 出発と到着の実行番号が正の整数でない観測は確定に使わず、辺を未確定とする。
// 集計は到達（到着 step と到着実行番号）ごとに全候補を照合してから行う。
// 同じ出発 step・出発実行番号・規則番号の再送は1件にまとめ、異なる
// 確定候補が一つの到達に残ればその到達からはどの辺にも加算せず、
// 関係する辺の総数を未指定にして履歴を不完全とする。順序には依存しない。
// 今回の差し戻しは、主経路を前進する採用辺ではなく、現在の到達と
// 到着 ID と実行番号が一致し、その到達で一意に確定した戻りの辺だけに付ける。
function deriveTransitions(
  graph: WorkflowGraph,
  records: RuntimeRecordsInput,
): {
  transitions: NonNullable<CardSnapshotInput["transitions"]>;
  arrivalTransition?: CardSnapshotInput["arrivalTransition"];
} {
  const history = records.history!;
  const { selected: observations, exceeded: observationsExceeded } = selectObservations(history.observations);
  const nodeById = new Map(graph.nodes.map((node) => [node.id, node] as const));

  const uncertainEdgeKeys = new Set<string>();
  let hasUncertainty = false;
  const groups = new Map<string, Map<string, ArrivalCandidate>>();
  for (const observation of observations) {
    const result = observation.result;
    if (result === undefined || result.kind !== "traversed") continue;
    const node = nodeById.get(observation.from);
    const rule = node?.rules.find((candidate) => candidate.ruleIndex === observation.ruleIndex);
    if (rule === undefined || rule.next === undefined || rule.next !== result.stepId) continue;
    const status = scopeStatus(observation, records);
    if (status === "out") continue;
    // 到着（到着 step と到着実行番号）が正の整数でない観測は、到達の照合にも
    // 使えないため対象の辺を未確定にして捨てる。
    if (!Number.isInteger(result.execution) || result.execution <= 0) {
      uncertainEdgeKeys.add(JSON.stringify([observation.from, result.stepId, observation.ruleIndex]));
      hasUncertainty = true;
      continue;
    }
    // 出発の実行番号は照合済みの正の整数だけを確定に使う。ただし出発番号が
    // 不正でも到着が正の整数なら、同じ到達の競合候補として残す。捨てると
    // 別辺の一意な差し戻しを誤って確定してしまう。
    const fromValid = Number.isInteger(observation.fromExecution) && observation.fromExecution > 0;
    const candidateStatus: ScopeStatus = fromValid ? status : "uncertain";
    const arrivalKey = JSON.stringify([result.stepId, result.execution]);
    let group = groups.get(arrivalKey);
    if (group === undefined) {
      group = new Map();
      groups.set(arrivalKey, group);
    }
    const candidateKey = JSON.stringify([observation.from, observation.fromExecution, observation.ruleIndex]);
    const existing = group.get(candidateKey);
    if (existing === undefined) {
      group.set(candidateKey, {
        from: observation.from,
        to: result.stepId,
        ruleIndex: observation.ruleIndex,
        toExecution: result.execution,
        status: candidateStatus,
      });
    } else if (existing.status === "in" && candidateStatus !== "in") {
      existing.status = candidateStatus;
    }
  }

  const passages: Passage[] = [];
  const passageByKey = new Map<string, Passage>();
  const confirmedArrivals: ArrivalCandidate[] = [];

  for (const group of groups.values()) {
    const candidates = [...group.values()];
    const unique = candidates.length === 1 ? candidates[0] : undefined;
    if (unique !== undefined && unique.status === "in") {
      const key = JSON.stringify([unique.from, unique.to, unique.ruleIndex]);
      let passage = passageByKey.get(key);
      if (passage === undefined) {
        passage = { from: unique.from, to: unique.to, ruleIndex: unique.ruleIndex, count: 0 };
        passageByKey.set(key, passage);
        passages.push(passage);
      }
      passage.count += 1;
      confirmedArrivals.push(unique);
    } else {
      hasUncertainty = true;
      for (const candidate of candidates) {
        uncertainEdgeKeys.add(JSON.stringify([candidate.from, candidate.to, candidate.ruleIndex]));
      }
    }
  }

  const certainPassages = passages.filter(
    (passage) => !uncertainEdgeKeys.has(JSON.stringify([passage.from, passage.to, passage.ruleIndex])),
  );

  let arrivalTransition: CardSnapshotInput["arrivalTransition"];
  const current = records.current;
  // 打ち切った観測の外側に競合候補があり得るため、上限超過時は現在の
  // 差し戻しを確定しない。
  if (!observationsExceeded && current !== undefined && current.execution !== undefined) {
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
      for (const candidate of confirmedArrivals) {
        if (candidate.to !== current.stepId || candidate.toExecution !== current.execution) continue;
        const key = JSON.stringify([candidate.from, candidate.to, candidate.ruleIndex]);
        if (selectedKeys.has(key)) continue;
        const toIndex = mainIndex.get(candidate.to);
        if (toIndex === undefined) continue;
        const fromIndex = mainIndex.get(candidate.from) ?? branchOriginIndex.get(candidate.from);
        if (fromIndex === undefined || toIndex > fromIndex) continue;
        arrivalTransition = {
          from: candidate.from,
          to: candidate.to,
          ruleIndex: candidate.ruleIndex,
          toExecution: candidate.toExecution,
        };
        break;
      }
    }
  }

  return {
    transitions: {
      complete: history.complete && !hasUncertainty && !observationsExceeded,
      // 打ち切った履歴の部分件数を通過の総数として渡さない。
      passages: observationsExceeded ? [] : certainPassages,
    },
    arrivalTransition,
  };
}
