import test from "node:test";
import assert from "node:assert/strict";
import { DashboardState } from "../../src/proto/taktdash.ts";
import { buildOverviewView } from "../../src/state/dashboard.ts";
import {
  formatHostLoadDisplay,
  hostLoadLevelFromWire,
  hostLoadStatusFromWire,
  isHighHostLoad,
  toHostLoad,
} from "../../src/state/host-load.ts";
import { HOST_LOAD_LEVEL, HOST_LOAD_STATUS } from "../../src/state/proto-values.ts";
import { restoreDashboardState } from "../../src/state/restore-state.ts";
import { createDashboardState, NOW } from "../support/fixtures.ts";

const GIB = 1024 ** 3;

test("hostLoadStatusFromWire / hostLoadLevelFromWire は未知値を UNSPECIFIED へフォールバックする", () => {
  assert.equal(hostLoadStatusFromWire(undefined), HOST_LOAD_STATUS.UNSPECIFIED);
  assert.equal(hostLoadStatusFromWire("HOST_LOAD_STATUS_OK"), HOST_LOAD_STATUS.OK);
  assert.equal(hostLoadStatusFromWire("HOST_LOAD_STATUS_UNAVAILABLE"), HOST_LOAD_STATUS.UNAVAILABLE);
  assert.equal(hostLoadStatusFromWire("HOST_LOAD_STATUS_FUTURE"), HOST_LOAD_STATUS.UNSPECIFIED);
  assert.equal(hostLoadStatusFromWire(99), HOST_LOAD_STATUS.UNSPECIFIED);

  assert.equal(hostLoadLevelFromWire(null), HOST_LOAD_LEVEL.UNSPECIFIED);
  assert.equal(hostLoadLevelFromWire("HOST_LOAD_LEVEL_NORMAL"), HOST_LOAD_LEVEL.NORMAL);
  assert.equal(hostLoadLevelFromWire("HOST_LOAD_LEVEL_HIGH"), HOST_LOAD_LEVEL.HIGH);
  assert.equal(hostLoadLevelFromWire("HOST_LOAD_LEVEL_UNKNOWN"), HOST_LOAD_LEVEL.UNSPECIFIED);
  assert.equal(hostLoadLevelFromWire(-1), HOST_LOAD_LEVEL.UNSPECIFIED);
});

test("toHostLoad は uint64 文字列と正常値を復元し、NaN・負数・不正文字列を除外する", () => {
  assert.equal(toHostLoad(undefined), undefined);
  assert.equal(toHostLoad(null), undefined);

  const restored = toHostLoad({
    status: "HOST_LOAD_STATUS_OK",
    sampledAt: "2026-12-02T01:09:00.000Z",
    level: "HOST_LOAD_LEVEL_HIGH",
    cpuUsagePercent: 38.7,
    memoryUsedBytes: String(40 * GIB),
    memoryTotalBytes: String(64 * GIB),
    loadAvg1m: 16.5,
    loadAvg5m: 14.2,
    loadAvg15m: 10.0,
    cpuLogicalCores: 14,
  });
  assert.ok(restored);
  assert.equal(restored.status, HOST_LOAD_STATUS.OK);
  assert.equal(restored.level, HOST_LOAD_LEVEL.HIGH);
  assert.equal(restored.cpuUsagePercent, 38.7);
  assert.equal(restored.memoryUsedBytes, 40 * GIB);
  assert.equal(restored.memoryTotalBytes, 64 * GIB);
  assert.equal(restored.cpuLogicalCores, 14);
  assert.equal(isHighHostLoad(restored), true);

  const sanitized = toHostLoad({
    status: 1,
    level: 1,
    cpuUsagePercent: Number.NaN,
    memoryUsedBytes: "-5",
    memoryTotalBytes: "not-a-number",
    loadAvg1m: -1,
    loadAvg5m: Number.POSITIVE_INFINITY,
    loadAvg15m: 2.0,
    cpuLogicalCores: -2,
  });
  assert.ok(sanitized);
  assert.equal(sanitized.cpuUsagePercent, undefined);
  assert.equal(sanitized.memoryUsedBytes, undefined);
  assert.equal(sanitized.memoryTotalBytes, undefined);
  assert.equal(sanitized.loadAvg1m, undefined);
  assert.equal(sanitized.loadAvg5m, undefined);
  assert.equal(sanitized.loadAvg15m, 2.0);
  assert.equal(sanitized.cpuLogicalCores, undefined);
});

