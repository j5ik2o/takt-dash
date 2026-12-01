import test from "node:test";
import assert from "node:assert/strict";
import { classifyWorkflow } from "../../src/state/workflow-progress.ts";

type Rule = Readonly<{ ruleIndex: number; next?: string; returnValue?: string }>;
type WorkflowNode = Readonly<{
  id: string;
  name: string;
  kind: string;
  rules: readonly Rule[];
}>;
type WorkflowGraph = Readonly<{
  definitionId: string;
  version: string;
  singleLevel: boolean;
  complete: boolean;
  startId: string | null;
  nodes: readonly WorkflowNode[];
}>;

type Edge = Readonly<{ from: string; to: string; ruleIndex: number }>;
type Branch = Readonly<{ from: string; to: string; stepIds: readonly string[] }>;
type ClassifiedLayout = Readonly<{
  kind: "classified";
  mainPath: readonly string[];
  selectedEdges: readonly Edge[];
  directEdges: readonly Edge[];
  branches: readonly Branch[];
  otherStepIds: readonly string[];
}>;
type FallbackLayout = Readonly<{
  kind: "fallback";
  orderedStepIds: readonly string[];
  reason: string;
  mainPath?: readonly string[];
  selectedEdges?: readonly Edge[];
  directEdges?: readonly Edge[];
  branches?: readonly Branch[];
}>;

// 設計の入出力を先に具体化し、製品の型に対する代入で契約を検査する。
const classify: (graph: WorkflowGraph) => (ClassifiedLayout | FallbackLayout) &
  Pick<WorkflowGraph, "definitionId" | "version"> = classifyWorkflow;

const step = (id: string, destinations: readonly string[], kind = "agent"): WorkflowNode => ({
  id,
  name: id,
  kind,
  rules: destinations.map((next, ruleIndex) => ({ ruleIndex, next })),
});

const graph = (startId: string | null, nodes: readonly WorkflowNode[]): WorkflowGraph => ({
  definitionId: "workflow",
  version: "v1",
  singleLevel: true,
  complete: true,
  startId,
  nodes,
});

function assertMembership(input: WorkflowGraph, layout: ClassifiedLayout, label?: string) {
  const members = [
    ...layout.mainPath,
    ...layout.branches.flatMap((branch) => branch.stepIds),
    ...layout.otherStepIds,
  ];
  assert.deepEqual(members.sort(), input.nodes.map((node) => node.id).sort(), label);
}

function classified(input: WorkflowGraph, label?: string): ClassifiedLayout {
  const layout = classify(input);
  assert.ok(layout.kind === "classified", label);
  assert.equal(layout.definitionId, input.definitionId, label);
  assert.equal(layout.version, input.version, label);
  assertMembership(input, layout, label);
  return layout;
}

function assertFallback(input: WorkflowGraph, label?: string) {
  const layout = classify(input);
  assert.ok(layout.kind === "fallback", label);
  assert.equal(layout.definitionId, input.definitionId, label);
  assert.equal(layout.version, input.version, label);
  assert.deepEqual(layout.orderedStepIds, input.nodes.map((node) => node.id), label);
  assert.match(layout.reason, /\S/, label);
  assert.deepEqual(layout.mainPath ?? [], [], label);
  assert.deepEqual(layout.selectedEdges ?? [], [], label);
  assert.deepEqual(layout.directEdges ?? [], [], label);
  assert.deepEqual(layout.branches ?? [], [], label);
}

const compareBranches = (left: Branch, right: Branch) =>
  left.from.localeCompare(right.from) || left.to.localeCompare(right.to);

