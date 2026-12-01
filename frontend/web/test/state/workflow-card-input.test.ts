import test from "node:test";
import assert from "node:assert/strict";
import { prepareWorkflowCardInput } from "../../src/state/workflow-card-input.ts";
import {
  classifyWorkflow,
  projectCard,
  type CardEvidenceInput,
  type CardSnapshotInput,
  type CardTargetInput,
  type WorkflowGraph,
  type WorkflowNode,
  type WorkflowRule,
} from "../../src/state/workflow-progress.ts";

type Run = Readonly<{ serverId: string; projectId: string; runId: string }>;
type McpDefinition = Readonly<{
  initialStep: string;
  complete: boolean;
  singleLevel?: boolean;
  steps: readonly Readonly<{ name: string; kind: string; rules?: readonly WorkflowRule[] }>[];
}>;
type Bundle = Readonly<{
  owner: Run;
  manifestDigest: string;
  manifestVerified: boolean;
  definitionsVerified: boolean;
  formatVersion: number;
  rootDefinitionId: string;
  definition: Omit<WorkflowGraph, "definitionId" | "version">;
}>;
type RuntimeBinding = Readonly<{ run: Run; manifestDigest: string }>;
type Observation = Readonly<{
  from: string;
  ruleIndex: number;
  fromExecution: number;
  result?: Readonly<{ kind: "traversed" | "gate-failed"; stepId: string; execution: number }>;
  scope?: Readonly<{ executionGeneration?: string; callPath?: readonly string[] }>;
}>;
type RuntimeRecords = Readonly<{
  run: Run;
  manifestDigest?: string;
  executionGeneration?: string;
  callPath?: readonly string[];
  current?: CardSnapshotInput["current"];
  remoteCurrentCount?: CardSnapshotInput["remoteCurrentCount"];
  history?: Readonly<{ complete: boolean; observations: readonly Observation[] }>;
}>;
type SupplyInput = Readonly<{
  card: Omit<CardTargetInput, "runId"> & Readonly<{ run: Run }>;
  fetchedDefinition?: McpDefinition;
  bundle?: Bundle;
  runtimeBinding?: RuntimeBinding;
  records?: RuntimeRecords;
}>;
type Supplied = Readonly<{
  fetchedDefinition?: McpDefinition;
  graph: WorkflowGraph | null;
  evidence: CardEvidenceInput;
}>;

// このテストで提示する純粋関数の形。整合性の検証結果と観測記録は呼び出し元が渡す。
const supply: (input: SupplyInput) => Supplied = prepareWorkflowCardInput;

const targetRun = { serverId: "server", projectId: "project", runId: "current" };
const previousRun = { ...targetRun, runId: "resumed-from" };
const firstDigest = "11".repeat(32);
const secondDigest = "22".repeat(32);
const rootDefinitionId = "runtime-root";
const target = { run: targetRun, callPath: [], currentName: "既存の現在名", runStatus: "running" } as const;

function step(id: string, ...next: string[]): WorkflowNode {
  return { id, name: id, kind: "agent", rules: next.map((to, ruleIndex) => ({ ruleIndex, next: to })) };
}

const originalNodes = [step("A", "B", "ABORT"), step("B", "COMPLETE", "A")];
const editedNodes = [step("A", "ABORT", "B"), originalNodes[1]];
const originalBundle: Bundle = {
  owner: targetRun,
  manifestDigest: firstDigest,
  manifestVerified: true,
  definitionsVerified: true,
  formatVersion: 1,
  rootDefinitionId,
  definition: { startId: "A", singleLevel: true, complete: true, nodes: originalNodes },
};

function fetched(nodes: readonly WorkflowNode[]): McpDefinition {
  return {
    initialStep: "A",
    complete: true,
    steps: nodes.map(({ name, kind, rules }) => ({ name, kind, rules })),
  };
}

const originalMcp = fetched(originalNodes);
const editedMcp = fetched(editedNodes);
const sameRunRecords: RuntimeRecords = {
  run: targetRun,
  manifestDigest: firstDigest,
  callPath: [],
  current: { stepId: "B", execution: 1 },
};
const matched: SupplyInput = {
  card: target,
  fetchedDefinition: editedMcp,
  bundle: originalBundle,
  runtimeBinding: { run: { ...targetRun }, manifestDigest: firstDigest },
  records: { ...sameRunRecords, run: { ...targetRun } },
};

function cardOf({ graph, evidence }: Supplied) {
  if (graph === null) return projectCard(null, evidence);
  return projectCard({
    ...classifyWorkflow(graph),
    stepNamesById: Object.fromEntries(graph.nodes.map(({ id, name }) => [id, name])),
  }, evidence);
}

