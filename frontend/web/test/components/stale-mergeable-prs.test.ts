// issue #135：マージ可能 PR 滞留の復元互換・概要画面表示・リンク安全性・アクセシビリティのテスト。
import test from "node:test";
import assert from "node:assert/strict";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { OverviewContent } from "../../src/components/overview-content.tsx";
import { buildOverviewView } from "../../src/state/dashboard.ts";
import { restoreDashboardState } from "../../src/state/restore-state.ts";

test("旧 backend 応答（staleMergeablePrs / mergeablePrStaleMinutes 欠落）を安全に復元する", () => {
  const restored = restoreDashboardState({
    thresholds: { pendingDecisionStaleMinutes: 240, runLogSilentMinutes: 10 },
  });
  assert.deepEqual(restored.staleMergeablePrs, []);
  assert.equal(restored.thresholds?.mergeablePrStaleMinutes, 30);

  // 新 backend が 0 を送出した場合は 30 で上書きせず 0 を保つ
  const zeroRestored = restoreDashboardState({
    thresholds: { pendingDecisionStaleMinutes: 240, runLogSilentMinutes: 10, mergeablePrStaleMinutes: 0 },
  });
  assert.equal(zeroRestored.thresholds?.mergeablePrStaleMinutes, 0);
});

test("滞留 PR 0 件の概要画面は滞留パネルを出さず 3 タイル構成を保つ", () => {
  const now = new Date("2026-12-02T10:00:00Z");
  const state = restoreDashboardState({
    readAt: now.toISOString(),
    servers: [{ serverId: "mini", name: "Mac mini", kind: "local", connected: true, writeOnly: false }],
    projects: [
      {
        name: "takt-dash",
        about: "test",
        serverId: "mini",
        completedTasks24h: 1,
        concurrency: 2,
        connected: true,
        lastReadAt: now.toISOString(),
        connectionState: 1,
      },
    ],
  });
  const view = buildOverviewView(state, now, true);
  assert.equal(view.hasAnomalies, false);
  assert.equal(view.staleMergeablePrs.length, 0);

  const html = renderToStaticMarkup(createElement(OverviewContent, { view, disconnected: false }));
  assert.doesNotMatch(html, /stale-pr-callout/);
  assert.doesNotMatch(html, /マージ可能なまま滞留しているプルリクエスト/);
  const tileCount = (html.match(/class="tile(?:\s|")/g) ?? []).length;
  assert.equal(tileCount, 3);
});

test("滞留 PR 1 件以上の概要画面はバナーと直接リンクを表示し、不正 URL はリンク化しない", () => {
  const now = new Date("2026-12-02T10:45:00Z");
  const state = restoreDashboardState({
    readAt: now.toISOString(),
    servers: [{ serverId: "mini", name: "Mac mini", kind: "local", connected: true, writeOnly: false }],
    projects: [
      {
        name: "takt-dash",
        about: "test",
        serverId: "mini",
        completedTasks24h: 1,
        concurrency: 2,
        connected: true,
        lastReadAt: now.toISOString(),
        connectionState: 1,
      },
    ],
    staleMergeablePrs: [
      {
        serverId: "mini",
        project: "takt-dash",
        number: 131,
        url: "https://github.com/j5ik2o/takt-dash/pull/131",
        title: "fix: stale mergeable PR",
        goalId: "goal-131",
        mergeableSince: "2026-12-02T10:00:00Z",
      },
      {
        serverId: "mini",
        project: "takt-dash",
        number: 999,
        url: "javascript:alert(1)",
        title: "unsafe url",
        mergeableSince: "2026-12-02T10:10:00Z",
      },
    ],
  });
  const view = buildOverviewView(state, now, true);
  assert.equal(view.hasAnomalies, true);
  assert.equal(view.staleMergeablePrs.length, 2);
  assert.equal(view.staleMergeablePrs[0]?.number, 131);
  assert.equal(view.staleMergeablePrs[0]?.staleMinutes, 45);

  const html = renderToStaticMarkup(createElement(OverviewContent, { view, disconnected: false }));
  assert.match(html, /マージ可能なまま滞留しているプルリクエストが 2件あります。/);
  assert.match(html, /aria-labelledby="h-stale-mergeable-prs"/);
  assert.match(html, /href="https:\/\/github\.com\/j5ik2o\/takt-dash\/pull\/131"/);
  assert.match(html, /target="_blank"/);
  assert.match(html, /rel="noopener noreferrer"/);
  assert.match(html, /aria-label="takt-dash のプルリクエスト #131 を GitHub で開く"/);
  assert.doesNotMatch(html, /javascript:alert/);
});
