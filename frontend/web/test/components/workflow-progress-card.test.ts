import test from "node:test";
import assert from "node:assert/strict";
import { createElement, type ComponentType } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { JSDOM } from "jsdom";
import { WorkflowProgressCard } from "../../src/components/workflow-progress-card.tsx";
import {
  classifyWorkflow,
  projectCard,
  type CardEvidenceInput,
  type CardProjection,
  type CardSnapshotInput,
  type WorkflowGraph,
  type WorkflowNode,
} from "../../src/state/workflow-progress.ts";

type CardProps = Readonly<{ projection: CardProjection; detailHref: string }>;
const Card: ComponentType<CardProps> = WorkflowProgressCard;
const detailHref = "/runs/run%2F%E7%A2%BA%E8%AA%8D%20%237";
const detailText = "run の詳細を見る";
const identity = { definitionId: "change", version: "v1" };
const scope = { runId: "local/project/run", callPath: [] };

function step(id: string, name: string, ...destinations: string[]): WorkflowNode {
  return { id, name, kind: "agent", rules: destinations.map((next, ruleIndex) => ({ ruleIndex, next })) };
}

function definition(startId: string, nodes: readonly WorkflowNode[], complete = true) {
  const graph: WorkflowGraph = { ...identity, startId, nodes, singleLevel: true, complete };
  return {
    ...classifyWorkflow(graph),
    stepNamesById: Object.fromEntries(nodes.map(({ id, name }) => [id, name])),
  };
}

function evidence(snapshot: Partial<CardSnapshotInput>): CardEvidenceInput {
  return {
    card: { ...scope, currentName: "既存の現在名", runStatus: "running" },
    snapshot: { ...scope, ...identity, ...snapshot },
  };
}

const change = definition("start", [
  step("start", "作業開始", "develop"),
  step("develop", "変更を実装", "gate"),
  step("gate", "機械検査の正式名", "fix", "finish"),
  step("finish", "最終確認", "COMPLETE"),
  step("fix", "fix_machine_gate_format", "gate"),
]);
const changeEvidence = evidence({
  current: { stepId: "fix", execution: 2 },
  steps: {
    start: { latestExecution: 1, result: { execution: 1, outcome: "completed" } },
    develop: { latestExecution: 1, result: { execution: 1, outcome: "completed" } },
  },
  counts: { complete: true, byStepId: { start: 1, develop: 1, gate: 3, fix: 2 } },
  transitions: {
    complete: true,
    passages: [
      { from: "start", to: "develop", ruleIndex: 0, count: 1 },
      { from: "develop", to: "gate", ruleIndex: 0, count: 1 },
    ],
  },
});

function render(projection: CardProjection): Document {
  return new JSDOM(renderToStaticMarkup(createElement(Card, { projection, detailHref }))).window.document;
}

const normalize = (text: string) => text.replace(/\s+/g, " ").trim();
const hidden = '[hidden], [inert], [style*="display: none"], [style*="visibility: hidden"]';

function textWithout(element: Element, excluded: string): string {
  const copy = element.cloneNode(true) as Element;
  if (copy.matches(excluded)) return "";
  for (const child of copy.querySelectorAll(excluded)) child.remove();
  return normalize(copy.textContent ?? "");
}

function visibleText(element: Element): string {
  return textWithout(element, `${hidden}, .visually-hidden, style, script, template`);
}

// DOM で読み上げに渡す順序を検査する。ブラウザーのアクセシビリティツリーや CSS の計測は行わない。
function readingOrder(document: Document): string[] {
  const list = document.querySelector('ol, [role="list"]');
  assert.ok(list, "区画を順序のある一覧として読むための要素が必要");
  const inaccessible = `${hidden}, [aria-hidden="true"]`;
  assert.equal(list.closest(inaccessible), null, "区画一覧を読み上げから除外しない");

  return [...list.children].map((item) => {
    assert.ok(item.matches('li, [role="listitem"]'), "各区画を一覧の項目として公開する");
    assert.equal(item.closest(inaccessible), null, "区画を読み上げから除外しない");
    function references(attribute: "aria-labelledby" | "aria-describedby"): string {
      const ids = item.getAttribute(attribute);
      if (ids === null) return "";
      return ids.trim().split(/\s+/).map((id) => {
        const target = document.getElementById(id);
        assert.ok(target, `${attribute} の参照先 ${id} が必要`);
        return normalize(target.textContent ?? "");
      }).join(" ");
    }
    const name = references("aria-labelledby") || item.getAttribute("aria-label") || textWithout(item, inaccessible);
    return normalize(`${name} ${references("aria-describedby")}`);
  });
}