function assertTextOnly(supplied: Supplied) {
  const card = cardOf(supplied);
  assert.equal(card.currentName, target.currentName);
  assert.equal(card.runStatus, "running");
  assert.match(card.description, /既存の現在名.*実行中/);
  assert.doesNotMatch(card.description, /段階|回数|0\s*回|戻った/);
  assert.equal(card.stage, undefined);
  assert.deepEqual(card.sections, []);
  assert.deepEqual(card.edges, []);
  assert.deepEqual(card.branches, []);
}

test("編集後のMCP定義を保持しながら、対象runには照合した実行版と保存時の規則番号を供給する", () => {
  const input = structuredClone(matched);
  const supplied = supply(input);
  assert.deepEqual(input, matched, "入力と規則順を変更しない");
  assert.deepEqual(supplied.fetchedDefinition, editedMcp);
  assert.deepEqual(supplied.fetchedDefinition?.steps[0].rules, [
    { ruleIndex: 0, next: "ABORT" },
    { ruleIndex: 1, next: "B" },
  ]);
  assert.ok(supplied.graph);
  assert.equal(supplied.graph.definitionId, rootDefinitionId);
  assert.equal(supplied.graph.version, firstDigest);
  const classified = classifyWorkflow(supplied.graph);
  assert.equal(classified.kind, "classified");
  assert.deepEqual(classified.selectedEdges[0], { from: "A", to: "B", ruleIndex: 0 });

  const snapshot = supplied.evidence.snapshot;
  assert.ok(snapshot);
  assert.ok(supplied.evidence.card.runId);
  assert.equal(snapshot.runId, supplied.evidence.card.runId);
  assert.equal(snapshot.definitionId, rootDefinitionId);
  assert.equal(snapshot.version, firstDigest);
  assert.equal(snapshot.counts, undefined);
  assert.equal(snapshot.transitions, undefined);
  assert.equal(snapshot.arrivalTransition, undefined);

  const card = cardOf(supplied);
  assert.equal(card.currentName, "B");
  assert.deepEqual(card.stage, { index: 2, total: 2 });
  const edge = card.edges.find(({ from, to }) => from === "A" && to === "B");
  assert.ok(edge);
  assert.equal(edge.ruleIndex, 0);
  assert.equal(edge.lineStyle, undefined, "定義の辺を通過済みにしない");
  assert.equal(card.sections[1].count, undefined, "bundleから回数を推定しない");
});

const missingRulesMcp: McpDefinition = {
  ...originalMcp,
  complete: false,
  steps: [{ name: "A", kind: "agent" }, originalMcp.steps[1]],
};
const parallelMcp: McpDefinition = {
  ...originalMcp,
  steps: [
    { name: "parallel", kind: "parallel", rules: [{ ruleIndex: 0, next: "B" }] },
    ...originalMcp.steps,
  ],
};

test("MCPが一致・欠落・取得不能でも、照合済み実行版から得るカードは同じ", () => {
  const expected = cardOf(supply(matched));
  assert.deepEqual(expected.stage, { index: 2, total: 2 });
  for (const fetchedDefinition of [originalMcp, missingRulesMcp, undefined]) {
    const result = supply({ ...matched, fetchedDefinition });
    assert.deepEqual(result.fetchedDefinition, fetchedDefinition);
    assert.equal(result.graph?.version, firstDigest);
    assert.deepEqual(cardOf(result), expected);
  }
});

test("取得時の定義に同一宛先の異なる規則があれば、双方の番号を保つ", () => {
  const fetchedDefinition = fetched([step("A", "B", "B"), originalNodes[1]]);
  const supplied = supply({ card: target, fetchedDefinition });
  assert.deepEqual(supplied.fetchedDefinition?.steps[0].rules, [
    { ruleIndex: 0, next: "B" },
    { ruleIndex: 1, next: "B" },
  ]);
  assertTextOnly(supplied);
});

const invalidBindings: readonly [string, Partial<SupplyInput>][] = [
  ["同じ定義名とstepを持つ別世代のbundle", {
    bundle: { ...originalBundle, manifestDigest: secondDigest },
  }],
  ["対応記録が再開元runだけにある", {
    runtimeBinding: { run: previousRun, manifestDigest: firstDigest },
  }],
  ["対象runの実行時対応がない", { runtimeBinding: undefined }],
  ["manifestの整合性検査に失敗", {
    bundle: { ...originalBundle, manifestVerified: false },
  }],
  ["定義オブジェクトの整合性検査に失敗", {
    bundle: { ...originalBundle, definitionsVerified: false },
  }],
  ["違うサーバーの対応記録", {
    runtimeBinding: { run: { ...targetRun, serverId: "elsewhere" }, manifestDigest: firstDigest },
  }],
  ["違うプロジェクトの対応記録", {
    runtimeBinding: { run: { ...targetRun, projectId: "elsewhere" }, manifestDigest: firstDigest },
  }],
  ["対象runの保存先に由来しないbundle", {
    bundle: { ...originalBundle, owner: previousRun },
  }],
];