test("変更用 workflow の 11 step は主経路 4 段と修正 6＋1 の組になる", () => {
  const machineFixes = [
    "fix_machine_gate_fmt",
    "fix_machine_gate_clippy",
    "fix_machine_gate_test",
    "fix_machine_gate_typecheck",
    "fix_machine_gate_lint",
    "fix_machine_gate_proto_check",
  ];
  const input = {
    ...graph("mark_in_progress", [
      step("mark_in_progress", ["develop"], "system"),
      step("develop", ["machine_gate", "ABORT"], "workflow_call"),
      step("machine_gate", [...machineFixes, "aislop_gate", "ABORT"], "system"),
      step("aislop_gate", ["COMPLETE", "fix_aislop_gate"], "system"),
      ...machineFixes.map((id) => step(id, ["machine_gate", "ABORT"])),
      step("fix_aislop_gate", ["machine_gate", "ABORT"]),
    ]),
    definitionId: "taktdash-change",
  };
  const layout = classified(input);
  assert.deepEqual(layout.mainPath, ["mark_in_progress", "develop", "machine_gate", "aislop_gate"]);
  assert.deepEqual(layout.selectedEdges, [
    { from: "mark_in_progress", to: "develop", ruleIndex: 0 },
    { from: "develop", to: "machine_gate", ruleIndex: 0 },
    { from: "machine_gate", to: "aislop_gate", ruleIndex: 6 },
    { from: "aislop_gate", to: "COMPLETE", ruleIndex: 0 },
  ]);
  assert.deepEqual([...layout.branches].sort(compareBranches), [
    { from: "aislop_gate", to: "machine_gate", stepIds: ["fix_aislop_gate"] },
    { from: "machine_gate", to: "machine_gate", stepIds: machineFixes },
  ]);
  assert.deepEqual(layout.otherStepIds, []);
  assert.ok(layout.directEdges.every((edge) => edge.to !== "ABORT"));
});

test("直線の 4 step は開始 step を数え、終端を段階から外す", () => {
  const layout = classified(graph("plan", [
    step("plan", ["coding"]),
    step("coding", ["review"]),
    step("review", ["supervise"]),
    step("supervise", ["COMPLETE"]),
  ]));
  assert.deepEqual(layout.mainPath, ["plan", "coding", "review", "supervise"]);
  assert.deepEqual(layout.branches, []);
  assert.deepEqual(layout.otherStepIds, []);
});

test("短い経路を先に採り、長い経路は COMPLETE に合流する枝になる", () => {
  const layout = classified(graph("A", [
    step("A", ["X", "B"]),
    step("B", ["COMPLETE"]),
    step("Y", ["COMPLETE"]),
    step("X", ["Y"]),
  ]));
  assert.deepEqual(layout.mainPath, ["A", "B"]);
  assert.deepEqual(layout.branches, [{ from: "A", to: "COMPLETE", stepIds: ["Y", "X"] }]);
});

test("同長なら規則番号の辞書順で決め、番号の交換で選択が反転する", () => {
  for (const [bRule, cRule, selected, branch] of [
    [10, 2, "C", "B"],
    [2, 10, "B", "C"],
  ] as const) {
    const layout = classified(graph("start", [
      step("C", ["join"]),
      step("start", ["A"]),
      {
        ...step("A", []),
        rules: [
          { ruleIndex: 0, next: "A" },
          { ruleIndex: bRule, next: "B" },
          { ruleIndex: cRule, next: "C" },
        ],
      },
      step("B", ["join"]),
      step("join", ["COMPLETE"]),
    ]));
    assert.deepEqual(layout.mainPath, ["start", "A", selected, "join"]);
    assert.deepEqual(layout.selectedEdges[1], { from: "A", to: selected, ruleIndex: 2 });
    assert.deepEqual(layout.branches, [{ from: "A", to: "join", stepIds: [branch] }]);
    assert.ok(layout.directEdges.some((edge) =>
      edge.from === "A" && edge.to === "A" && edge.ruleIndex === 0));
  }
});

test("同じ行き先の異番号の規則は両方を保持し、小さい番号だけを主経路に採る", () => {
  const layout = classified(graph("A", [
    {
      ...step("A", []),
      rules: [
        { ruleIndex: 9, next: "B" },
        { ruleIndex: 2, next: "B" },
      ],
    },
    step("B", ["COMPLETE"]),
  ]));
  assert.deepEqual(layout.mainPath, ["A", "B"]);
  assert.deepEqual(layout.selectedEdges, [
    { from: "A", to: "B", ruleIndex: 2 },
    { from: "B", to: "COMPLETE", ruleIndex: 0 },
  ]);
  assert.deepEqual(
    layout.directEdges.filter((edge) => edge.from === "A").sort((a, b) => a.ruleIndex - b.ruleIndex),
    [
      { from: "A", to: "B", ruleIndex: 2 },
      { from: "A", to: "B", ruleIndex: 9 },
    ],
  );
});

