import test from "node:test";
import assert from "node:assert/strict";
import {
  prepareWorkflowCardInput,
  type RuntimeRecordsInput,
  type TransitionObservation,
  type WorkflowCardSupplyInput,
} from "../../src/state/workflow-card-input.ts";
import {
  classifyWorkflow,
  projectCard,
  type CardProjection,
  type WorkflowEdge,
  type WorkflowNode,
} from "../../src/state/workflow-progress.ts";

// 世代と呼出箇所の照合結果は合成入力で与える。同じ scope を渡した観測の実行番号はその範囲で一意。
type ObservationScope = Readonly<{ executionGeneration?: string; callPath?: readonly string[] }>;
type ScopedObservation = TransitionObservation & Readonly<{ scope: ObservationScope }>;

const run = { serverId: "test-server", projectId: "test-project", runId: "current-run" };
const manifestDigest = "21".repeat(32);
const executionGeneration = "current-generation";
const callPath: readonly string[] = [];
const currentScope = { executionGeneration, callPath };

function step(id: string, ...destinations: string[]): WorkflowNode {
  return { id, name: id, kind: "agent", rules: destinations.map((next, ruleIndex) => ({ next, ruleIndex })) };
}

const input: WorkflowCardSupplyInput = {
  card: { run, callPath, currentName: "B", runStatus: "running" },
  bundle: {
    owner: run,
    rootDefinitionId: "runtime-root",
    formatVersion: 1,
    manifestDigest,
    manifestVerified: true,
    definitionsVerified: true,
    definition: {
      startId: "A",
      singleLevel: true,
      complete: true,
      nodes: [step("A", "B"), step("B", "C"), step("C", "COMPLETE", "B")],
    },
  },
  runtimeBinding: { run, manifestDigest },
};

const ab = { from: "A", to: "B", ruleIndex: 0 };
const bc = { from: "B", to: "C", ruleIndex: 0 };
const cb = { from: "C", to: "B", ruleIndex: 1 };

function observed(edge: WorkflowEdge, fromExecution: number, toExecution: number): ScopedObservation {
  return {
    from: edge.from,
    ruleIndex: edge.ruleIndex,
    fromExecution,
    result: { kind: "traversed", stepId: edge.to, execution: toExecution },
    scope: currentScope,
  };
}

const firstForward = observed(ab, 1, 1);
const firstToC = observed(bc, 1, 1);
const secondForward = observed(ab, 2, 2);
const firstReturn = observed(cb, 1, 2);
const secondToC = observed(bc, 2, 2);
const secondReturn = observed(cb, 2, 3);

function read(observations: readonly ScopedObservation[], currentExecution = 2) {
  // scope を省いた従来の観測とは別に、項目が未知の scope も表現できる。
  const records: RuntimeRecordsInput & Readonly<{ executionGeneration: string }> = {
    run,
    manifestDigest,
    callPath,
    executionGeneration,
    current: { stepId: "B", execution: currentExecution },
    history: { complete: true, observations },
  };
  const { graph, evidence } = prepareWorkflowCardInput({ ...input, records });
  assert.ok(graph);
  const layout = classifyWorkflow(graph);
  assert.equal(layout.kind, "classified");
  assert.deepEqual(layout.mainPath, ["A", "B", "C"]);
  const snapshot = evidence.snapshot;
  assert.ok(snapshot?.transitions);
  if (Number.isInteger(currentExecution) && currentExecution > 0) {
    assert.deepEqual(snapshot.current, { stepId: "B", execution: currentExecution });
  } else {
    assert.equal(snapshot.current?.stepId, "B");
  }
  const card = projectCard(layout, evidence);
  assert.deepEqual(card.stage, { index: 2, total: 3 });
  assert.equal(card.currentName, "B");
  assert.match(card.description, /B\s*実行中/);
  return { card, transitions: snapshot.transitions, arrivalTransition: snapshot.arrivalTransition };
}

function edgeState(card: CardProjection, edge: WorkflowEdge) {
  const match = card.edges.find(({ from, to, ruleIndex }) =>
    from === edge.from && to === edge.to && ruleIndex === edge.ruleIndex);
  assert.ok(match, `${edge.from} → ${edge.to} の辺は表示に残る`);
  return { count: match.passageCount, lineStyle: match.lineStyle };
}

// 1. 前進と戻りを単独で渡し、競合がない場合の対照にする。
test("単独の前進は1回の実線とし、戻りの根拠は渡さない", () => {
  const { card, transitions, arrivalTransition } = read([secondForward]);
  assert.deepEqual(transitions, { complete: true, passages: [{ ...ab, count: 1 }] });
  assert.deepEqual(edgeState(card, ab), { count: 1, lineStyle: "solid" });
  assert.equal(arrivalTransition, undefined);
  assert.doesNotMatch(card.description, /戻った/);
});

test("単独の戻りは1回の実線とし、Bの2回目にCから戻ったと示す", () => {
  const { card, transitions, arrivalTransition } = read([firstReturn]);
  assert.deepEqual(transitions, { complete: true, passages: [{ ...cb, count: 1 }] });
  assert.deepEqual(edgeState(card, cb), { count: 1, lineStyle: "solid" });
  assert.deepEqual(arrivalTransition, { ...cb, toExecution: 2 });
  assert.match(card.description, /C\s*から戻った/);
});

// 2. 同じ辺の別実行と同一観測の再送を区別する。
test("同じ確定観測の再送は1回とし、履歴の完全性と戻りの説明を維持する", () => {
  assert.deepEqual(read([firstReturn, structuredClone(firstReturn)]), read([firstReturn]));
});

