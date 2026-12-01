// specs/quint/state-stream-relay/stateStreamRelay.qnt（fixed）の --mbt トレースを
// frontend/web/src/server/state-relay.ts（relayStateStream）と
// frontend/web/src/server/screen-streams.ts（createScreenStreams）へリプレイする Quint MBT。
import test from "node:test";
import assert from "node:assert/strict";
import { EventEmitter } from "node:events";
import path from "node:path";
import { defineDriver, run, stateCheck } from "@firfi/quint-connect";
import { DashboardState } from "../src/proto/taktdash.ts";
import { createScreenStreams, type ScreenStreams } from "../src/server/screen-streams.ts";
import {
  RELAY_HIGH_WATER_MARK,
  relayStateStream,
  type WatchStream,
} from "../src/server/state-relay.ts";
import { captureWatchLog } from "../test/support/watch-log.ts";

const SPEC_PATH = path.resolve(
  import.meta.dirname,
  "../../../specs/quint/state-stream-relay/stateStreamRelay.qnt",
);
const DEFAULT_QUINT_BIN = path.resolve(
  import.meta.dirname,
  "../../../node_modules/.bin/quint",
);

const MAX_CONNS = 5;
const SCREEN_IDS = [
  "00000000000000000000000000000000",
  "11111111111111111111111111111111",
] as const;

const MODEL_ACTIONS = [
  "connect",
  "closeTab",
  "breakPath",
  "dropRequest",
  "arrive",
  "abortArrives",
  "backendEnds",
  "tcpTimeout",
  "nextCancels",
  "backendEmits",
  "nextReads",
  "relayPulls",
] as const;

