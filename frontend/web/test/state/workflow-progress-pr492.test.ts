// PR #492（#280）未解決レビュースレッドのうち、採る（製品修正）と判定した
// frontend 側 9 件の固定赤テスト。
import assert from "node:assert/strict";
import test from "node:test";
import { prepareWorkflowCardInput, type TransitionObservation } from "../../src/state/workflow-card-input.ts";
import { classifyWorkflow, projectCard, type WorkflowGraph, type WorkflowNode } from "../../src/state/workflow-progress.ts";

const DIGEST = "sha256:pr492-red-test-v1";
const RUN = { serverId: "mini", projectId: "takt-dash", runId: "run-pr492" } as const;
const GEN = "gen-1";
const TOP_SCOPE = { executionGeneration: GEN, callPath: [] as const };

const ABC_NODES: readonly WorkflowNode[] = [
  { id: "A", name: "A", kind: "agent", rules: [{ ruleIndex: 0, next: "B" }] },
  { id: "B", name: "B", kind: "agent", rules: [{ ruleIndex: 0, next: "C" }] },
  { id: "C", name: "C", kind: "agent", rules: [{ ruleIndex: 0, next: "COMPLETE" }, { ruleIndex: 1, next: "B" }] },
];

const ABC_BUNDLE = {
  owner: RUN,
  manifestDigest: DIGEST,
  manifestVerified: true,
  definitionsVerified: true,
  formatVersion: 1,
  rootDefinitionId: "abc",
  definition: { startId: "A", singleLevel: true, complete: true, nodes: ABC_NODES },
};

test("PR492 #9: 32 KiB 観測上限は UTF-16 長ではなく UTF-8 バイト数で判定する", () => {
  const multibyteGen = "あ".repeat(1200);
  const observations: TransitionObservation[] = Array.from({ length: 10 }, (_, i) => ({
    from: "A",
    ruleIndex: 0,
    fromExecution: i + 1,
    result: { kind: "traversed", stepId: "B", execution: i + 1 },
    scope: { executionGeneration: multibyteGen, callPath: [] },
  }));
  const supply = prepareWorkflowCardInput({
    card: { run: RUN, callPath: [], currentName: "B", runStatus: "running" },
    bundle: ABC_BUNDLE,
    runtimeBinding: { run: RUN, manifestDigest: DIGEST },
    records: {
      run: RUN,
      manifestDigest: DIGEST,
      executionGeneration: multibyteGen,
      callPath: [],
      current: { stepId: "B", execution: 1 },
      history: { complete: true, observations },
    },
  });
  assert.equal(
    supply.evidence.snapshot?.transitions?.complete,
    false,
    "マルチバイト文字列で UTF-8 32 KiB を超える観測は complete=false に縮退する",
  );
});

test("PR492 #10: 出発実行番号が不正でも到着が同じ到達なら競合候補として差し戻しを確定しない", () => {
  const validReturn: TransitionObservation = {
    from: "C",
    ruleIndex: 1,
    fromExecution: 1,
    result: { kind: "traversed", stepId: "B", execution: 2 },
    scope: TOP_SCOPE,
  };
  const invalidFromSameArrival: TransitionObservation = {
    from: "A",
    ruleIndex: 0,
    fromExecution: 0,
    result: { kind: "traversed", stepId: "B", execution: 2 },
    scope: TOP_SCOPE,
  };
  const supply = prepareWorkflowCardInput({
    card: { run: RUN, callPath: [], currentName: "B", runStatus: "running" },
    bundle: ABC_BUNDLE,
    runtimeBinding: { run: RUN, manifestDigest: DIGEST },
    records: {
      run: RUN,
      manifestDigest: DIGEST,
      executionGeneration: GEN,
      callPath: [],
      current: { stepId: "B", execution: 2 },
      history: { complete: true, observations: [validReturn, invalidFromSameArrival] },
    },
  });
  assert.equal(supply.evidence.snapshot?.transitions?.complete, false);
  assert.equal(
    supply.evidence.snapshot?.arrivalTransition,
    undefined,
    "同じ到達 B#2 へ出発番号不正の競合観測があるため差し戻しを確定しない",
  );
  assert.equal(
    supply.evidence.snapshot?.transitions?.passages.some((p) => p.from === "C" && p.to === "B"),
    false,
    "競合した到達から C -> B の通過回数を確定しない",
  );
});

