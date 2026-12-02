import assert from "node:assert/strict";
import { describe, it } from "node:test";
import {
  restoredStateNoticeText,
  runDetailRestoredNoticeText,
  sidebarRestoredNoticeText,
  summarizeRestoredCache,
} from "../../src/state/restored-cache.ts";
import { restoreDashboardState } from "../../src/state/restore-state.ts";
import type { ProjectLike } from "../../src/state/project-like.ts";

const makeProject = (overrides: Partial<ProjectLike> = {}): ProjectLike => ({
  name: "takt-dash",
  about: "ダッシュボード",
  serverId: "mac-mini",
  completedTasks24h: 0,
  connected: false,
  lastReadAt: new Date("2026-12-01T01:30:00Z"),
  connectionState: 0,
  concurrency: 1,
  ...overrides,
});

describe("restored-cache", () => {
  it("全プロジェクト復元中なら最古の lastReadAt を使った全体注記を返す", () => {
    const summary = summarizeRestoredCache([
      makeProject({ name: "a", restoredFromCache: true, lastReadAt: new Date("2026-12-01T02:00:00Z") }),
      makeProject({ name: "b", restoredFromCache: true, lastReadAt: new Date("2026-12-01T01:30:00Z") }),
    ]);
    assert.equal(summary.allRestored, true);
    assert.deepEqual(summary.restoredProjects, ["a", "b"]);
    assert.equal(summary.earliestLastReadAt?.toISOString(), "2026-12-01T01:30:00.000Z");

    const text = restoredStateNoticeText(summary);
    assert.ok(text !== undefined);
    assert.match(text, /前回の保存状態を表示しています/);
    assert.match(text, /最終読み取り:/);
  });

  it("一部プロジェクトのみ復元中なら対象プロジェクト名を含む注記を返す", () => {
    const summary = summarizeRestoredCache([
      makeProject({ name: "fresh", restoredFromCache: false, connected: true }),
      makeProject({ name: "stale-proj", restoredFromCache: true }),
    ]);
    assert.equal(summary.allRestored, false);
    assert.deepEqual(summary.restoredProjects, ["stale-proj"]);

    const text = restoredStateNoticeText(summary);
    assert.ok(text !== undefined);
    assert.match(text, /一部のプロジェクト（stale-proj）/);
  });

  it("通常状態（restoredFromCache がすべて false）では注記を返さない", () => {
    const projects = [makeProject({ restoredFromCache: false, connected: true })];
    const summary = summarizeRestoredCache(projects);
    assert.equal(restoredStateNoticeText(summary), undefined);
    assert.equal(sidebarRestoredNoticeText(projects), undefined);
  });

  it("run 詳細で restoredFromCache=true のとき注記を返し、false のとき返さない", () => {
    const notice = runDetailRestoredNoticeText({
      restoredFromCache: true,
      serverLastReadAt: new Date("2026-12-01T01:30:00Z"),
    });
    assert.ok(notice !== undefined);
    assert.match(notice, /前回の保存状態をもとに表示しています/);
    assert.equal(runDetailRestoredNoticeText({ restoredFromCache: false, serverLastReadAt: undefined }), undefined);
  });

  it("restoreDashboardState は restoredFromCache/persistedAt を復元し、旧 backend 欠落時は false/undefined になる", () => {
    const restored = restoreDashboardState({
      readAt: "2026-12-01T01:30:00.000Z",
      servers: [],
      projects: [
        {
          name: "with-cache",
          about: "",
          serverId: "mac-mini",
          completedTasks24h: 0,
          connected: false,
          lastReadAt: "2026-12-01T01:30:00.000Z",
          connectionState: 0,
          concurrency: 1,
          restoredFromCache: true,
          persistedAt: "2026-12-01T01:30:05.000Z",
        },
        {
          name: "legacy-backend",
          about: "",
          serverId: "mac-mini",
          completedTasks24h: 0,
          connected: true,
          lastReadAt: "2026-12-01T01:35:00.000Z",
          connectionState: 1,
          concurrency: 1,
        },
      ],
      goals: [],
      runs: [],
      pendingDecisions: [],
    });
    assert.equal(restored.projects[0]?.restoredFromCache, true);
    assert.equal(restored.projects[0]?.persistedAt?.toISOString(), "2026-12-01T01:30:05.000Z");
    assert.equal(restored.projects[1]?.restoredFromCache, false);
    assert.equal(restored.projects[1]?.persistedAt, undefined);
  });
});
