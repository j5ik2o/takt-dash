import assert from "node:assert/strict";
import { describe, it } from "node:test";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { RestoredStateNotice } from "../../src/components/restored-state-notice.tsx";
import { Sidebar } from "../../src/components/sidebar.tsx";
import { CONNECTION_STATE } from "../../src/state/proto-values.ts";
import { summarizeRestoredCache } from "../../src/state/restored-cache.ts";

describe("RestoredStateNotice と Sidebar の復元表示", () => {
  it("復元表示中は role=status の注記を描画し、通常状態では何も描画しない", () => {
    const staleSummary = summarizeRestoredCache([
      {
        name: "takt-dash",
        about: "",
        serverId: "mac-mini",
        completedTasks24h: 0,
        connected: false,
        lastReadAt: new Date("2026-12-01T01:30:00Z"),
        connectionState: 0,
        concurrency: 1,
        restoredFromCache: true,
      },
    ]);
    const html = renderToStaticMarkup(createElement(RestoredStateNotice, { summary: staleSummary }));
    assert.match(html, /role="status"/);
    assert.match(html, /前回の保存状態を表示しています/);

    const liveSummary = summarizeRestoredCache([
      {
        name: "takt-dash",
        about: "",
        serverId: "mac-mini",
        completedTasks24h: 0,
        connected: true,
        lastReadAt: new Date("2026-12-01T01:35:00Z"),
        connectionState: CONNECTION_STATE.CONNECTED,
        concurrency: 1,
        restoredFromCache: false,
      },
    ]);
    assert.equal(renderToStaticMarkup(createElement(RestoredStateNotice, { summary: liveSummary })), "");
  });

  it("Sidebar フッターに復元表示中の注記を出し、通常状態では消える", () => {
    const baseProps = {
      snapshotLoaded: true,
      servers: [
        {
          serverId: "mac-mini",
          name: "Mac mini",
          kind: "Mac mini",
          connected: false,
          lastReadAt: new Date("2026-12-01T01:30:00Z"),
          writeOnly: false,
        },
      ],
      pendingCount: 0,
      readAt: new Date("2026-12-01T01:30:00Z"),
      frontendBuild: { commit: "abc1234", branch: "main" },
      backendBuild: { commit: "abc1234", branch: "main" },
    };

    const staleHtml = renderToStaticMarkup(
      createElement(Sidebar, {
        ...baseProps,
        projects: [
          {
            name: "takt-dash",
            about: "",
            serverId: "mac-mini",
            completedTasks24h: 0,
            connected: false,
            lastReadAt: new Date("2026-12-01T01:30:00Z"),
            connectionState: 0,
            concurrency: 1,
            restoredFromCache: true,
          },
        ],
      }),
    );
    assert.match(staleHtml, /前回の保存状態を表示中/);

    const liveHtml = renderToStaticMarkup(
      createElement(Sidebar, {
        ...baseProps,
        projects: [
          {
            name: "takt-dash",
            about: "",
            serverId: "mac-mini",
            completedTasks24h: 0,
            connected: true,
            lastReadAt: new Date("2026-12-01T01:35:00Z"),
            connectionState: CONNECTION_STATE.CONNECTED,
            concurrency: 1,
            restoredFromCache: false,
          },
        ],
      }),
    );
    assert.doesNotMatch(liveHtml, /前回の保存状態を表示中/);
  });
});