test("PR492 #11・#12: 上限超過で観測を打ち切った場合は部分件数の passages と arrivalTransition を返さない", () => {
  const returnObs: TransitionObservation = {
    from: "C",
    ruleIndex: 1,
    fromExecution: 1,
    result: { kind: "traversed", stepId: "B", execution: 2 },
    scope: TOP_SCOPE,
  };
  const filler: TransitionObservation[] = Array.from({ length: 256 }, (_, i) => ({
    from: "A",
    ruleIndex: 0,
    fromExecution: i + 10,
    result: { kind: "traversed", stepId: "B", execution: i + 10 },
    scope: TOP_SCOPE,
  }));
  const supply = prepareWorkflowCardInput({
    card: { run: RUN, callPath: [], currentName: "B", runStatus: "running" },
    bundle: ABC_BUNDLE,
    runtimeBinding: { run: RUN, manifestDigest: DIGEST },
    records: {
      run: RUN,
      manifestDigest: DIGEST,
      executionGeneration: GEN,
      callPath: [],
      current: { stepId: "B", execution: 2 },
      history: { complete: true, observations: [returnObs, ...filler] },
    },
  });
  assert.equal(supply.evidence.snapshot?.transitions?.complete, false);
  assert.deepEqual(
    supply.evidence.snapshot?.transitions?.passages,
    [],
    "打ち切った履歴の部分件数を総数として渡さない",
  );
  assert.equal(
    supply.evidence.snapshot?.arrivalTransition,
    undefined,
    "打ち切り範囲外に競合があり得るため現在の差し戻しを確定しない",
  );
});

test("PR492 #13: edgeKey が '|' を含む step ID 同士で衝突して辺を落とさない", () => {
  const serialGraph: WorkflowGraph = {
    definitionId: "pipe-serial",
    version: DIGEST,
    singleLevel: true,
    complete: true,
    startId: "A",
    nodes: [
      { id: "A", name: "A", kind: "agent", rules: [{ ruleIndex: 0, next: "B|C" }] },
      { id: "B|C", name: "B|C", kind: "agent", rules: [{ ruleIndex: 0, next: "A|B" }] },
      { id: "A|B", name: "A|B", kind: "agent", rules: [{ ruleIndex: 0, next: "C" }] },
      { id: "C", name: "C", kind: "agent", rules: [{ ruleIndex: 0, next: "COMPLETE" }] },
    ],
  };
  const layout = classifyWorkflow(serialGraph);
  assert.equal(layout.kind, "classified");
  const card = projectCard(layout, {
    card: { runId: "r1", callPath: [], currentName: "A", runStatus: "running" },
    snapshot: { runId: "r1", callPath: [], definitionId: "pipe-serial", version: DIGEST, current: { stepId: "A" } },
  });
  assert.ok(
    card.edges.some((e) => e.from === "A" && e.to === "B|C" && e.ruleIndex === 0),
    "A -> B|C の辺が残る",
  );
  assert.ok(
    card.edges.some((e) => e.from === "A|B" && e.to === "C" && e.ruleIndex === 0),
    "A|B -> C の辺が A -> B|C と衝突して消えない",
  );
});

test("PR492 #14: step ID が 'constructor' でも counts.byStepId で Object.prototype を参照しない", () => {
  const graph: WorkflowGraph = {
    definitionId: "proto-name",
    version: DIGEST,
    singleLevel: true,
    complete: true,
    startId: "constructor",
    nodes: [
      { id: "constructor", name: "constructor", kind: "agent", rules: [{ ruleIndex: 0, next: "COMPLETE" }] },
    ],
  };
  const layout = classifyWorkflow(graph);
  const card = projectCard(layout, {
    card: { runId: "r1", callPath: [], currentName: "constructor", runStatus: "completed" },
    snapshot: {
      runId: "r1",
      callPath: [],
      definitionId: "proto-name",
      version: DIGEST,
      counts: { complete: false, byStepId: {} },
    },
  });
  assert.equal(card.sections[0]?.count, undefined, "constructor の未記録回数が関数にならず undefined になる");
  assert.equal(card.sections[0]?.state, "unknown");
});