function assertReadingOrder(document: Document, expected: readonly (readonly string[])[]) {
  const actual = readingOrder(document);
  assert.equal(actual.length, expected.length, "主経路または縮退一覧と区画数が一致する");
  for (const [index, terms] of expected.entries()) {
    let offset = 0;
    for (const term of terms) {
      const position = actual[index].indexOf(term, offset);
      assert.ok(position >= 0, `区画 ${index + 1} に「${term}」が順に必要（${actual[index]}）`);
      offset = position + term.length;
    }
  }
}

function assertDetailLink(document: Document) {
  const links = [...document.querySelectorAll<HTMLAnchorElement>("a[href]")]
    .filter((anchor) => visibleText(anchor) === detailText);
  assert.equal(links.length, 1, "従来の文言で読める詳細リンクを1本置く");
  const [link] = links;
  assert.equal(link.getAttribute("href"), detailHref, "渡された符号化済みの URL を保つ");
  assert.equal(link.closest(`${hidden}, .visually-hidden, [aria-hidden="true"]`), null);
  assert.ok(link.tabIndex >= 0, "キーボードで詳細リンクに移動できる");
}

// SVG と CSS のどちらで描く場合も、線と区画を区別できるよう接続線自身を印付けする。
const connector = "[data-workflow-edge]";

test("通常の4段階では現在名・段階・枝回数を本文に出し、順に正式名と状態を読める", () => {
  const document = render(projectCard(change, changeEvidence));
  const text = visibleText(document.body);
  assert.ok(text.includes("fix_machine_gate_format"));
  assert.match(text, /4\s*段階中\s*3\s*つ目/);
  assert.match(text, /枝の step 実行 計 2\s*回/);
  assert.match(text, /実行中/);
  for (const mark of ["✓", "▶", "○"]) {
    assert.ok(text.includes(mark), `色を見なくても状態を区別できる記号 ${mark} が必要`);
  }
  assertReadingOrder(document, [
    ["作業開始", "完了", "1 回"],
    ["変更を実装", "完了", "1 回"],
    ["機械検査の正式名", "実行中", "3 回目"],
    ["最終確認", "未到達", "0 回"],
  ]);
  assert.ok(document.querySelector(connector), "通常表示には接続線がある");
  assertDetailLink(document);
});

function connectorBorderStyle(document: Document, from: string, to: string, ruleIndex: number): string {
  const edge = document.querySelector(
    `[data-workflow-edge="${ruleIndex}"][data-from="${from}"][data-to="${to}"]`,
  );
  assert.ok(edge, `${from} → ${to} の規則 ${ruleIndex} に対応する接続線が必要`);
  assert.ok(document.defaultView);
  return document.defaultView.getComputedStyle(edge).borderTopStyle;
}

test("通過を確認できた接続線は実線で描く", () => {
  const document = render(projectCard(change, changeEvidence));
  assert.equal(connectorBorderStyle(document, "start", "develop", 0), "solid");
});

test("履歴が完全で未通過を確認できた接続線は点線で描く", () => {
  const document = render(projectCard(change, changeEvidence));
  assert.equal(connectorBorderStyle(document, "gate", "finish", 1), "dotted");
});

test("履歴が不完全で通過の証拠がない接続線に線種を付けない", () => {
  const transitions = changeEvidence.snapshot?.transitions;
  assert.ok(transitions);
  const document = render(projectCard(change, {
    ...changeEvidence,
    snapshot: {
      ...changeEvidence.snapshot,
      transitions: { ...transitions, complete: false },
    },
  }));
  const style = connectorBorderStyle(document, "gate", "finish", 1);
  assert.ok(style === "" || style === "none", `通過不明の辺に線種 ${style} が付いている`);
});

const longName = `prepare_change_${"unbroken_workflow_identifier_".repeat(13)}final`;

test("長い現在名と読み上げの正式名を末尾まで保つ", () => {
  const graph = definition("A", [step("A", longName, "COMPLETE")]);
  const document = render(projectCard(graph, evidence({
    current: { stepId: "A", execution: 3 },
    counts: { complete: true, byStepId: { A: 3 } },
  })));
  assert.ok(visibleText(document.body).includes(longName));
  assertReadingOrder(document, [[longName, "実行中", "3 回目"]]);
  assertDetailLink(document);
});