test("同じ辺でも出発と到着の実行番号が異なれば両方を数える", () => {
  const { card, transitions, arrivalTransition } = read([firstReturn, secondToC, secondReturn], 3);
  assert.equal(transitions.complete, true);
  assert.deepEqual(transitions.passages.find(({ from }) => from === "C"), { ...cb, count: 2 });
  assert.deepEqual(edgeState(card, cb), { count: 2, lineStyle: "solid" });
  assert.deepEqual(arrivalTransition, { ...cb, toExecution: 3 });
});

function assertUncertainTotals(result: ReturnType<typeof read>, toExecution?: number) {
  const { card, transitions, arrivalTransition } = result;
  const unknown = { count: undefined, lineStyle: undefined };
  assert.deepEqual({
    complete: transitions.complete,
    passages: transitions.passages,
    ab: edgeState(card, ab),
    cb: edgeState(card, cb),
    bc: edgeState(card, bc),
    arrivalTransition,
    saysReturned: /C\s*から戻った/.test(card.description),
  }, {
    complete: false,
    passages: [{ ...bc, count: 1 }],
    ab: unknown,
    cb: unknown,
    bc: { count: 1, lineStyle: "solid" },
    arrivalTransition: toExecution === undefined ? undefined : { ...cb, toExecution },
    saysReturned: toExecution !== undefined,
  });
  if (toExecution === undefined) assert.doesNotMatch(card.description, /戻った/);
}

// 3. 競合が起きた辺の総数は、以前の確定通過があっても未指定になる。
const competing = [firstForward, firstToC, secondForward, firstReturn];
for (const [label, observations] of [
  ["元の順序", competing],
  ["逆順", [...competing].reverse()],
  ["前進を再送", [...competing, structuredClone(secondForward)]],
  ["戻りを再送", [...competing, structuredClone(firstReturn)]],
] as const) {
  test(`同じ到達への前進と戻りが競合する場合の${label}で、関連する総数と今回の戻りを確定しない`, () => {
    assertUncertainTotals(read(observations));
  });
}

// 4. 過去の競合で辺の総数が不明でも、今回の由来は別に確定できる。
test("過去の競合で総数は不明でも、今のBの3回目への一意な戻りを示す", () => {
  assertUncertainTotals(read([...competing, secondReturn], 3), 3);
});

// 5. 照合で判明した別範囲と、対象に含まれる可能性が残る未知の範囲を区別する。
for (const [label, scope] of [
  ["再開元の実行世代", { ...currentScope, executionGeneration: "previous-generation" }],
  ["別の呼出箇所", { ...currentScope, callPath: ["child"] }],
] as const) {
  test(`同じBの2回目に見えても${label}の観測は対象の履歴に混ぜない`, () => {
    const { card, transitions, arrivalTransition } =
      read([firstForward, firstToC, { ...secondForward, scope }, firstReturn]);
    assert.equal(transitions.complete, true);
    assert.deepEqual([...transitions.passages].sort((a, b) => a.from.localeCompare(b.from)), [
      { ...ab, count: 1 }, { ...bc, count: 1 }, { ...cb, count: 1 },
    ]);
    assert.deepEqual(edgeState(card, ab), { count: 1, lineStyle: "solid" });
    assert.deepEqual(edgeState(card, cb), { count: 1, lineStyle: "solid" });
    assert.deepEqual(arrivalTransition, { ...cb, toExecution: 2 });
    assert.match(card.description, /C\s*から戻った/);
  });
}

const verifiedHistory = [firstForward, firstToC, firstReturn, secondToC];

test("出発・到着実行番号が正の整数なら、既存通過に今回の戻りを加える", () => {
  const { card, transitions, arrivalTransition } = read([...verifiedHistory, secondReturn], 3);
  assert.equal(transitions.complete, true);
  assert.deepEqual(
    [...transitions.passages].sort((a, b) => a.from.localeCompare(b.from)),
    [{ ...ab, count: 1 }, { ...bc, count: 2 }, { ...cb, count: 2 }],
  );
  assert.deepEqual(edgeState(card, cb), { count: 2, lineStyle: "solid" });
  assert.deepEqual(arrivalTransition, { ...cb, toExecution: 3 });
  assert.match(card.description, /C\s*から戻った/);
});

for (const invalid of [0, 1.5]) {
  for (const [label, observation, currentExecution] of [
    ["出発", observed(cb, invalid, 3), 3],
    ["到着", observed(cb, 2, invalid), invalid],
  ] as const) {
    test(`${label}実行番号が ${invalid} の観測は確定通過にも今回の戻りにもしない`, () => {
      // B の現在位置は別に照合済み。到着の対照では不正な番号が一致しても採用しない。
      const { card, transitions, arrivalTransition } = read([...verifiedHistory, observation], currentExecution);
      assert.deepEqual({
        complete: transitions.complete,
        passages: [...transitions.passages].sort((a, b) => a.from.localeCompare(b.from)),
        ab: edgeState(card, ab),
        bc: edgeState(card, bc),
        cb: edgeState(card, cb),
        arrivalTransition,
        saysReturned: /戻った/.test(card.description),
      }, {
        complete: false,
        passages: [{ ...ab, count: 1 }, { ...bc, count: 2 }],
        ab: { count: 1, lineStyle: "solid" },
        bc: { count: 2, lineStyle: "solid" },
        cb: { count: undefined, lineStyle: undefined },
        arrivalTransition: undefined,
        saysReturned: false,
      });
    });
  }
}

for (const [label, scope] of [
  ["実行世代", { callPath }],
  ["呼出箇所", { executionGeneration }],
] as const) {
  test(`同じ到達を指す観測の${label}が未知なら、関連する総数と今回の由来を確定しない`, () => {
    assertUncertainTotals(read([firstForward, firstToC, { ...secondForward, scope }, firstReturn]));
  });
}