test("PR492 #15: snapshot.counts が未定義でも remoteCurrentCount で全メンバーが分かる枝を集計する", () => {
  const graph: WorkflowGraph = {
    definitionId: "remote-branch",
    version: DIGEST,
    singleLevel: true,
    complete: true,
    startId: "B",
    nodes: [
      { id: "B", name: "B", kind: "agent", rules: [{ ruleIndex: 0, next: "COMPLETE" }, { ruleIndex: 1, next: "Fix" }] },
      { id: "Fix", name: "Fix", kind: "agent", rules: [{ ruleIndex: 0, next: "B" }] },
    ],
  };
  const layout = classifyWorkflow(graph);
  const card = projectCard(layout, {
    card: { runId: "r1", callPath: [], currentName: "Fix", runStatus: "running" },
    snapshot: {
      runId: "r1",
      callPath: [],
      definitionId: "remote-branch",
      version: DIGEST,
      current: { stepId: "Fix", execution: 2 },
      remoteCurrentCount: { stepId: "Fix", count: 2 },
    },
  });
  assert.equal(card.branches[0]?.totalCount, 2, "counts なしでも remoteCurrentCount から 1-step 枝の合計を算出する");
});

test("PR492 #18: 枝の (from, to) キーが NUL 文字を含む ID 同士で衝突しない", () => {
  const graph: WorkflowGraph = {
    definitionId: "nul-branch",
    version: DIGEST,
    singleLevel: true,
    complete: true,
    startId: "A",
    nodes: [
      { id: "A", name: "A", kind: "agent", rules: [{ ruleIndex: 0, next: "A\u0000B" }, { ruleIndex: 1, next: "X1" }] },
      { id: "A\u0000B", name: "A\u0000B", kind: "agent", rules: [{ ruleIndex: 0, next: "B\u0000C" }, { ruleIndex: 1, next: "X2" }] },
      { id: "B\u0000C", name: "B\u0000C", kind: "agent", rules: [{ ruleIndex: 0, next: "C" }] },
      { id: "C", name: "C", kind: "agent", rules: [{ ruleIndex: 0, next: "COMPLETE" }] },
      { id: "X1", name: "X1", kind: "agent", rules: [{ ruleIndex: 0, next: "B\u0000C" }] },
      { id: "X2", name: "X2", kind: "agent", rules: [{ ruleIndex: 0, next: "C" }] },
    ],
  };
  const layout = classifyWorkflow(graph);
  assert.equal(layout.kind, "classified");
  assert.equal(layout.branches.length, 2, "(A, B\\0C) と (A\\0B, C) は別の枝として保持する");
});

test("PR492 #19: classifyWorkflow が分類済み・線なし双方の結果に stepNamesById を保持する", () => {
  const graph: WorkflowGraph = {
    definitionId: "display-names",
    version: DIGEST,
    singleLevel: true,
    complete: true,
    startId: "gate",
    nodes: [{ id: "gate", name: "検査", kind: "system", rules: [{ ruleIndex: 0, next: "COMPLETE" }] }],
  };
  const classified = classifyWorkflow(graph);
  const card = projectCard(classified, {
    card: { runId: "r1", callPath: [], currentName: "検査", runStatus: "running" },
    snapshot: { runId: "r1", callPath: [], definitionId: "display-names", version: DIGEST, current: { stepId: "gate" } },
  });
  assert.equal(card.sections[0]?.name, "検査", "分類結果から表示名 '検査' が区画へ伝わる");
  assert.equal(card.currentName, "検査");

  const fallbackLayout = classifyWorkflow({ ...graph, complete: false });
  const fallbackCard = projectCard(fallbackLayout, {
    card: { runId: "r1", callPath: [], currentName: "検査", runStatus: "running" },
    snapshot: { runId: "r1", callPath: [], definitionId: "display-names", version: DIGEST, current: { stepId: "gate" } },
  });
  assert.equal(fallbackCard.sections[0]?.name, "検査", "線なしフォールバックでも表示名 '検査' が区画へ伝わる");
});
