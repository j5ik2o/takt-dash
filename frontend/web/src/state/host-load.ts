import type { HostLoad, HostLoadLevel, HostLoadStatus } from "../proto/taktdash";
import { enumFromWireOrUnrecognizedName, HOST_LOAD_LEVEL, HOST_LOAD_STATUS } from "./proto-values";
import { toDate } from "./restore-detail";

export const HIGH_CPU_PERCENT_THRESHOLD = 90.0;
export const HIGH_MEMORY_PERCENT_THRESHOLD = 90.0;
const GIB_BYTES = 1024 ** 3;

const recordOf = (value: unknown): Record<string, unknown> =>
  value !== null && typeof value === "object" ? (value as Record<string, unknown>) : {};

const asOptionalNonNegativeFinite = (value: unknown): number | undefined => {
  if (typeof value === "number" && Number.isFinite(value) && value >= 0) {
    return value;
  }
  return undefined;
};

// proto JSON では uint64 が文字列として送られる場合があるため、非負の有限整数として安全に復元する。
const asOptionalNonNegativeInteger = (value: unknown): number | undefined => {
  if (typeof value === "number") {
    return Number.isSafeInteger(value) && value >= 0 ? value : undefined;
  }
  if (typeof value === "string" && /^\d+$/.test(value)) {
    const parsed = Number(value);
    return Number.isSafeInteger(parsed) && parsed >= 0 ? parsed : undefined;
  }
  return undefined;
};

/** 未知の名称・数値を UNSPECIFIED(0) へフォールバックする寛容デコード。 */
export function hostLoadStatusFromWire(value: unknown): HostLoadStatus {
  if (value === undefined || value === null) {
    return HOST_LOAD_STATUS.UNSPECIFIED;
  }
  const decoded = enumFromWireOrUnrecognizedName("HostLoadStatus", value);
  if (decoded === HOST_LOAD_STATUS.OK || decoded === HOST_LOAD_STATUS.UNAVAILABLE) {
    return decoded;
  }
  return HOST_LOAD_STATUS.UNSPECIFIED;
}

/** 未知の名称・数値を UNSPECIFIED(0) へフォールバックする寛容デコード。 */
export function hostLoadLevelFromWire(value: unknown): HostLoadLevel {
  if (value === undefined || value === null) {
    return HOST_LOAD_LEVEL.UNSPECIFIED;
  }
  const decoded = enumFromWireOrUnrecognizedName("HostLoadLevel", value);
  if (decoded === HOST_LOAD_LEVEL.NORMAL || decoded === HOST_LOAD_LEVEL.HIGH) {
    return decoded;
  }
  return HOST_LOAD_LEVEL.UNSPECIFIED;
}

/** SSE / RSC の wire 表現から HostLoad を復元する。欠落・非オブジェクトは undefined。 */
export function toHostLoad(raw: unknown): HostLoad | undefined {
  if (raw === undefined || raw === null || typeof raw !== "object") {
    return undefined;
  }
  const value = recordOf(raw);
  return {
    status: hostLoadStatusFromWire(value.status),
    sampledAt: toDate(value.sampledAt),
    level: hostLoadLevelFromWire(value.level),
    cpuUsagePercent: asOptionalNonNegativeFinite(value.cpuUsagePercent),
    memoryUsedBytes: asOptionalNonNegativeInteger(value.memoryUsedBytes),
    memoryTotalBytes: asOptionalNonNegativeInteger(value.memoryTotalBytes),
    loadAvg1m: asOptionalNonNegativeFinite(value.loadAvg1m),
    loadAvg5m: asOptionalNonNegativeFinite(value.loadAvg5m),
    loadAvg15m: asOptionalNonNegativeFinite(value.loadAvg15m),
    cpuLogicalCores: asOptionalNonNegativeInteger(value.cpuLogicalCores),
  };
}

export function isHighHostLoad(hostLoad: HostLoad | undefined): boolean {
  return (
    hostLoad !== undefined &&
    hostLoad.status === HOST_LOAD_STATUS.OK &&
    hostLoad.level === HOST_LOAD_LEVEL.HIGH
  );
}

export type HostLoadDisplay = {
  high: boolean;
  cpuText: string;
  cpuHigh: boolean;
  memoryText: string;
  memoryHigh: boolean;
  loadText: string;
  loadHigh: boolean;
};

export function formatHostLoadDisplay(hostLoad: HostLoad): HostLoadDisplay {
  const cpuPercent = hostLoad.cpuUsagePercent;
  const cpuText = cpuPercent !== undefined ? `CPU ${cpuPercent.toFixed(1)}%` : "CPU 計測中";
  const cpuHigh = cpuPercent !== undefined && cpuPercent >= HIGH_CPU_PERCENT_THRESHOLD;

  const used = hostLoad.memoryUsedBytes;
  const total = hostLoad.memoryTotalBytes;
  let memoryText = "メモリ 不明";
  let memoryHigh = false;
  if (used !== undefined && total !== undefined && total > 0) {
    const usedGib = (used / GIB_BYTES).toFixed(1);
    const totalGib = (total / GIB_BYTES).toFixed(1);
    const pct = Math.min(100, Math.max(0, (used / total) * 100));
    memoryText = `メモリ ${usedGib} / ${totalGib} GiB (${Math.round(pct)}%)`;
    memoryHigh = pct >= HIGH_MEMORY_PERCENT_THRESHOLD;
  }

  const l1 = hostLoad.loadAvg1m;
  const l5 = hostLoad.loadAvg5m;
  const l15 = hostLoad.loadAvg15m;
  const cores = hostLoad.cpuLogicalCores;
  const coresSuffix = cores !== undefined && cores > 0 ? `（コア ${cores}）` : "";
  const loadText =
    l1 !== undefined && l5 !== undefined && l15 !== undefined
      ? `load ${l1.toFixed(2)} / ${l5.toFixed(2)} / ${l15.toFixed(2)}${coresSuffix}`
      : `load 不明${coresSuffix}`;
  const loadHigh =
    cores !== undefined &&
    cores > 0 &&
    ((l1 !== undefined && l1 > cores) || (l5 !== undefined && l5 > cores));

  return {
    high: hostLoad.level === HOST_LOAD_LEVEL.HIGH,
    cpuText,
    cpuHigh,
    memoryText,
    memoryHigh,
    loadText,
    loadHigh,
  };
}
