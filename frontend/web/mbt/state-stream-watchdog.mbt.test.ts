// specs/quint/state-stream-watchdog/stateStreamWatchdog.qnt（fixed）の --mbt トレースを
// frontend/web/src/components/state-stream.ts（openStateStream）へリプレイする Quint MBT パイロット。
import test from "node:test";
import assert from "node:assert/strict";
import path from "node:path";
import { defineDriver, run, stateCheck } from "@firfi/quint-connect";
import {
  openStateStream,
  type EventSourceLike,
  type StateStream,
} from "../src/components/state-stream.ts";

const TICK_MS = 5_000;
const STALE_TIMEOUT_TICKS = 8;
const STALE_TIMEOUT_MS = STALE_TIMEOUT_TICKS * TICK_MS;
const SPEC_PATH = path.resolve(
  import.meta.dirname,
  "../../../specs/quint/state-stream-watchdog/stateStreamWatchdog.qnt",
);
const DEFAULT_QUINT_BIN = path.resolve(
  import.meta.dirname,
  "../../../node_modules/.bin/quint",
);

const itfInt: {
  readonly "~standard": {
    readonly version: 1;
    readonly vendor: string;
    readonly validate: (
      value: unknown,
    ) => { readonly value: number } | { readonly issues: ReadonlyArray<{ readonly message: string }> };
    readonly types?: { readonly input: unknown; readonly output: number };
  };
} = {
  "~standard": {
    version: 1,
    vendor: "takt-dash-mbt",
    validate(value: unknown) {
      if (typeof value === "bigint") {
        return { value: Number(value) };
      }
      if (typeof value === "number" && Number.isInteger(value)) {
        return { value };
      }
      return { issues: [{ message: `Expected bigint or integer, got ${typeof value}` }] };
    },
  },
};

class FakeEventSource implements EventSourceLike {
  onmessage: ((event: { data: string }) => void) | null = null;
  onerror: ((event: unknown) => void) | null = null;
  closed = false;
  close(): void {
    this.closed = true;
  }
}

type ScheduledTimer = {
  run: () => void;
  delayMs: number;
  scheduledAtMono: number;
  cancelled: boolean;
  fired: boolean;
};

class FakeScheduler {
  readonly entries: ScheduledTimer[] = [];
  constructor(private readonly getMonoNow: () => number) {}

  readonly schedule = (callback: () => void, delayMs: number): (() => void) => {
    const entry: ScheduledTimer = {
      run: callback,
      delayMs,
      scheduledAtMono: this.getMonoNow(),
      cancelled: false,
      fired: false,
    };
    this.entries.push(entry);
    return () => {
      entry.cancelled = true;
    };
  };

  activeEntries(): ScheduledTimer[] {
    return this.entries.filter((entry) => !entry.cancelled && !entry.fired);
  }

  fireActive(): void {
    const active = this.activeEntries();
    assert.equal(active.length, 1, `有効なタイマーが 1 本のはずですが ${active.length} 本あります`);
    const entry = active[0]!;
    entry.fired = true;
    entry.run();
  }
}

type ProjectedState = {
  closed: boolean;
  disconnected: boolean;
  activeConn: number;
  nextConn: number;
  closedConns: number[];
  lastAppliedConn: number;
  pendingReconnects: number;
  watchdogArmed: boolean;
  watchdogDeadlineMono: number | null;
};

const validPayloadJson = (connId: number): string =>
  JSON.stringify({
    readAt: "2026-11-13T07:30:00.000Z",
    servers: [{ serverId: `conn-${connId}`, name: `conn-${connId}` }],
  });

const parseAppliedConn = (serverId: string | undefined): number => {
  if (serverId === undefined || !serverId.startsWith("conn-")) {
    return -1;
  }
  return Number(serverId.slice("conn-".length));
};

const extractSpecState = (raw: unknown): ProjectedState => {
  const rec = raw as Record<string, unknown>;
  const prefix = "fixed::stateStreamWatchdog::";
  const connsMap = rec[`${prefix}conns`] as Map<bigint, { tag: string }>;
  const closedConns: number[] = [];
  for (const [id, status] of connsMap.entries()) {
    if (status.tag === "Closed") {
      closedConns.push(Number(id));
    }
  }
  closedConns.sort((a, b) => a - b);
  const watchdogArmed = Boolean(rec[`${prefix}watchdogArmed`]);
  return {
    closed: Boolean(rec[`${prefix}closed`]),
    disconnected: Boolean(rec[`${prefix}disconnected`]),
    activeConn: Number(rec[`${prefix}activeConn`]),
    nextConn: Number(rec[`${prefix}nextConn`]),
    closedConns,
    lastAppliedConn: Number(rec[`${prefix}lastAppliedConn`]),
    pendingReconnects: Number(rec[`${prefix}pendingReconnects`]),
    watchdogArmed,
    watchdogDeadlineMono: watchdogArmed ? Number(rec[`${prefix}watchdogDeadlineMono`]) : null,
  };
};

