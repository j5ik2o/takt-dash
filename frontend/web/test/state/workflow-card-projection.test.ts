import test from "node:test";
import assert from "node:assert/strict";
import {
  classifyWorkflow,
  projectCard,
  type ClassifiedWorkflowLayout,
  type FallbackWorkflowLayout,
  type WorkflowEdge,
  type WorkflowGraph,
  type WorkflowNode,
} from "../../src/state/workflow-progress.ts";

type LayoutWithNames<Layout> = Omit<Layout, "definitionId" | "version"> & Readonly<{
  definitionId?: string;
  version?: string;
  stepNamesById: Readonly<Record<string, string>>;
}>;
type CardLayout = LayoutWithNames<ClassifiedWorkflowLayout> | LayoutWithNames<FallbackWorkflowLayout>;
type RunStatus = "running" | "completed" | "failed" | "aborted";
type RunLocation = Readonly<{ runId?: string; callPath?: readonly string[] }>;
type StepOutcome = Readonly<{ execution: number; outcome: "completed" | "failed" | "aborted" }>;
type Snapshot = RunLocation & Readonly<{
  definitionId?: string;
  version?: string;
  current?: Readonly<{ stepId: string; execution?: number }>;
  stopStepId?: string;
  counts?: Readonly<{ complete: boolean; byStepId: Readonly<Partial<Record<string, number>>> }>;
  remoteCurrentCount?: Readonly<{ stepId: string; count: number }>;
  steps?: Readonly<Record<string, Readonly<{
    latestExecution: number;
    result?: StepOutcome;
  }>>>;
  transitions?: Readonly<{
    complete: boolean;
    passages: readonly (WorkflowEdge & Readonly<{ count: number }>)[];
  }>;
  arrivalTransition?: WorkflowEdge & Readonly<{ toExecution: number }>;
}>;
type CardTarget = RunLocation & Readonly<{
  currentName?: string;
  runStatus: RunStatus;
  iteration?: number;
}>;
type Evidence = Readonly<{ card: CardTarget; snapshot?: Snapshot }>;
type Section = Readonly<{
  stepId: string;
  name: string;
  state: "running" | "completed" | "failed" | "aborted" | "unreached"
    | "skipped" | "reached-unknown" | "unknown";
  count?: number;
  description: string;
}>;
type ProjectedEdge = WorkflowEdge & Readonly<{
  passageCount?: number;
  lineStyle?: "solid" | "dotted";
}>;
type CardProjection = Readonly<{
  currentName?: string;
  runStatus: RunStatus;
  stage?: Readonly<{ index: number; total: number }>;
  sections: readonly Section[];
  edges: readonly ProjectedEdge[];
  branches: readonly Readonly<{ from: string; to: string; totalCount?: number; description: string }>[];
  terminal?: "COMPLETE" | "ABORT";
  description: string;
}>;

// 入出力の具体名は投影のテストから提示する。正式名は定義から分類結果に添える。
const project: (layout: CardLayout | null, evidence: Evidence) => CardProjection = projectCard;

const runA = "server-1/project-1/run-1";
const runB = "server-1/project-1/run-2";
const callPath = ["parent", "child"];
const identity = { definitionId: "workflow", version: "revision-1" };

function step(id: string, next: readonly string[], name = id): WorkflowNode {
  return { id, name, kind: "agent", rules: next.map((to, ruleIndex) => ({ ruleIndex, next: to })) };
}

function layout(startId: string, nodes: readonly WorkflowNode[], complete = true): CardLayout {
  const graph: WorkflowGraph = { ...identity, singleLevel: true, complete, startId, nodes };
  return {
    ...classifyWorkflow(graph),
    stepNamesById: Object.fromEntries(nodes.map(({ id, name }) => [id, name])),
  };
}

const linear = layout("A", [
  step("A", ["B", "A"], "A の正式名"),
  step("B", ["COMPLETE", "A", "ABORT"], "B の正式名"),
]);

const change = layout("mark_in_progress", [
  step("mark_in_progress", ["develop"]),
  step("develop", ["machine_gate"]),
  step("machine_gate", ["fix_machine_gate_fmt", "fix_machine_gate_test", "aislop_gate"]),
  step("aislop_gate", ["COMPLETE", "fix_aislop_gate"]),
  step("fix_machine_gate_fmt", ["machine_gate"]),
  step("fix_machine_gate_test", ["machine_gate"]),
  step("fix_aislop_gate", ["machine_gate"]),
  step("isolated", []),
]);

