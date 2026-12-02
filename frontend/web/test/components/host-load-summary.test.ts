import test from "node:test";
import assert from "node:assert/strict";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { OverviewContent } from "../../src/components/overview-content.tsx";
import { buildOverviewView } from "../../src/state/dashboard.ts";
import { HOST_LOAD_LEVEL, HOST_LOAD_STATUS } from "../../src/state/proto-values.ts";
import { createDashboardState, NOW } from "../support/fixtures.ts";
import type { HostLoad } from "../../src/proto/taktdash.ts";

const GIB = 1024 ** 3;

const renderOverviewWithHostLoad = (hostLoad: HostLoad | undefined): string => {
  const base = createDashboardState();
  const state = {
    ...base,
    pendingDecisions: [],
    servers: [
      {
        ...base.servers[0],
        connected: true,
        hostLoad,
      },
    ],
  };
  const view = buildOverviewView(state, NOW, true);
  return renderToStaticMarkup(createElement(OverviewContent, { view, disconnected: false }));
};

test("正常時のホスト負荷は CPU・メモリ・load average・論理コア数・取得時刻を表示する", () => {
  const html = renderOverviewWithHostLoad({
    status: HOST_LOAD_STATUS.OK,
    sampledAt: new Date("2026-12-02T01:09:00.000Z"),
    level: HOST_LOAD_LEVEL.NORMAL,
    cpuUsagePercent: 38.7,
    memoryUsedBytes: Math.round(38.2 * GIB),
    memoryTotalBytes: 64 * GIB,
    loadAvg1m: 8.85,
    loadAvg5m: 7.61,
    loadAvg15m: 6.43,
    cpuLogicalCores: 14,
  });
  assert.match(html, /CPU 38\.7%/);
  assert.match(html, /メモリ 38\.2 \/ 64\.0 GiB \(60%\)/);
  assert.match(html, /load 8\.85 \/ 7\.61 \/ 6\.43（コア 14）/);
  assert.match(html, /取得.*10:09/);
  assert.doesNotMatch(html, /高負荷/);
});

test("初回サイクルで CPU 使用率が未確定のときは「CPU 計測中」と表示する", () => {
  const html = renderOverviewWithHostLoad({
    status: HOST_LOAD_STATUS.OK,
    sampledAt: new Date("2026-12-02T01:09:00.000Z"),
    level: HOST_LOAD_LEVEL.NORMAL,
    cpuUsagePercent: undefined,
    memoryUsedBytes: 32 * GIB,
    memoryTotalBytes: 64 * GIB,
    loadAvg1m: 3.1,
    loadAvg5m: 2.5,
    loadAvg15m: 2.0,
    cpuLogicalCores: 14,
  });
  assert.match(html, /CPU 計測中/);
});

test("高負荷時はサーバーカードを強調し、高負荷バッジと概要異常バナーを表示する", () => {
  const html = renderOverviewWithHostLoad({
    status: HOST_LOAD_STATUS.OK,
    sampledAt: new Date("2026-12-02T01:09:00.000Z"),
    level: HOST_LOAD_LEVEL.HIGH,
    cpuUsagePercent: 92.4,
    memoryUsedBytes: 59 * GIB,
    memoryTotalBytes: 64 * GIB,
    loadAvg1m: 18.5,
    loadAvg5m: 15.2,
    loadAvg15m: 11.0,
    cpuLogicalCores: 14,
  });
  assert.match(html, /server-line host-load-high/);
  assert.match(html, /class="host-load-alert" role="status">高負荷</);
  assert.match(html, /metric-high/);
  assert.match(html, /のホスト負荷が高水準です。/);
});

test("取得失敗時は「ホスト負荷を取得できません」と取得試行時刻を表示する", () => {
  const html = renderOverviewWithHostLoad({
    status: HOST_LOAD_STATUS.UNAVAILABLE,
    sampledAt: new Date("2026-12-02T01:09:00.000Z"),
    level: HOST_LOAD_LEVEL.UNSPECIFIED,
  });
  assert.match(html, /host-load-unavailable/);
  assert.match(html, /ホスト負荷を取得できません/);
  assert.match(html, /10:09 時点/);
  assert.doesNotMatch(html, /のホスト負荷が高水準です。/);
});

test("リモートサーバーや未設定（undefined / UNSPECIFIED）ではホスト負荷欄を描画しない", () => {
  const omitted = renderOverviewWithHostLoad(undefined);
  assert.doesNotMatch(omitted, /class="host-load/);
  assert.doesNotMatch(omitted, /ホスト負荷を取得できません/);

  const unspecified = renderOverviewWithHostLoad({
    status: HOST_LOAD_STATUS.UNSPECIFIED,
    sampledAt: undefined,
    level: HOST_LOAD_LEVEL.UNSPECIFIED,
  });
  assert.doesNotMatch(unspecified, /class="host-load/);
});