test("開始 step の規則 0 が COMPLETE でも残りを探索し、輪と孤立点を分ける", () => {
  const layout = classified(graph("A", [
    step("U", []),
    step("A", ["COMPLETE", "X"]),
    step("X", ["A", "ABORT"]),
  ]));
  assert.deepEqual(layout.mainPath, ["A"]);
  assert.deepEqual(layout.selectedEdges, [{ from: "A", to: "COMPLETE", ruleIndex: 0 }]);
  assert.deepEqual(layout.branches, [{ from: "A", to: "A", stepIds: ["X"] }]);
  assert.deepEqual(layout.otherStepIds, ["U"]);
});

test("内部に閉路がある枝と別成分を、同じ入口・出口の組に併合する", () => {
  const layout = classified(graph("A", [
    step("Y", ["X", "A"]),
    step("Z", ["A"]),
    step("A", ["COMPLETE", "X", "Z"]),
    step("X", ["Y"]),
  ]));
  assert.deepEqual(layout.branches, [{ from: "A", to: "A", stepIds: ["Y", "Z", "X"] }]);
  assert.deepEqual(layout.otherStepIds, []);
});

test("出口に届かないメンバーが一人でもいれば、弱連結成分全体がそのほかになる", () => {
  const layout = classified(graph("A", [
    step("T", ["T"]),
    step("A", ["COMPLETE", "X"]),
    step("X", ["A", "T"]),
  ]));
  assert.deepEqual(layout.mainPath, ["A"]);
  assert.deepEqual(layout.branches, []);
  assert.deepEqual(layout.otherStepIds, ["T", "X"]);
});

for (const [label, fromB, fromX, fromY] of [
  ["入口が複数の枝", ["COMPLETE", "X"], ["Y"], ["B"]],
  ["出口が複数の枝", ["COMPLETE"], ["Y", "A"], ["B"]],
  ["出口のない閉路", ["COMPLETE"], ["Y", "ABORT"], ["X"]],
] as const) {
  test(`${label}は主経路を保ってそのほかに置く`, () => {
    const layout = classified(graph("A", [
      step("Y", fromY),
      step("B", fromB),
      step("X", fromX),
      step("A", ["B", "X"]),
    ]));
    assert.deepEqual(layout.mainPath, ["A", "B"]);
    assert.deepEqual(layout.branches, []);
    assert.deepEqual(layout.otherStepIds, ["Y", "X"]);
  });
}

test("開始から到達不能な枝と未対応の孤立点は主経路を縮退させない", () => {
  const layout = classified(graph("A", [
    { ...step("U", [], "unknown"), rules: [{ ruleIndex: 0, returnValue: "value" }] },
    step("Z", ["B"]),
    step("B", ["COMPLETE"]),
    step("A", ["B"]),
  ]));
  assert.deepEqual(layout.mainPath, ["A", "B"]);
  assert.deepEqual(layout.branches, []);
  assert.deepEqual(layout.otherStepIds, ["U", "Z"]);
});