function evidence(snapshot: Partial<Snapshot> = {}, card: Partial<CardTarget> = {}): Evidence {
  return {
    card: { runId: runA, callPath, currentName: "A の正式名", runStatus: "running", ...card },
    snapshot: { ...identity, runId: runA, callPath: [...callPath], ...snapshot },
  };
}

function section(card: CardProjection, stepId: string): Section {
  const found = card.sections.find((item) => item.stepId === stepId);
  assert.ok(found, `区画 ${stepId} が必要`);
  return found;
}

function edge(card: CardProjection, key: WorkflowEdge): ProjectedEdge {
  const found = card.edges.find((item) =>
    item.from === key.from && item.to === key.to && item.ruleIndex === key.ruleIndex);
  assert.ok(found, `辺 ${key.from} → ${key.to} (規則 ${key.ruleIndex}) が必要`);
  return found;
}

function assertCardTextOnly(card: CardProjection, target: CardTarget) {
  assert.equal(card.currentName, target.currentName);
  assert.equal(card.runStatus, target.runStatus);
  if (target.currentName !== undefined) assert.ok(card.description.includes(target.currentName));
  assert.match(card.description, /実行中/);
  assert.doesNotMatch(card.description, /段階|回|戻った/);
  assert.equal(card.stage, undefined);
  assert.deepEqual(card.sections, []);
  assert.deepEqual(card.edges, []);
  assert.deepEqual(card.branches, []);
}

const knownA: Partial<Snapshot> = {
  current: { stepId: "A", execution: 3 },
  counts: { complete: true, byStepId: { A: 3, B: 1 } },
  transitions: { complete: true, passages: [{ from: "B", to: "A", ruleIndex: 1, count: 1 }] },
};

test("同じ run・定義・版・呼出箇所の記録から段階と正式名を出す", () => {
  const card = project(linear, evidence(knownA));
  assert.deepEqual(card.stage, { index: 1, total: 2 });
  assert.deepEqual(card.sections.map(({ stepId, name }) => [stepId, name]), [
    ["A", "A の正式名"],
    ["B", "B の正式名"],
  ]);
  const active = section(card, "A");
  assert.equal(active.state, "running");
  assert.equal(active.count, 3);
  assert.match(active.description, /A の正式名/);
  assert.match(active.description, /▶\s*実行中/);
  assert.match(active.description, /3\s*回目/);
  assert.match(card.description, /2\s*段階中\s*1\s*つ目/);
  assert.match(card.description, /A の正式名/);
});

const mismatches: readonly [string, Partial<Snapshot>, Partial<CardTarget>?, CardLayout?][] = [
  ["別 run の同じ版", { runId: runB }],
  ["同じ run 名の別プロジェクト", { runId: "server-1/project-2/run-1" }],
  ["定義 ID が異なる", { definitionId: "different-workflow" }],
  ["双方の定義 ID が未知", { definitionId: undefined }, {}, { ...linear, definitionId: undefined }],
  ["規則順を変えた別の版", { version: "revision-with-reordered-rules" }],
  ["版が未知", { version: undefined }],
  ["双方の版が未知", { version: undefined }, {}, { ...linear, version: undefined }],
  ["同名 step を持つ別の呼出階層", { callPath: ["parent", "sibling"] }],
  ["親の異なる同名呼出箇所", { callPath: ["other-parent", "child"] }],
  ["双方の呼出箇所が未知", { callPath: undefined }, { callPath: undefined }],
  ["空の呼出経路と未知を区別", { callPath: undefined }, { callPath: [] }],
  ["双方の run ID が未知", { runId: undefined }, { runId: undefined }],
];

for (const [label, snapshot, target, definition = linear] of mismatches) {
  test(`${label}ではカード自身の現在名と状態だけを出す`, () => {
    const input = evidence({ ...knownA, ...snapshot }, target);
    assertCardTextOnly(project(definition, input), input.card);
  });
}

test("空の呼出経路同士は最上位として照合できる", () => {
  const card = project(linear, evidence({ ...knownA, callPath: [] }, { callPath: [] }));
  assert.deepEqual(card.stage, { index: 1, total: 2 });
});

test("照合済みでも現在 ID が未知なら、カードの現在名から段階を推定しない", () => {
  const card = project(linear, evidence({ ...knownA, current: undefined }));
  assert.equal(card.currentName, "A の正式名");
  assert.equal(card.stage, undefined);
  assert.equal(section(card, "A").count, 3);
  assert.ok(card.sections.every(({ state }) => state !== "running"));
  assert.doesNotMatch(card.description, /段階中/);
});