for (const [label, override] of invalidBindings) {
  test(`${label}では実行版を供給せず文字表示に縮退する`, () => {
    const supplied = supply({ ...matched, ...override });
    assert.equal(supplied.graph, null);
    assert.equal(supplied.evidence.snapshot?.definitionId, undefined);
    assert.equal(supplied.evidence.snapshot?.version, undefined);
    assertTextOnly(supplied);
  });
}

for (const [label, fetchedDefinition] of [
  ["旧応答で定義がない", undefined],
  ["全件あるが取得時のMCP定義しかない", originalMcp],
  ["step件数が同じでも規則が欠落している", missingRulesMcp],
  ["parallelの親子が平坦化され階層が不明", parallelMcp],
] as const) {
  test(`${label}ときは、遠隔の0を確定回数にせず文字表示に縮退する`, () => {
    const supplied = supply({
      card: target,
      fetchedDefinition,
      records: {
        ...sameRunRecords,
        manifestDigest: undefined,
        remoteCurrentCount: { stepId: "B", count: 0 },
      },
    });
    assert.deepEqual(supplied.fetchedDefinition, fetchedDefinition);
    assert.equal(supplied.graph, null);
    assert.equal(supplied.evidence.snapshot?.version, undefined);
    assert.equal(supplied.evidence.snapshot?.counts?.byStepId.B, undefined);
    assertTextOnly(supplied);
  });
}

test("実行版とrunを照合できても構造だけが不完全なら定義順の線なし区画に縮退する", () => {
  const supplied = supply({
    ...matched,
    bundle: {
      ...originalBundle,
      definition: { ...originalBundle.definition, complete: false, nodes: [...originalNodes].reverse() },
    },
  });
  assert.equal(supplied.graph?.complete, false);
  assert.equal(supplied.evidence.snapshot?.version, firstDigest);
  const card = cardOf(supplied);
  assert.deepEqual(card.sections.map(({ stepId }) => stepId), ["B", "A"]);
  assert.equal(card.stage, undefined);
  assert.deepEqual(card.edges, []);
  assert.match(card.description, /経路不明/);
});

for (const [label, records] of [
  ["同じdigestを持つ別runの記録", { ...sameRunRecords, run: previousRun }],
  ["同じrunの別版の記録", { ...sameRunRecords, manifestDigest: secondDigest }],
  ["実行版のない記録", { ...sameRunRecords, manifestDigest: undefined }],
  ["旧応答で実行記録そのものがない", undefined],
] as const) {
  test(`${label}からは段階や回数を出さない`, () => {
    const supplied = supply({ ...matched, records });
    assert.equal(supplied.evidence.snapshot?.version, undefined);
    assertTextOnly(supplied);
  });
}

test("カードと記録で最上位を確認できる空列は保ち、段階を出す", () => {
  const supplied = supply(matched);
  assert.deepEqual(supplied.evidence.card.callPath, []);
  assert.deepEqual(supplied.evidence.snapshot?.callPath, []);
  assert.deepEqual(cardOf(supplied).stage, { index: 2, total: 2 });
});

for (const [label, cardPath, recordPath] of [
  ["記録だけ未知", [], undefined],
  ["カードだけ未知", undefined, []],
  ["双方とも未知", undefined, undefined],
] as const) {
  test(`呼出箇所が${label}なら空列で補わず、文字表示に縮退する`, () => {
    const supplied = supply({
      ...matched,
      card: { ...target, callPath: cardPath },
      records: { ...sameRunRecords, callPath: recordPath },
    });
    assert.deepEqual(supplied.evidence.card.callPath, cardPath);
    assert.deepEqual(supplied.evidence.snapshot?.callPath, recordPath);
    assertTextOnly(supplied);
  });
}

test("同じ子の呼出箇所を確認できても、最上位の定義をその子に割り当てない", () => {
  const supplied = supply({
    ...matched,
    card: { ...target, callPath: ["child"] },
    records: { ...sameRunRecords, callPath: ["child"] },
  });
  assertTextOnly(supplied);
});