const itfInt: {
  readonly "~standard": {
    readonly version: 1;
    readonly vendor: string;
    readonly validate: (
      value: unknown,
    ) =>
      | { readonly value: number }
      | { readonly issues: ReadonlyArray<{ readonly message: string }> };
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

class FakeWatchStream extends EventEmitter implements WatchStream {
  cancels = 0;
  destroys = 0;
  ended = false;

  cancel(): void {
    this.cancels += 1;
  }

  destroy(): void {
    this.destroys += 1;
  }

  isAlive(): boolean {
    return this.cancels === 0 && !this.ended;
  }
}

const versions = new WeakMap<DashboardState, number>();
const stateOf = (version: number): DashboardState => {
  const state = DashboardState.create({});
  versions.set(state, version);
  return state;
};
const encode = (state: DashboardState): Uint8Array =>
  new TextEncoder().encode(String(versions.get(state)));
const decode = (chunk: Uint8Array): number => Number(new TextDecoder().decode(chunk));

const flushMicrotasks = async (): Promise<void> => {
  await Promise.resolve();
  await Promise.resolve();
};

type Phase = "Unused" | "InFlight" | "Open" | "Closed" | "Dropped";

type ProjectedConn = {
  screen: number;
  attempt: number;
  phase: Phase;
  arrived: boolean;
  releases: number;
  backendTask: boolean;
  cancelCalled: boolean;
  produced: number;
  queueLength: number | null;
  lastDelivered: number | null;
  outOfOrder: boolean;
};

type ProjectedState = {
  nextConn: number;
  arrivals: number;
  registry: [number, number];
  conns: ProjectedConn[];
};

type SpecConnRaw = {
  screen: bigint;
  attempt: bigint;
  phase: { tag: Phase };
  arrived: boolean;
  releases: bigint;
  backendTask: boolean;
  cancelCalled: boolean;
  produced: bigint;
  queue: bigint[];
  lastDelivered: bigint;
  outOfOrder: boolean;
};

const extractSpecState = (raw: unknown): ProjectedState => {
  const rec = raw as Record<string, unknown>;
  const prefix = "fixed::stateStreamRelay::";
  const regMap = rec[`${prefix}registry`] as Map<bigint, bigint>;
  const connsMap = rec[`${prefix}conns`] as Map<bigint, SpecConnRaw>;
  const conns: ProjectedConn[] = [];
  for (let id = 0; id < MAX_CONNS; id += 1) {
    const c = connsMap.get(BigInt(id));
    assert.ok(c !== undefined, `仕様状態に接続 ${id} がありません`);
    const phase = c.phase.tag;
    conns.push({
      screen: Number(c.screen),
      attempt: Number(c.attempt),
      phase,
      arrived: Boolean(c.arrived),
      releases: Number(c.releases),
      backendTask: Boolean(c.backendTask),
      cancelCalled: Boolean(c.cancelCalled),
      produced: Number(c.produced),
      queueLength: phase === "Open" ? c.queue.length : null,
      lastDelivered: c.cancelCalled ? null : Number(c.lastDelivered),
      outOfOrder: Boolean(c.outOfOrder),
    });
  }
  return {
    nextConn: Number(rec[`${prefix}nextConn`]),
    arrivals: Number(rec[`${prefix}arrivals`]),
    registry: [Number(regMap.get(BigInt(0)) ?? BigInt(-1)), Number(regMap.get(BigInt(1)) ?? BigInt(-1))],
    conns,
  };
};

const connsEqual = (a: ProjectedConn, b: ProjectedConn): boolean =>
  a.screen === b.screen &&
  a.attempt === b.attempt &&
  a.phase === b.phase &&
  a.arrived === b.arrived &&
  a.releases === b.releases &&
  a.backendTask === b.backendTask &&
  a.cancelCalled === b.cancelCalled &&
  a.produced === b.produced &&
  a.queueLength === b.queueLength &&
  a.lastDelivered === b.lastDelivered &&
  a.outOfOrder === b.outOfOrder;

const statesEqual = (spec: ProjectedState, impl: ProjectedState): boolean =>
  spec.nextConn === impl.nextConn &&
  spec.arrivals === impl.arrivals &&
  spec.registry[0] === impl.registry[0] &&
  spec.registry[1] === impl.registry[1] &&
  spec.conns.length === impl.conns.length &&
  spec.conns.every((conn, idx) => connsEqual(conn, impl.conns[idx]!));

type ClientSlot = {
  attempt: number;
  live: number;
  tabOpen: boolean;
};

type ConnSlot = {
  screen: number;
  attempt: number;
  preArrivalPhase: "Unused" | "InFlight" | "Dropped";
  arrived: boolean;
  rejected: boolean;
  releases: number;
  cancelCalled: boolean;
  produced: number;
  lastDelivered: number;
  outOfOrder: boolean;
  stream: FakeWatchStream | undefined;
  abort: AbortController | undefined;
  reader: ReadableStreamDefaultReader<Uint8Array> | undefined;
  controller: ReadableStreamDefaultController<Uint8Array> | undefined;
  capturedPull: (() => void) | undefined;
  resolvePullGate: (() => void) | undefined;
  pullPending: boolean;
};

const emptyConn = (): ConnSlot => ({
  screen: -1,
  attempt: 0,
  preArrivalPhase: "Unused",
  arrived: false,
  rejected: false,
  releases: 0,
  cancelCalled: false,
  produced: 0,
  lastDelivered: 0,
  outOfOrder: false,
  stream: undefined,
  abort: undefined,
  reader: undefined,
  controller: undefined,
  capturedPull: undefined,
  resolvePullGate: undefined,
  pullPending: false,
});

const releasePullGate = async (conn: ConnSlot): Promise<void> => {
  if (conn.resolvePullGate !== undefined) {
    const resolve = conn.resolvePullGate;
    conn.resolvePullGate = undefined;
    conn.pullPending = false;
    resolve();
    await flushMicrotasks();
  }
};

const OriginalReadableStream = globalThis.ReadableStream;

/**
 * 本物の ReadableStream を使いつつ、pull() の実行タイミングだけを Promise ゲートで調停して
 * Quint 仕様の nextReads と relayPulls の分離を再現する薄いテスト専用アダプタ。
 */
const openControlledRelay = (
  conn: ConnSlot,
  screens: ScreenStreams,
  observedRegistry: [number, number],
  id: number,
): ReadableStream<Uint8Array> | undefined => {
  const ticket = { screen: SCREEN_IDS[conn.screen]!, attempt: conn.attempt };
  const abort = new AbortController();
  conn.abort = abort;

  globalThis.ReadableStream = class ControlledReadableStream<
    R = unknown,
  > extends OriginalReadableStream<R> {
    constructor(
      underlyingSource: UnderlyingDefaultSource<R>,
      strategy?: QueuingStrategy<R>,
    ) {
      const wrappedSource: UnderlyingDefaultSource<R> = {
        ...underlyingSource,
        start(controller) {
          conn.controller =
            controller as unknown as ReadableStreamDefaultController<Uint8Array>;
          return underlyingSource.start?.(controller);
        },
        pull(controller) {
          conn.capturedPull = () => {
            underlyingSource.pull?.(controller);
          };
          conn.pullPending = true;
          return new Promise<void>((resolve) => {
            conn.resolvePullGate = () => {
              conn.pullPending = false;
              resolve();
            };
          });
        },
      };
      super(wrappedSource, strategy);
    }
  } as unknown as typeof ReadableStream;

  try {
    return relayStateStream({
      openStream: () => {
        assert.equal(conn.stream, undefined, `接続 ${id} の WatchStream が二度開かれました`);
        const stream = new FakeWatchStream();
        conn.stream = stream;
        return stream;
      },
      signal: abort.signal,
      admit: (close) => {
        const admission = screens.admit(ticket, close);
        if (admission === undefined) {
          return undefined;
        }
        observedRegistry[conn.screen] = id;
        return {
          release: () => {
            conn.releases += 1;
            admission.release();
            if (observedRegistry[conn.screen] === id) {
              observedRegistry[conn.screen] = -1;
            }
          },
        };
      },
      ticket,
      encode,
    });
  } finally {
    globalThis.ReadableStream = OriginalReadableStream;
  }
};

type ReplayStats = {
  steps: number;
  actions: Map<string, number>;
};

const createRelayDriver = (stats: ReplayStats) =>
  defineDriver(
    {
      init: {},
      step: {},
      connect: { s: itfInt },
      closeTab: { s: itfInt },
      breakPath: { id: itfInt },
      dropRequest: { id: itfInt },
      arrive: { id: itfInt },
      abortArrives: { id: itfInt },
      backendEnds: { id: itfInt },
      tcpTimeout: { id: itfInt },
      nextCancels: { id: itfInt },
      backendEmits: { id: itfInt },
      nextReads: { id: itfInt },
      relayPulls: { id: itfInt },
    },
    () => {
      let initialized = false;
      let screens: ScreenStreams = createScreenStreams();
      let nextConn = 0;
      let arrivals = 0;
      const observedRegistry: [number, number] = [-1, -1];
      let clients: [ClientSlot, ClientSlot] = [
        { attempt: 0, live: -1, tabOpen: true },
        { attempt: 0, live: -1, tabOpen: true },
      ];
      let conns: ConnSlot[] = Array.from({ length: MAX_CONNS }, emptyConn);

      const recordAction = (name: string): void => {
        stats.steps += 1;
        stats.actions.set(name, (stats.actions.get(name) ?? 0) + 1);
      };

      const resetAll = (): void => {
        initialized = true;
        screens = createScreenStreams();
        nextConn = 0;
        arrivals = 0;
        observedRegistry[0] = -1;
        observedRegistry[1] = -1;
        clients = [
          { attempt: 0, live: -1, tabOpen: true },
          { attempt: 0, live: -1, tabOpen: true },
        ];
        conns = Array.from({ length: MAX_CONNS }, emptyConn);
      };

      const connPhase = (conn: ConnSlot): Phase => {
        if (!conn.arrived) {
          return conn.preArrivalPhase;
        }
        if (conn.rejected || conn.releases > 0) {
          return "Closed";
        }
        return "Open";
      };

      return {
        init: () => {
          resetAll();
        },
        step: () => {
          // Quint 0.32.0 Rust evaluator は有限手数モデルの 2 本目以降の初期ステップに
          // actionTaken="step" を出力する。初期状態のみ初期化として受理する。
          assert.equal(initialized, false, "step はトレース先頭の初期化以外では受理しません");
          resetAll();
        },
        connect: ({ s }) => {
          recordAction("connect");
          const client = clients[s]!;
          const id = nextConn;
          nextConn += 1;
          client.attempt += 1;
          client.live = id;
          const conn = conns[id]!;
          conn.screen = s;
          conn.attempt = client.attempt;
          conn.preArrivalPhase = "InFlight";
        },
        closeTab: ({ s }) => {
          recordAction("closeTab");
          const client = clients[s]!;
          client.live = -1;
          client.tabOpen = false;
        },
        breakPath: () => {
          recordAction("breakPath");
        },
        dropRequest: ({ id }) => {
          recordAction("dropRequest");
          conns[id]!.preArrivalPhase = "Dropped";
        },
        arrive: async ({ id }) => {
          recordAction("arrive");
          const conn = conns[id]!;
          const previousHolderId = observedRegistry[conn.screen]!;
          const body = openControlledRelay(conn, screens, observedRegistry, id);
          conn.arrived = true;
          arrivals += 1;
          if (body === undefined) {
            conn.rejected = true;
            assert.equal(conn.stream, undefined, "断った接続は WatchStream を開きません");
            return;
          }
          conn.reader = body.getReader();
          if (previousHolderId >= 0) {
            await releasePullGate(conns[previousHolderId]!);
          }
          // start() の完了マイクロタスクを流し、ReadableStream の初期 pull をゲートに到達させる。
          await flushMicrotasks();
        },
        abortArrives: async ({ id }) => {
          recordAction("abortArrives");
          const conn = conns[id]!;
          conn.abort!.abort();
          await releasePullGate(conn);
        },
        backendEnds: async ({ id }) => {
          recordAction("backendEnds");
          const conn = conns[id]!;
          conn.stream!.ended = true;
          conn.stream!.emit("end");
          assert.equal(conn.stream!.cancels, 0, "backendEnds 後は WatchStream.cancel を呼ばない");
          await releasePullGate(conn);
        },
        tcpTimeout: async ({ id }) => {
          recordAction("tcpTimeout");
          const conn = conns[id]!;
          conn.abort!.abort();
          await releasePullGate(conn);
        },
        nextCancels: async ({ id }) => {
          recordAction("nextCancels");
          const conn = conns[id]!;
          conn.cancelCalled = true;
          const cancelPromise = conn.reader!.cancel();
          await releasePullGate(conn);
          await cancelPromise;
        },
        backendEmits: async ({ id }) => {
          recordAction("backendEmits");
          const conn = conns[id]!;
          conn.produced += 1;
          conn.stream!.emit("data", stateOf(conn.produced));
          // 列が埋まった（desiredSize === 0）なら進行中の pull ゲートを閉じ、
          // 次の nextReads で ReadableStream が改めて pull を要求できるようにする。
          if ((conn.controller?.desiredSize ?? 0) <= 0) {
            await releasePullGate(conn);
          }
        },
        nextReads: async ({ id }) => {
          recordAction("nextReads");
          const conn = conns[id]!;
          const result = await conn.reader!.read();
          if (conn.cancelCalled) {
            // WHATWG ReadableStream は cancel 時に内部キューを破棄するため done=true を返す。
            assert.equal(result.done, true, "cancel 後の read は done=true になります");
            return;
          }
          assert.equal(result.done, false, `接続 ${id} のキューにチャンクがあるはずです`);
          assert.ok(result.value !== undefined);
          const version = decode(result.value);
          if (version <= conn.lastDelivered) {
            conn.outOfOrder = true;
          }
          conn.lastDelivered = version;
        },
        relayPulls: async ({ id }) => {
          recordAction("relayPulls");
          const conn = conns[id]!;
          assert.equal(
            conn.pullPending,
            true,
            `接続 ${id} で ReadableStream の pull が要求されているはずです`,
          );
          assert.ok(conn.capturedPull !== undefined);
          conn.capturedPull();
          await releasePullGate(conn);
          assert.equal(
            conn.controller?.desiredSize,
            0,
            `接続 ${id} の pull 後はキューが highWaterMark に達するはずです`,
          );
        },
        getState: (): ProjectedState => {
          const activeRegistered = observedRegistry.filter((id) => id >= 0).length;
          assert.equal(
            screens.size(),
            activeRegistered,
            `createScreenStreams.size() (${screens.size()}) と登録状態 (${activeRegistered}) が一致しません`,
          );

          const openByScreen = [0, 0];
          const projectedConns: ProjectedConn[] = conns.map((conn, id) => {
            const phase = connPhase(conn);
            if (phase === "Open") {
              openByScreen[conn.screen]! += 1;
            }
            assert.ok(conn.releases <= 1, `接続 ${id} が二重解放されました: ${conn.releases}`);
            if (conn.stream !== undefined) {
              assert.ok(
                conn.stream.cancels <= 1 && conn.stream.destroys <= 1,
                `接続 ${id} の WatchStream が二重に閉じられました`,
              );
              assert.equal(
                conn.stream.cancels,
                conn.stream.destroys,
                `接続 ${id} の cancel と destroy の回数が一致しません`,
              );
            }
            let queueLength: number | null = null;
            if (phase === "Open") {
              const desiredSize = conn.controller?.desiredSize ?? 0;
              assert.ok(
                desiredSize >= 0,
                `接続 ${id} のキューが highWaterMark を超えました: desiredSize=${desiredSize}`,
              );
              queueLength = RELAY_HIGH_WATER_MARK - desiredSize;
            }
            return {
              screen: conn.screen,
              attempt: conn.attempt,
              phase,
              arrived: conn.arrived,
              releases: conn.releases,
              backendTask: conn.stream !== undefined ? conn.stream.isAlive() : false,
              cancelCalled: conn.cancelCalled,
              produced: conn.produced,
              queueLength,
              lastDelivered: conn.cancelCalled ? null : conn.lastDelivered,
              outOfOrder: conn.outOfOrder,
            };
          });

          assert.ok(
            openByScreen[0]! <= 1 && openByScreen[1]! <= 1,
            `画面ごとの開いている接続が 1 本を超えました: ${openByScreen.join(",")}`,
          );

          return {
            nextConn,
            arrivals,
            registry: [observedRegistry[0], observedRegistry[1]],
            conns: projectedConns,
          };
        },
      };
    },
  );

test("relayStateStream + createScreenStreams が stateStreamRelay.qnt（fixed）の 1000 トレースと一致する", async (t) => {
  const watchLog = captureWatchLog();
  t.after(watchLog.restore);

  const stats: ReplayStats = { steps: 0, actions: new Map() };
  const result = await run({
    spec: SPEC_PATH,
    main: "fixed",
    backend: "rust",
    quintBin: process.env.QUINT_BIN ?? DEFAULT_QUINT_BIN,
    nTraces: 1000,
    maxSteps: 40,
    seed: "0x386",
    driver: createRelayDriver(stats),
    stateCheck: stateCheck(extractSpecState, statesEqual),
  });

  assert.equal(result.tracesReplayed, 1000);
  assert.equal(result.seed, "0x386");
  for (const action of MODEL_ACTIONS) {
    assert.ok(
      (stats.actions.get(action) ?? 0) > 0,
      `action "${action}" が 1 回も到達していません`,
    );
  }
});