for (const [label, remoteCurrentCount, expected] of [
  ["遠隔の末尾が0", { stepId: "A", count: 0 }, undefined],
  ["遠隔の正数が別の末尾", { stepId: "B", count: 9 }, undefined],
  ["遠隔の正数が現在の末尾", { stepId: "A", count: 3 }, 3],
] as const) {
  test(`${label}のとき、現在の step の回数を照合する`, () => {
    const card = project(linear, evidence({
      current: { stepId: "A" },
      remoteCurrentCount,
    }, { iteration: 17 }));
    const current = section(card, "A");
    assert.equal(current.state, "running");
    assert.equal(current.count, expected);
    assert.equal(section(card, "B").count, undefined);
    assert.match(current.description, expected === undefined ? /回数不明/ : /3\s*回目/);
    assert.doesNotMatch(current.description, /17\s*回|0\s*回/);
  });
}

test("全件で開始なしと明示0は未到達になり、部分取得では回数も到達も不明になる", () => {
  for (const byStepId of [{ A: 3 }, { A: 3, B: 0 }]) {
    const card = project(linear, evidence({
      current: knownA.current,
      counts: { complete: true, byStepId },
    }));
    const next = section(card, "B");
    assert.equal(next.state, "unreached");
    assert.equal(next.count, 0);
    assert.match(next.description, /○\s*未到達/);
    assert.match(next.description, /0\s*回/);
  }

  const partial = project(linear, evidence({
    current: knownA.current,
    counts: { complete: false, byStepId: { A: 3 } },
  }));
  const unknown = section(partial, "B");
  assert.equal(unknown.state, "unknown");
  assert.equal(unknown.count, undefined);
  assert.match(unknown.description, /記録なし/);
});

test("直近の到達2に以前の到達1の完了を付けず、到達2の結果が届けば完了を出す", () => {
  function withResult(execution: number) {
    return project(linear, evidence({
      current: { stepId: "B", execution: 1 },
      counts: { complete: true, byStepId: { A: 2, B: 1 } },
      steps: { A: { latestExecution: 2, result: { execution, outcome: "completed" } } },
    }));
  }
  const stale = section(withResult(1), "A");
  assert.equal(stale.state, "reached-unknown");
  assert.equal(stale.count, 2);
  assert.match(stale.description, /到達済み・結果不明/);
  assert.doesNotMatch(stale.description, /✓/);

  const matched = section(withResult(2), "A");
  assert.equal(matched.state, "completed");
  assert.match(matched.description, /✓\s*完了/);
});

const chosenToB = { from: "A", to: "B", ruleIndex: 0 };
const aLoop = { from: "A", to: "A", ruleIndex: 1 };
const bReturn = { from: "B", to: "A", ruleIndex: 1 };

test("コマンドゲート失敗で A が再実行されても選択先と自己辺の通過を認定しない", () => {
  for (const complete of [false, true]) {
    // A の実行1が規則0を選んだ後に A の実行2が始まった。
    // 正規化済みの履歴に渡すのは、実際に確認できた以前の B → A の1回だけ。
    const card = project(linear, evidence({
      current: { stepId: "A", execution: 2 },
      steps: { A: { latestExecution: 2, result: { execution: 1, outcome: "completed" } } },
      transitions: { complete, passages: [{ ...bReturn, count: 1 }] },
    }));
    assert.equal(section(card, "A").state, "running");
    for (const unconfirmed of [chosenToB, aLoop]) {
      const projected = edge(card, unconfirmed);
      assert.equal(projected.passageCount, complete ? 0 : undefined);
      assert.equal(projected.lineStyle, complete ? "dotted" : undefined);
    }
    assert.equal(edge(card, bReturn).passageCount, 1);
    assert.equal(edge(card, bReturn).lineStyle, "solid");
    assert.doesNotMatch(card.description, /戻った/);
  }
});

test("今回の到達の ID と実行番号が一致する確定遷移だけを差し戻しと表示する", () => {
  for (const [arrivalTransition, returned] of [
    [undefined, false],
    [{ ...bReturn, toExecution: 1 }, false],
    [{ ...chosenToB, toExecution: 3 }, false],
    [{ ...bReturn, toExecution: 3 }, true],
  ] as const) {
    const card = project(linear, evidence({ ...knownA, arrivalTransition }));
    assert.equal(edge(card, bReturn).passageCount, 1);
    if (returned) {
      assert.match(card.description, /B(?: の正式名)?\s*から戻った/);
    } else {
      assert.doesNotMatch(card.description, /戻った/);
    }
  }
  const withoutExecution = project(linear, evidence({
    ...knownA,
    current: { stepId: "A" },
    arrivalTransition: { ...bReturn, toExecution: 3 },
  }));
  assert.deepEqual(withoutExecution.stage, { index: 1, total: 2 });
  assert.doesNotMatch(withoutExecution.description, /戻った/);
});