const validGraph = graph("A", [step("B", ["COMPLETE"]), step("A", ["B"])]);
const invalidGraphs: readonly [string, WorkflowGraph][] = [
  ["開始 ID の欠落", { ...validGraph, startId: null }],
  ["開始 ID が未知", { ...validGraph, startId: "missing" }],
  ["重複 ID", graph("A", [...validGraph.nodes, step("A", ["COMPLETE"])])],
  ["予約終端 COMPLETE との衝突", graph("A", [...validGraph.nodes, step("COMPLETE", [])])],
  ["予約終端 ABORT との衝突", graph("A", [...validGraph.nodes, step("ABORT", [])])],
  ["定義が不完全", { ...validGraph, complete: false }],
  ["単一階層を確認できない", { ...validGraph, singleLevel: false }],
  ["空の定義", graph(null, [])],
  ["COMPLETE がない閉路", graph("A", [step("B", ["A"]), step("A", ["B"])])],
  ["COMPLETE は到達不能", graph("A", [step("B", ["COMPLETE"]), step("A", ["A"])])],
  ["開始から ABORT のみ", graph("A", [step("A", ["ABORT"])])],
  ["早い COMPLETE の後ろに未知の next", graph("A", [step("A", ["COMPLETE", "missing"])])],
  ["到達可能な未対応 kind", graph("A", [step("A", ["COMPLETE", "X"]), step("X", [], "unknown")])],
  [
    "到達可能な step の規則番号が重複",
    graph("A", [
      { ...step("B", []), rules: [{ ruleIndex: 0, next: "A" }, { ruleIndex: 0, next: "ABORT" }] },
      step("A", ["COMPLETE", "B"]),
    ]),
  ],
  [
    "到達可能な returnValue のみの規則",
    graph("A", [
      { ...step("B", []), rules: [{ ruleIndex: 0, returnValue: "value" }] },
      step("A", ["COMPLETE", "B"]),
    ]),
  ],
  [
    "到達可能な next と returnValue の併記",
    graph("A", [
      { ...step("B", []), rules: [{ ruleIndex: 0, next: "A", returnValue: "value" }] },
      step("A", ["COMPLETE", "B"]),
    ]),
  ],
];

for (const [label, input] of invalidGraphs) {
  test(`${label}なら定義順の線なし一覧に縮退する`, () => {
    assertFallback(input);
  });
}

// ノードごとの初回到達を記録せず、規則を並べ替えずに全単純経路を列挙する。
function completePaths(input: WorkflowGraph): Edge[][] {
  const paths: Edge[][] = [];

  function visit(id: string, visited: ReadonlySet<string>, path: readonly Edge[]) {
    if (id === "COMPLETE") {
      paths.push([...path]);
      return;
    }
    if (id === "ABORT" || visited.has(id)) return;

    const node = input.nodes.find((candidate) => candidate.id === id);
    assert.ok(node);
    const nextVisited = new Set([...visited, id]);
    for (const { ruleIndex, next } of node.rules) {
      assert.ok(next);
      visit(next, nextVisited, [...path, { from: id, to: next, ruleIndex }]);
    }
  }

  assert.ok(input.startId);
  visit(input.startId, new Set(), []);
  return paths;
}

function comparePaths(left: readonly Edge[], right: readonly Edge[]): number {
  if (left.length !== right.length) return left.length - right.length;
  for (const [index, edge] of left.entries()) {
    const order = edge.ruleIndex - right[index].ruleIndex;
    if (order !== 0) return order;
  }
  return 0;
}

test("小さな有向グラフの全組合せで最短・同着順・所属一意性・入力の不変性を照合する", () => {
  const candidateEdges: readonly Edge[] = [
    { from: "A", to: "B", ruleIndex: 10 },
    { from: "A", to: "C", ruleIndex: 2 },
    { from: "A", to: "A", ruleIndex: 0 },
    { from: "A", to: "ABORT", ruleIndex: 1 },
    { from: "B", to: "C", ruleIndex: 4 },
    { from: "B", to: "COMPLETE", ruleIndex: 5 },
    { from: "C", to: "A", ruleIndex: 1 },
    { from: "C", to: "B", ruleIndex: 7 },
    { from: "C", to: "COMPLETE", ruleIndex: 8 },
  ];

  for (let mask = 0; mask < 2 ** candidateEdges.length; mask += 1) {
    const edges = candidateEdges.filter((_, index) => (mask & (1 << index)) !== 0);
    const input = graph("A", ["C", "B", "A"].map((id) => ({
      ...step(id, []),
      rules: edges.filter((edge) => edge.from === id)
        .map(({ to, ruleIndex }) => ({ next: to, ruleIndex })),
    })));
    const before = structuredClone(input);
    const [shortest] = completePaths(input).sort(comparePaths);
    const label = `辺の組合せ ${mask}`;
    if (shortest === undefined) {
      assertFallback(input, label);
    } else {
      const layout = classified(input, label);
      assert.deepEqual(layout.mainPath, shortest.map((edge) => edge.from), label);
      assert.deepEqual(layout.selectedEdges, shortest, label);
    }
    assert.deepEqual(input, before, label);
  }
});