test("サーバー・プロジェクト・runを単純な区切り文字で衝突させない", () => {
  const runIds = [
    { serverId: "east/one", projectId: "team", runId: "task" },
    { serverId: "east", projectId: "one/team", runId: "task" },
  ].map((run) => {
    const { evidence } = supply({
      ...matched,
      card: { ...target, run },
      bundle: { ...originalBundle, owner: run },
      runtimeBinding: { run: { ...run }, manifestDigest: firstDigest },
      records: { ...sameRunRecords, run: { ...run } },
    });
    assert.ok(evidence.card.runId);
    assert.equal(evidence.snapshot?.runId, evidence.card.runId);
    return evidence.card.runId;
  });
  assert.notEqual(runIds[0], runIds[1]);
});

const historyGeneration = "gen-1";
const topScope = { executionGeneration: historyGeneration, callPath: [] as const };
const forward: Observation = {
  from: "A", ruleIndex: 0, fromExecution: 1,
  result: { kind: "traversed", stepId: "B", execution: 1 },
  scope: topScope,
};
const back: Observation = {
  from: "B", ruleIndex: 1, fromExecution: 1,
  result: { kind: "traversed", stepId: "A", execution: 2 },
  scope: topScope,
};
const gateFailure: Observation = {
  from: "A", ruleIndex: 0, fromExecution: 2,
  result: { kind: "gate-failed", stepId: "A", execution: 3 },
  scope: topScope,
};
const forwardPassage = { from: "A", to: "B", ruleIndex: 0, count: 1 };
const backPassage = { from: "B", to: "A", ruleIndex: 1, count: 1 };

function supplyHistory(
  current: NonNullable<RuntimeRecords["current"]>,
  observations: readonly Observation[],
  complete = true,
) {
  return supply({
    ...matched,
    records: {
      ...sameRunRecords,
      executionGeneration: historyGeneration,
      current,
      history: { complete, observations },
    },
  });
}

function assertPassages(supplied: Supplied, expected: readonly (typeof forwardPassage)[], complete = true) {
  const history = supplied.evidence.snapshot?.transitions;
  assert.ok(history);
  assert.equal(history.complete, complete);
  assert.deepEqual([...history.passages].sort((a, b) => a.from.localeCompare(b.from)), expected);
}

test("確定した前進はpassagesだけに載せ、今回の差し戻しにはしない", () => {
  const supplied = supplyHistory({ stepId: "B", execution: 1 }, [forward]);
  assertPassages(supplied, [forwardPassage]);
  assert.equal(supplied.evidence.snapshot?.arrivalTransition, undefined);
  const card = cardOf(supplied);
  assert.deepEqual(card.stage, { index: 2, total: 2 });
  assert.doesNotMatch(card.description, /戻った/);
});

test("現在の実行番号と一致する確定した戻りは履歴と今回の到達の両方に載せる", () => {
  const supplied = supplyHistory({ stepId: "A", execution: 2 }, [forward, back]);
  assertPassages(supplied, [forwardPassage, backPassage]);
  assert.deepEqual(supplied.evidence.snapshot?.arrivalTransition, {
    from: "B", to: "A", ruleIndex: 1, toExecution: 2,
  });
  const card = cardOf(supplied);
  assert.deepEqual(card.stage, { index: 1, total: 2 });
  assert.match(card.description, /B\s*から戻った/);
});

test("ゲート失敗の再実行は辺を加算せず、過去の戻りを今回の到達に使わない", () => {
  const supplied = supplyHistory({ stepId: "A", execution: 3 }, [forward, back, gateFailure]);
  assertPassages(supplied, [forwardPassage, backPassage]);
  assert.equal(supplied.evidence.snapshot?.arrivalTransition, undefined);
  assert.doesNotMatch(cardOf(supplied).description, /戻った/);
});

test("規則番号だけの候補や保存済み規則と異なる到着先を通過としない", () => {
  const chosenOnly: Observation = { from: "A", ruleIndex: 0, fromExecution: 2, scope: topScope };
  const wrongDestination: Observation = {
    ...chosenOnly,
    result: { kind: "traversed", stepId: "A", execution: 3 },
  };
  const supplied = supplyHistory({ stepId: "A", execution: 3 }, [forward, back, chosenOnly, wrongDestination], false);
  assertPassages(supplied, [forwardPassage, backPassage], false);
  assert.equal(supplied.evidence.snapshot?.arrivalTransition, undefined);
  const notConfirmed = cardOf(supplied).edges.find(({ from, to }) => from === "B" && to === "COMPLETE");
  assert.ok(notConfirmed);
  assert.equal(notConfirmed.lineStyle, undefined);
});