test("修正を往復する4枚は3/4を維持し、正式名と個別回数を出す", () => {
  for (const [stepId, execution, gate, fmt, tests] of [
    ["machine_gate", 1, 1, 0, 0],
    ["fix_machine_gate_fmt", 1, 1, 1, 0],
    ["machine_gate", 2, 2, 1, 0],
    ["fix_machine_gate_test", 1, 2, 1, 1],
  ] as const) {
    const card = project(change, evidence({
      current: { stepId, execution },
      counts: { complete: true, byStepId: {
        mark_in_progress: 1, develop: 1, machine_gate: gate,
        fix_machine_gate_fmt: fmt, fix_machine_gate_test: tests,
      } },
    }, { currentName: "以前の現在名" }));
    assert.deepEqual(card.stage, { index: 3, total: 4 });
    assert.equal(card.currentName, stepId);
    assert.match(card.description, /4\s*段階中\s*3\s*つ目/);
    assert.ok(card.description.includes(stepId));
    assert.equal(section(card, "machine_gate").state, "running");
    assert.equal(section(card, "machine_gate").count, gate);
    const loop = card.branches.find(({ from, to }) => from === "machine_gate" && to === from);
    assert.ok(loop);
    assert.equal(loop.totalCount, fmt + tests);
    assert.match(loop.description, new RegExp(`(?:修正|枝の step 実行).*?${fmt + tests}\\s*回`));
  }
  const partial = project(change, evidence({
    current: { stepId: "fix_machine_gate_fmt", execution: 2 },
    counts: { complete: false, byStepId: { fix_machine_gate_fmt: 1 } },
  }));
  const loop = partial.branches.find(({ from, to }) => from === "machine_gate" && to === from);
  assert.ok(loop);
  assert.equal(loop.totalCount, undefined);
});

test("差し戻し枝では4/4に留まり、戻り先に実際に着くと3/4になる", () => {
  for (const [stepId, index, arrivalTransition] of [
    ["aislop_gate", 4, undefined],
    ["fix_aislop_gate", 4, undefined],
    ["machine_gate", 3, { from: "fix_aislop_gate", to: "machine_gate", ruleIndex: 0, toExecution: 3 }],
  ] as const) {
    const card = project(change, evidence({
      current: { stepId, execution: 3 },
      arrivalTransition,
    }));
    assert.deepEqual(card.stage, { index, total: 4 });
    assert.equal(card.currentName, stepId);
    if (index === 3) assert.match(card.description, /戻った/);
    else assert.doesNotMatch(card.description, /戻った/);
  }
});

test("先の段階と COMPLETE へ合流する枝は、枝にいる間は分かれ元の段階を表示する", () => {
  const withJoins = layout("A", [
    step("A", ["B", "X"]),
    step("B", ["COMPLETE", "Y"]),
    step("X", ["B"]),
    step("Y", ["COMPLETE"]),
  ]);
  for (const [stepId, index] of [["X", 1], ["B", 2], ["Y", 2]] as const) {
    const card = project(withJoins, evidence({ current: { stepId, execution: 1 } }));
    assert.deepEqual(card.stage, { index, total: 2 });
    assert.equal(card.currentName, stepId);
  }
  const complete = project(withJoins, evidence({
    current: { stepId: "Y", execution: 1 },
  }, { runStatus: "completed" }));
  assert.equal(complete.terminal, "COMPLETE");
  assert.equal(complete.stage, undefined);
  assert.match(complete.description, /完了/);
});