test("18段階の区画を省略せず順に読み、7段階目の実行回数はその区画に付く", () => {
  const names = Array.from({ length: 18 }, (_, index) => `ワークフロー段階 ${index + 1} の正式名`);
  const graph = definition("1", names.map((name, index) =>
    step(String(index + 1), name, index === names.length - 1 ? "COMPLETE" : String(index + 2))));
  const document = render(projectCard(graph, evidence({
    current: { stepId: "7", execution: 3 },
    counts: { complete: true, byStepId: {
      ...Object.fromEntries(names.slice(0, 6).map((_, index) => [String(index + 1), 1])),
      "7": 3,
    } },
    steps: Object.fromEntries(names.slice(0, 6).map((_, index) => [
      String(index + 1), { latestExecution: 1, result: { execution: 1, outcome: "completed" as const } },
    ])),
  })));
  const text = visibleText(document.body);
  assert.match(text, /18\s*段階中\s*7\s*つ目/);
  assert.ok(text.includes(names[6]));
  assertReadingOrder(document, names.map((name, index) => {
    if (index < 6) return [name, "完了", "1 回"];
    if (index === 6) return [name, "実行中", "3 回目"];
    return [name, "未到達", "0 回"];
  }));
  assertDetailLink(document);
});

test("線なしの縮退は定義順・経路不明・照合できた状態と回数を表示する", () => {
  const graph = definition("A", [
    step("B", "定義先頭の確認", "COMPLETE"),
    step("A", longName, "B"),
  ], false);
  const document = render(projectCard(graph, evidence({
    current: { stepId: "A", execution: 3 },
    counts: { complete: true, byStepId: { A: 3 } },
    transitions: { complete: true, passages: [] },
  })));
  const text = visibleText(document.body);
  assert.ok(text.includes(longName));
  assert.match(text, /経路不明/);
  assert.match(text, /▶/);
  assert.doesNotMatch(text, /段階中/);
  assert.equal(document.querySelectorAll(connector).length, 0);
  assertReadingOrder(document, [
    ["定義先頭の確認", "未到達", "0 回"],
    [longName, "実行中", "3 回目"],
  ]);
  assertDetailLink(document);
});

for (const [runStatus, mark, state] of [
  ["failed", "×", "失敗"],
  ["aborted", "■", "中止"],
] as const) {
  test(`終了状態「${state}」と通らなかった区画を文字と記号で区別できる`, () => {
    const document = render(projectCard(change, {
      card: { ...changeEvidence.card, runStatus },
      snapshot: {
        ...changeEvidence.snapshot,
        current: { stepId: "gate", execution: 3 },
        stopStepId: "gate",
      },
    }));
    const text = visibleText(document.body);
    for (const term of [mark, state, "—"]) assert.ok(text.includes(term), `「${term}」が必要`);
    assertReadingOrder(document, [
      ["作業開始", "完了", "1 回"],
      ["変更を実装", "完了", "1 回"],
      ["機械検査の正式名", state, "3 回"],
      ["最終確認", "通らなかった", "0 回"],
    ]);
    assertDetailLink(document);
  });
}

test("定義版を照合できない場合は、現在名・状態・詳細リンクだけを出す", () => {
  const document = render(projectCard(change, {
    ...changeEvidence,
    snapshot: { ...changeEvidence.snapshot, version: "other-version" },
  }));
  const text = visibleText(document.body);
  assert.ok(text.includes("既存の現在名"));
  assert.match(text, /実行中/);
  assert.doesNotMatch(text, /段階中|回|経路不明|fix_machine_gate_format/);
  assert.equal(document.querySelector(`ol, [role="list"], ${connector}`), null);
  assertDetailLink(document);
});

test("定義のない旧応答でも現在名、run の状態、従来の詳細導線を読める", () => {
  const projection = projectCard(null, {
    card: { currentName: "旧応答の現在名", runStatus: "running" },
  });
  const document = render(projection);
  const text = visibleText(document.body);
  assert.ok(text.includes("旧応答の現在名"));
  assert.match(text, /実行中/);
  assert.doesNotMatch(text, /段階中|回|経路不明/);
  assert.equal(document.querySelector(`ol, [role="list"], ${connector}`), null);
  assertDetailLink(document);
});
