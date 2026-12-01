// issue #281 フェーズ 1 の RED テスト（設計書 `docs/design/issue-281.md` §6.3・§8 項目 5）。
//
// concurrency_unknown を受けたときの Web 復元・複数プロジェクト合計分母・概要表示の契約を固定する。
import test from "node:test";
import assert from "node:assert/strict";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { JSDOM } from "jsdom";
import { DashboardState } from "../../src/proto/taktdash.ts";
import { createDashboardState, NOW } from "../support/fixtures.ts";
import { restoreDashboardState } from "../../src/state/restore-state.ts";
import { buildOverviewView } from "../../src/state/dashboard.ts";
import { OverviewContent } from "../../src/components/overview-content.tsx";

const wireOf = (state: DashboardState): Record<string, unknown> =>
  JSON.parse(JSON.stringify(DashboardState.toJSON(state))) as Record<string, unknown>;

test("RED 項目 5: concurrencyUnknown=true を 0 や 1 に丸めず不明として復元し、混在時の合計分母と割合バーを出さない", () => {
  const base = createDashboardState();
  const knownProject = base.projects[0]!;
  const wire = wireOf(base);
  const rawProjects = wire.projects as Record<string, unknown>[];
  const baseProject = rawProjects[0]!;

  // 1 件目は既知上限 3（旧応答と同じく concurrencyUnknown なし）、2 件目は上限不明（concurrency=0, concurrencyUnknown=true）。
  wire.projects = [
    { ...baseProject, name: knownProject.name, concurrency: 3 },
    { ...baseProject, name: "remote-repo", concurrency: 0, concurrencyUnknown: true },
  ];

  const restored = restoreDashboardState(wire);
  const restoredKnown = restored.projects.find((project) => project.name === knownProject.name);
  const restoredUnknown = restored.projects.find((project) => project.name === "remote-repo");

  assert.equal(restoredKnown?.concurrency, 3, "旧応答・既知上限のプロジェクトは正数のまま復元されること");
  assert.equal(
    restoredUnknown?.concurrency,
    undefined,
    "concurrencyUnknown=true のプロジェクトは 0 や 1 へ正規化せず undefined（不明）として復元されること",
  );

  const view = buildOverviewView(restored, NOW, true);
  assert.equal(
    view.runLimit,
    undefined,
    "既知と不明が混在する複数プロジェクト合計では既知分だけの部分合計（3）を分母にせず undefined（不明）とすること",
  );

  const html = renderToStaticMarkup(createElement(OverviewContent, { view, disconnected: false }));
  const document = new JSDOM(html).window.document;
  const text = document.body.textContent ?? "";

  assert.match(text, /上限不明|上限は不明/, "概要画面と読み上げに上限不明の表現が出ること");
  assert.doesNotMatch(text, /\/\s*3\s*件/, "混在時に既知分だけの部分合計（/ 3 件）を分母表示しないこと");
  assert.doesNotMatch(text, /同時実行の上限は\s*0\s*件です/, "不明プロジェクトの上限を 0 件と表示しないこと");
});