test("終了済みの最後の step は実行中にならず、回数3は『3回』と読む", () => {
  const withBypass = layout("A", [
    step("A", ["B", "X"]),
    step("B", ["C"]),
    step("C", ["COMPLETE", "C"]),
    step("X", ["Y"]),
    step("Y", ["C"]),
  ]);
  const card = project(withBypass, evidence({
    current: { stepId: "C", execution: 3 },
    counts: { complete: true, byStepId: { A: 1, X: 1, Y: 1, C: 3 } },
    steps: { C: { latestExecution: 3, result: { execution: 3, outcome: "completed" } } },
  }, { runStatus: "completed", iteration: 17 }));
  const finished = section(card, "C");
  assert.equal(finished.state, "completed");
  assert.equal(finished.count, 3);
  assert.match(finished.description, /✓\s*完了/);
  assert.match(finished.description, /3\s*回/);
  assert.doesNotMatch(finished.description, /回目|17\s*回|実行中/);
  assert.equal(section(card, "B").state, "skipped");
  assert.match(section(card, "B").description, /—\s*通らなかった/);
  assert.equal(card.stage, undefined);
  assert.equal(card.terminal, "COMPLETE");
});

for (const [status, mark, terminal] of [
  ["failed", /×\s*失敗/, undefined],
  ["aborted", /■\s*中止/, "ABORT"],
] as const) {
  test(`${status}を特定できる停止位置だけに付ける`, () => {
    const snapshot = {
      current: { stepId: "A", execution: 3 },
      steps: { A: { latestExecution: 3, result: { execution: 3, outcome: "completed" as const } } },
    };
    const stopped = project(linear, evidence({ ...snapshot, stopStepId: "A" }, { runStatus: status }));
    assert.equal(section(stopped, "A").state, status);
    assert.match(section(stopped, "A").description, mark);
    assert.equal(stopped.terminal, terminal);
    assert.ok(stopped.edges.every(({ to }) => to !== "ABORT"));
    assert.notEqual(section(stopped, "B").state, status);

    const unknownPosition = project(linear, evidence(snapshot, { runStatus: status }));
    assert.equal(unknownPosition.runStatus, status);
    assert.ok(unknownPosition.sections.every(({ state }) => state !== status && state !== "running"));
  });
}

test("別 run を交互に投影しても、位置・回数・履歴が混ざらず、入力を変更しない", () => {
  const first = evidence(knownA);
  const second = evidence({
    runId: runB,
    current: { stepId: "B", execution: 1 },
    counts: { complete: true, byStepId: { A: 1, B: 1 } },
    transitions: { complete: true, passages: [] },
  }, { runId: runB, currentName: "B の正式名" });
  const inputs = structuredClone([linear, first, second]);
  const a = project(linear, first);
  const expectedA = structuredClone(a);
  const b = project(linear, second);
  const expectedB = structuredClone(b);
  assert.deepEqual(a.stage, { index: 1, total: 2 });
  assert.deepEqual(b.stage, { index: 2, total: 2 });
  assert.equal(section(a, "A").count, 3);
  assert.equal(section(b, "A").count, 1);
  assert.equal(edge(a, bReturn).passageCount, 1);
  assert.equal(edge(b, bReturn).passageCount, 0);
  assert.deepEqual(project(linear, first), expectedA);
  assert.deepEqual(project(linear, second), expectedB);
  assert.deepEqual(a, expectedA);
  assert.deepEqual(b, expectedB);
  assert.deepEqual([linear, first, second], inputs);
});

test("構造だけの縮退では定義順の線なし区画に照合済みの状態と回数を残す", () => {
  const fallback = layout("A", [step("B", ["COMPLETE"]), step("A", ["B"], "A の正式名")], false);
  const card = project(fallback, evidence(knownA));
  assert.equal(card.stage, undefined);
  assert.deepEqual(card.edges, []);
  assert.deepEqual(card.branches, []);
  assert.deepEqual(card.sections.map(({ stepId }) => stepId), ["B", "A"]);
  assert.equal(section(card, "A").count, 3);
  assert.match(section(card, "A").description, /A の正式名.*▶\s*実行中|▶\s*実行中.*A の正式名/);
  assert.match(card.description, /経路不明/);
  assert.doesNotMatch(card.description, /段階中/);
});

test("そのほかの step を実行中は正式名を読めて、現在段階を表示しない", () => {
  const card = project(change, evidence({ current: { stepId: "isolated", execution: 1 } }));
  assert.equal(card.currentName, "isolated");
  assert.equal(card.stage, undefined);
  assert.match(card.description, /isolated/);
  assert.match(card.description, /実行中/);
  assert.doesNotMatch(card.description, /段階中/);
});

test("定義も記録もない旧応答はカード自身の現在名と状態を読める", () => {
  const { card } = evidence();
  assertCardTextOnly(project(null, { card }), card);
  const emptyTarget = { runStatus: "running" } as const;
  assertCardTextOnly(project(null, { card: emptyTarget }), emptyTarget);
});