const statesEqual = (spec: ProjectedState, impl: ProjectedState): boolean =>
  spec.closed === impl.closed &&
  spec.disconnected === impl.disconnected &&
  spec.activeConn === impl.activeConn &&
  spec.nextConn === impl.nextConn &&
  spec.lastAppliedConn === impl.lastAppliedConn &&
  spec.pendingReconnects === impl.pendingReconnects &&
  spec.watchdogArmed === impl.watchdogArmed &&
  spec.watchdogDeadlineMono === impl.watchdogDeadlineMono &&
  spec.closedConns.length === impl.closedConns.length &&
  spec.closedConns.every((id, index) => id === impl.closedConns[index]);

const createWatchdogDriver = () =>
  defineDriver(
    {
      init: {},
      tick: {},
      goHalfOpen: {},
      deliverMessage: { id: itfInt },
      receiveInvalidMessage: {},
      deliverError: { id: itfInt },
      watchdogFire: {},
      wakeFromSleep: { jump: itfInt },
      rewindWallClock: { delta: itfInt },
      reconnectFire: {},
      closeStream: {},
    },
    () => {
      let monoNow = 0;
      let wallNow = 0;
      let closed = false;
      let disconnected = false;
      let lastAppliedConn = -1;
      const sources: FakeEventSource[] = [];
      const reconnectScheduler = new FakeScheduler(() => monoNow);
      const watchdogScheduler = new FakeScheduler(() => monoNow);
      let stream: StateStream | undefined;

      const activeConnId = (): number => {
        const openIds = sources
          .map((source, id) => (source.closed ? -1 : id))
          .filter((id) => id >= 0);
        assert.ok(openIds.length <= 1, `未クローズ接続が複数残っています: ${openIds.join(",")}`);
        return openIds[0] ?? -1;
      };

      return {
        init: () => {
          monoNow = 0;
          wallNow = 0;
          closed = false;
          disconnected = false;
          lastAppliedConn = -1;
          sources.length = 0;
          reconnectScheduler.entries.length = 0;
          watchdogScheduler.entries.length = 0;
          stream = openStateStream({
            url: "/api/state",
            staleTimeoutMs: STALE_TIMEOUT_MS,
            now: () => wallNow * TICK_MS,
            createEventSource: () => {
              const source = new FakeEventSource();
              sources.push(source);
              return source;
            },
            scheduleReconnect: reconnectScheduler.schedule,
            scheduleWatchdog: watchdogScheduler.schedule,
            onState: (state) => {
              disconnected = false;
              lastAppliedConn = parseAppliedConn(state.servers[0]?.serverId);
            },
            onError: () => {
              disconnected = true;
            },
          });
        },
        tick: () => {
          monoNow += 1;
          wallNow += 1;
        },
        goHalfOpen: () => {
          // ネットワーク半開き（onerror を出さずに無音になる環境遷移）は openStateStream 側への通知なし。
        },
        deliverMessage: ({ id }) => {
          sources[id]?.onmessage?.({ data: validPayloadJson(id) });
        },
        receiveInvalidMessage: () => {
          const activeId = activeConnId();
          assert.ok(activeId >= 0, "receiveInvalidMessage は有効な接続が存在するときのみ発火します");
          try {
            sources[activeId]?.onmessage?.({ data: "{invalid json" });
          } catch {
            // JSON.parse / DomainPrimitiveError の同期例外を捕捉し、状態不変を stateCheck で検証する。
          }
        },
        deliverError: ({ id }) => {
          sources[id]?.onerror?.(new Event("error"));
        },
        watchdogFire: () => {
          watchdogScheduler.fireActive();
        },
        wakeFromSleep: ({ jump }) => {
          wallNow += jump;
          stream?.checkStale();
        },
        rewindWallClock: ({ delta }) => {
          wallNow -= delta;
        },
        reconnectFire: () => {
          reconnectScheduler.fireActive();
        },
        closeStream: () => {
          closed = true;
          stream?.close();
        },
        getState: (): ProjectedState => {
          const activeWatchdogs = watchdogScheduler.activeEntries();
          assert.ok(
            activeWatchdogs.length <= 1,
            `見張りタイマーが複数残っています: ${activeWatchdogs.length}`,
          );
          const watchdog = activeWatchdogs[0];
          const closedConns = sources
            .map((source, id) => (source.closed ? id : -1))
            .filter((id) => id >= 0);
          return {
            closed,
            disconnected,
            activeConn: activeConnId(),
            nextConn: sources.length,
            closedConns,
            lastAppliedConn,
            pendingReconnects: reconnectScheduler.activeEntries().length,
            watchdogArmed: watchdog !== undefined,
            watchdogDeadlineMono:
              watchdog === undefined ? null : watchdog.scheduledAtMono + watchdog.delayMs / TICK_MS,
          };
        },
      };
    },
  );

test("openStateStream が stateStreamWatchdog.qnt（fixed）の 50 トレースと一致する", async () => {
  const result = await run({
    spec: SPEC_PATH,
    main: "fixed",
    backend: "rust",
    quintBin: process.env.QUINT_BIN ?? DEFAULT_QUINT_BIN,
    nTraces: 50,
    maxSteps: 40,
    seed: "0x383",
    driver: createWatchdogDriver(),
    stateCheck: stateCheck(extractSpecState, statesEqual),
  });
  assert.equal(result.tracesReplayed, 50);
  assert.equal(result.seed, "0x383");
});