test("formatHostLoadDisplay は正常・初回未確定・欠損・高負荷を正しく整形する", () => {
  const normal = formatHostLoadDisplay({
    status: HOST_LOAD_STATUS.OK,
    sampledAt: NOW,
    level: HOST_LOAD_LEVEL.NORMAL,
    cpuUsagePercent: 38.74,
    memoryUsedBytes: Math.round(38.2 * GIB),
    memoryTotalBytes: 64 * GIB,
    loadAvg1m: 8.85,
    loadAvg5m: 7.61,
    loadAvg15m: 6.43,
    cpuLogicalCores: 14,
  });
  assert.equal(normal.high, false);
  assert.equal(normal.cpuText, "CPU 38.7%");
  assert.equal(normal.cpuHigh, false);
  assert.equal(normal.memoryText, "メモリ 38.2 / 64.0 GiB (60%)");
  assert.equal(normal.memoryHigh, false);
  assert.equal(normal.loadText, "load 8.85 / 7.61 / 6.43（コア 14）");
  assert.equal(normal.loadHigh, false);

  const initial = formatHostLoadDisplay({
    status: HOST_LOAD_STATUS.OK,
    sampledAt: NOW,
    level: HOST_LOAD_LEVEL.HIGH,
    cpuUsagePercent: undefined,
    memoryUsedBytes: Math.round(59 * GIB),
    memoryTotalBytes: 64 * GIB,
    loadAvg1m: 15.0,
    loadAvg5m: 10.0,
    loadAvg15m: 8.0,
    cpuLogicalCores: 14,
  });
  assert.equal(initial.high, true);
  assert.equal(initial.cpuText, "CPU 計測中");
  assert.equal(initial.cpuHigh, false);
  assert.equal(initial.memoryHigh, true);
  assert.equal(initial.loadHigh, true);

  const missing = formatHostLoadDisplay({
    status: HOST_LOAD_STATUS.OK,
    sampledAt: undefined,
    level: HOST_LOAD_LEVEL.NORMAL,
  });
  assert.equal(missing.memoryText, "メモリ 不明");
  assert.equal(missing.loadText, "load 不明");
});

test("restoreDashboardState と buildOverviewView は hostLoad の復元と高負荷異常バナーを反映する", () => {
  const base = createDashboardState();
  const state: DashboardState = {
    ...base,
    servers: [
      {
        ...base.servers[0],
        hostLoad: {
          status: HOST_LOAD_STATUS.OK,
          sampledAt: NOW,
          level: HOST_LOAD_LEVEL.HIGH,
          cpuUsagePercent: 95.0,
          memoryUsedBytes: 58 * GIB,
          memoryTotalBytes: 64 * GIB,
          loadAvg1m: 20.0,
          loadAvg5m: 18.0,
          loadAvg15m: 12.0,
          cpuLogicalCores: 14,
        },
      },
      {
        serverId: "dgx-spark",
        name: "DGX Spark",
        kind: "DGX",
        connected: true,
        lastReadAt: NOW,
        writeOnly: false,
        hostLoad: undefined,
      },
    ],
  };

  const restored = restoreDashboardState(DashboardState.toJSON(state));
  assert.equal(restored.servers[0].hostLoad?.level, HOST_LOAD_LEVEL.HIGH);
  assert.equal(restored.servers[1].hostLoad, undefined);

  const overview = buildOverviewView(restored, NOW, true);
  assert.equal(overview.highLoadServers.length, 1);
  assert.equal(overview.highLoadServers[0].serverId, base.servers[0].serverId);
  assert.equal(overview.hasAnomalies, true);
});
