// SSE 中継の Route Handler の契約（C14/C16）。
//
// backend の WatchState（サーバーストリーミング）を SSE に中継する。
// 初回接続で backend が返す最初の全件が、そのまま最初のイベントに現れること、
// クライアント切断で gRPC ストリームを閉じることを観測する。
import test from "node:test";
import assert from "node:assert/strict";
import { status } from "@grpc/grpc-js";
import { NextRequest } from "next/server";
import { createDashboardState, createMixedProjectionState, NOW } from "../support/fixtures.ts";
import { startTaktDashServer } from "../support/grpc-server.ts";
import { assertOneWatchLine, captureWatchLog, watchLogField } from "../support/watch-log.ts";
import { closeBackendClient, getBackendClient } from "../../src/grpc/client.ts";
import { GET, HEAD } from "../../app/api/state/route.ts";
import { DashboardState } from "../../src/proto/taktdash.ts";
import { restoreDashboardState } from "../../src/state/restore-state.ts";

const readEvents = async (stream: ReadableStream<Uint8Array>, count: number): Promise<string[]> => {
  const decoder = new TextDecoder();
  const reader = stream.getReader();
  const events: string[] = [];
  let buffer = "";
  try {
    while (events.length < count) {
      const { value, done } = await reader.read();
      if (done) {
        break;
      }
      buffer += decoder.decode(value, { stream: true });
      let separator = buffer.indexOf("\n\n");
      while (separator >= 0) {
        events.push(buffer.slice(0, separator));
        buffer = buffer.slice(separator + 2);
        separator = buffer.indexOf("\n\n");
      }
    }
  } finally {
    await reader.cancel();
  }
  return events;
};

const withServerEnv = async <T>(address: string, run: () => Promise<T>): Promise<T> => {
  await closeBackendClient();
  const previous = process.env.TAKTDASH_BACKEND_ADDR;
  process.env.TAKTDASH_BACKEND_ADDR = address;
  try {
    return await run();
  } finally {
    await closeBackendClient();
    if (previous === undefined) {
      delete process.env.TAKTDASH_BACKEND_ADDR;
    } else {
      process.env.TAKTDASH_BACKEND_ADDR = previous;
    }
  }
};

// SSE を終えた後もプロセス共有のクライアントが破棄されていないことを観測する。
// 同一インスタンスであることと、後続の RPC が成功することの両方を確認する。
const assertSharedClientSurvives = async (
  client: ReturnType<typeof getBackendClient>,
  after: string,
): Promise<void> => {
  assert.equal(getBackendClient(), client, `${after} の後も共有クライアントは同じインスタンスを返す`);
  const overview = await client.getOverview();
  assert.equal(overview.servers.length, 2, `${after} の後も GetOverview が成功する`);
};

test("WatchState の最初の全件が最初の SSE イベントになり、2件目以降も順に届く", async () => {
  const first = createDashboardState();
  const second = { ...createDashboardState(), readAt: new Date(NOW.getTime() + 30_000) };
  const server = await startTaktDashServer({ watch: [first, second] });
  try {
    await withServerEnv(server.address, async () => {
      const response = await GET(new NextRequest("http://localhost/api/state"));
      assert.match(response.headers.get("content-type") ?? "", /text\/event-stream/);
      assert.ok(response.body);
      const events = await readEvents(response.body, 2);
      assert.equal(events.length, 2);
      assert.match(events[0]!, /Mac mini/);
      assert.match(events[1]!, /2026-11-13T07:30:30/);
    });
  } finally {
    await server.shutdown();
  }
});

test("A1 状態 SSE は run ごとの保証を送信前に確認し、状態値と件数を保つ", async () => {
  const { state, marks } = createMixedProjectionState();
  const server = await startTaktDashServer({ watch: [state] });
  try {
    await withServerEnv(server.address, async () => {
      const response = await GET(new NextRequest("http://localhost/api/state"));
      assert.ok(response.body);
      const [event] = await readEvents(response.body, 1);
      assert.ok(event?.startsWith("data: "));
      const sent = DashboardState.fromJSON(JSON.parse(event.slice(6)));
      assert.deepEqual(
        sent.runs.map(r => [r.runSlug, r.status, r.totalSteps, r.steps.length]),
        state.runs.map(r => [r.runSlug, r.status, r.totalSteps, r.steps.length]),
      );
      assert.equal(sent.runs[2]?.summary, marks[2], "保証済みの公開要約");
      assert.deepEqual(
        { includesRaw: marks.slice(0, 2).map(mark => event.includes(mark)), fixedTask: sent.runs[0]!.taskName === sent.runs[1]!.taskName },
        { includesRaw: [false, false], fixedTask: true },
        "未保証の動的項目を落としてタスク名を固定する",
      );
    });
  } finally {
    await server.shutdown();
  }
});

test("クライアント切断（abort）で gRPC のストリームを閉じる", async () => {
  const controller = new AbortController();
  let cancelled = false;
  const server = await startTaktDashServer({
    watch: [createDashboardState()],
    holdWatchOpen: true,
    onWatchCancelled: () => {
      cancelled = true;
    },
  });
  try {
    await withServerEnv(server.address, async () => {
      const response = await GET(new NextRequest("http://localhost/api/state", { signal: controller.signal }));
      assert.ok(response.body);
      const reader = response.body.getReader();
      const first = await reader.read();
      assert.equal(first.done, false);
      controller.abort();
      await reader.cancel();
    });
  } finally {
    await server.shutdown();
  }
  const deadline = Date.now() + 2_000;
  while (!cancelled && Date.now() < deadline) {
    await new Promise((resolve) => setTimeout(resolve, 10));
  }
  assert.equal(cancelled, true, "切断後に backend の WatchState ストリームがキャンセルされる");
});

test("abort（finish）後も共有 gRPC クライアントは破棄されない", async () => {
  const controller = new AbortController();
  const server = await startTaktDashServer({
    overview: createDashboardState(),
    watch: [createDashboardState()],
    holdWatchOpen: true,
  });
  try {
    await withServerEnv(server.address, async () => {
      const client = getBackendClient();
      const response = await GET(new NextRequest("http://localhost/api/state", { signal: controller.signal }));
      assert.ok(response.body);
      const reader = response.body.getReader();
      const first = await reader.read();
      assert.equal(first.done, false);
      controller.abort();
      await reader.cancel();
      await assertSharedClientSurvives(client, "abort");
    });
  } finally {
    await server.shutdown();
  }
});

test("受信側 cancel 後も共有 gRPC クライアントは破棄されない", async () => {
  const server = await startTaktDashServer({
    overview: createDashboardState(),
    watch: [createDashboardState()],
    holdWatchOpen: true,
  });
  try {
    await withServerEnv(server.address, async () => {
      const client = getBackendClient();
      const response = await GET(new NextRequest("http://localhost/api/state"));
      assert.ok(response.body);
      const reader = response.body.getReader();
      const first = await reader.read();
      assert.equal(first.done, false);
      await reader.cancel();
      await assertSharedClientSurvives(client, "受信側の cancel");
    });
  } finally {
    await server.shutdown();
  }
});

test("backend のストリーム終了（end）後も共有 gRPC クライアントは破棄されない", async () => {
  const server = await startTaktDashServer({
    overview: createDashboardState(),
    watch: [createDashboardState()],
  });
  try {
    await withServerEnv(server.address, async () => {
      const client = getBackendClient();
      const response = await GET(new NextRequest("http://localhost/api/state"));
      assert.ok(response.body);
      const reader = response.body.getReader();
      let done = false;
      while (!done) {
        done = (await reader.read()).done;
      }
      await assertSharedClientSurvives(client, "backend のストリーム end");
    });
  } finally {
    await server.shutdown();
  }
});

// issue #385: 画面に見捨てられた接続を、サーバー側に溜めない。
const SCREEN_A = "0123456789abcdef0123456789abcdef";
const SCREEN_B = "fedcba9876543210fedcba9876543210";
let screenSerial = 0;
// route.ts の登録簿はプロセスで 1 つなので、テストごとに別の画面の識別子を使う。
const freshScreen = (base: string): string => {
  screenSerial += 1;
  return `${base.slice(0, 24)}${screenSerial.toString(16).padStart(8, "0")}`;
};
const stateUrl = (screen: string, attempt: number): string =>
  `http://localhost/api/state?screen=${screen}&attempt=${attempt}`;

const waitUntil = async (predicate: () => boolean, timeoutMs = 2_000): Promise<void> => {
  const deadline = Date.now() + timeoutMs;
  while (!predicate() && Date.now() < deadline) {
    await new Promise((resolve) => setTimeout(resolve, 10));
  }
};

const readWithin = async <T>(reader: ReadableStreamDefaultReader<T>, ms: number) =>
  Promise.race([
    reader.read(),
    new Promise<"timeout">((resolve) => setTimeout(() => resolve("timeout"), ms)),
  ]);

const decodeEvent = (chunk: Uint8Array | undefined): string => new TextDecoder().decode(chunk);

test("同じ画面の新しい試行が届いたら、古い接続を閉じて backend の購読を外す", async () => {
  let cancelled = 0;
  const calls: string[] = [];
  const server = await startTaktDashServer({
    watch: [createDashboardState()],
    holdWatchOpen: true,
    calls,
    onWatchCancelled: () => {
      cancelled += 1;
    },
  });
  const screen = freshScreen(SCREEN_A);
  try {
    await withServerEnv(server.address, async () => {
      const older = await GET(new NextRequest(stateUrl(screen, 1)));
      const olderReader = older.body!.getReader();
      assert.equal((await olderReader.read()).done, false);
      const newer = await GET(new NextRequest(stateUrl(screen, 2)));
      const newerReader = newer.body!.getReader();
      assert.equal((await newerReader.read()).done, false);
      const olderNext = await readWithin(olderReader, 1_000);
      assert.notEqual(olderNext, "timeout", "古い接続は待たずに終わる");
      assert.equal(olderNext !== "timeout" && olderNext.done, true, "古い接続は終わる");
      await waitUntil(() => cancelled === 1);
      assert.equal(cancelled, 1, "古い接続の backend の購読だけを外す");
      assert.equal(await readWithin(newerReader, 100), "timeout", "新しい接続は開いたまま");
      await newerReader.cancel();
    });
  } finally {
    await server.shutdown();
  }
  assert.deepEqual(calls.filter((call) => call === "WatchState").length, 2);
});

test("新しい試行が開いている間に遅れて届いた古い試行は、backend を購読せずに 204 で断る", async () => {
  const calls: string[] = [];
  let cancelled = 0;
  const server = await startTaktDashServer({
    watch: [createDashboardState()],
    holdWatchOpen: true,
    calls,
    onWatchCancelled: () => {
      cancelled += 1;
    },
  });
  const screen = freshScreen(SCREEN_A);
  try {
    await withServerEnv(server.address, async () => {
      const newer = await GET(new NextRequest(stateUrl(screen, 3)));
      const newerReader = newer.body!.getReader();
      assert.equal((await newerReader.read()).done, false);
      const stale = await GET(new NextRequest(stateUrl(screen, 2)));
      assert.equal(stale.status, 204);
      assert.equal(stale.body, null);
      assert.equal(await readWithin(newerReader, 100), "timeout", "いま使っている接続は閉じない");
      assert.equal(cancelled, 0);
      await newerReader.cancel();
    });
  } finally {
    await server.shutdown();
  }
  assert.equal(calls.filter((call) => call === "WatchState").length, 1, "断った試行は backend を購読しない");
});

test("別の画面の接続と、識別子の無い接続は、付け替えで閉じない", async () => {
  const server = await startTaktDashServer({ watch: [createDashboardState()], holdWatchOpen: true });
  const screenA = freshScreen(SCREEN_A);
  const screenB = freshScreen(SCREEN_B);
  try {
    await withServerEnv(server.address, async () => {
      const readers = [];
      for (const url of [
        stateUrl(screenA, 1),
        "http://localhost/api/state",
        `http://localhost/api/state?screen=${screenA.toUpperCase()}&attempt=9`,
        stateUrl(screenB, 5),
        "http://localhost/api/state",
      ]) {
        const response = await GET(new NextRequest(url));
        assert.equal(response.status, 200);
        const reader = response.body!.getReader();
        assert.equal((await reader.read()).done, false);
        readers.push(reader);
      }
      for (const reader of readers) {
        assert.equal(await readWithin(reader, 50), "timeout", "どの接続も開いたまま");
        await reader.cancel();
      }
    });
  } finally {
    await server.shutdown();
  }
});

test("Next が読めない間は最新の状態 1 件だけを持ち、読めたら最新を送る", async () => {
  const states = [0, 1, 2, 3, 4].map((offset) => ({
    ...createDashboardState(),
    readAt: new Date(NOW.getTime() + offset * 1_000),
  }));
  const server = await startTaktDashServer({ watch: states, holdWatchOpen: true });
  let received = 0;
  try {
    await withServerEnv(server.address, async () => {
      // 中継より先に data を数える聞き手を付け、5 件を受けたことを確かめてから読む。
      const client = getBackendClient();
      const original = client.watchState.bind(client);
      client.watchState = () => {
        const stream = original();
        stream.on("data", () => {
          received += 1;
        });
        return stream;
      };
      const response = await GET(new NextRequest(stateUrl(freshScreen(SCREEN_A), 1)));
      await waitUntil(() => received === states.length);
      assert.equal(received, states.length, "backend の 5 件を受けてから読む");
      // 同じ data を、数える聞き手のあとに中継の聞き手が受ける。待ちを 1 回流してから読む。
      await new Promise((resolve) => setImmediate(resolve));
      const reader = response.body!.getReader();
      const first = await reader.read();
      assert.match(decodeEvent(first.value), /2026-11-13T07:30:00/);
      const second = await reader.read();
      assert.match(decodeEvent(second.value), /2026-11-13T07:30:04/, "途中の版を飛ばして最新を送る");
      assert.equal(await readWithin(reader, 100), "timeout", "飛ばした版は送らない");
      await reader.cancel();
    });
  } finally {
    await server.shutdown();
  }
});

test("Next の cancel のあとに abort が来ても、gRPC のストリームは 1 回だけ閉じる", async () => {
  const controller = new AbortController();
  const server = await startTaktDashServer({ watch: [createDashboardState()], holdWatchOpen: true });
  let cancels = 0;
  try {
    await withServerEnv(server.address, async () => {
      const client = getBackendClient();
      const original = client.watchState.bind(client);
      client.watchState = () => {
        const stream = original();
        const cancel = stream.cancel.bind(stream);
        stream.cancel = () => {
          cancels += 1;
          cancel();
        };
        return stream;
      };
      const response = await GET(
        new NextRequest(stateUrl(freshScreen(SCREEN_A), 1), { signal: controller.signal }),
      );
      const reader = response.body!.getReader();
      assert.equal((await reader.read()).done, false);
      await reader.cancel();
      controller.abort();
    });
  } finally {
    await server.shutdown();
  }
  assert.equal(cancels, 1);
});

test("HEAD は本文を持たず、登録も backend の購読もしない", async () => {
  const calls: string[] = [];
  const server = await startTaktDashServer({ watch: [createDashboardState()], holdWatchOpen: true, calls });
  const screen = freshScreen(SCREEN_A);
  try {
    await withServerEnv(server.address, async () => {
      const live = await GET(new NextRequest(stateUrl(screen, 1)));
      const reader = live.body!.getReader();
      assert.equal((await reader.read()).done, false);
      const head = HEAD();
      assert.equal(head.status, 200);
      assert.equal(head.body, null);
      assert.match(head.headers.get("content-type") ?? "", /text\/event-stream/);
      assert.equal(await readWithin(reader, 100), "timeout", "HEAD は配信中の接続を閉じない");
      await reader.cancel();
    });
  } finally {
    await server.shutdown();
  }
  assert.equal(calls.filter((call) => call === "WatchState").length, 1, "HEAD は backend を購読しない");
});

// issue #40 の PR 1a：BFF は backend の applied をそのまま SSE へ載せ、画面はそれを復元する。
// 0（要求なし、または applied を送らない古い backend）は JSON の鍵ごと省かれ、画面は 0 として読む。
// refresh_ms の無い /api/state は、backend へ要求なし（レート 0・画面は空・試行 0）で購読する。
test("SSE は backend の applied を載せ、0 は省いて、画面の復元はどちらも読める", async () => {
  const server = await startTaktDashServer({
    watch: [DashboardState.create({ ...createDashboardState(), appliedRefreshIntervalMs: 1000 }), createDashboardState()],
  });
  try {
    await withServerEnv(server.address, async () => {
      const response = await GET(new NextRequest("http://localhost/api/state"));
      assert.ok(response.body);
      const events = await readEvents(response.body, 2);
      const payloads = events.map((event) => JSON.parse(event.replace(/^data: /, "")) as Record<string, unknown>);

      assert.equal(payloads[0]?.appliedRefreshIntervalMs, 1000);
      assert.equal(restoreDashboardState(payloads[0]).appliedRefreshIntervalMs, 1000);
      assert.equal("appliedRefreshIntervalMs" in payloads[1]!, false);
      assert.equal(restoreDashboardState(payloads[1]).appliedRefreshIntervalMs, 0);
    });
    assert.deepEqual(server.watchRequests, [{ refreshRate: 0, screen: "", attempt: 0 }]);
  } finally {
    await server.shutdown();
  }
});

// issue #40 の PR 1b：`/api/state` の `refresh_ms` を backend の要求へ渡す（設計 E23・D4）。
// 4 つの選択肢だけが要求になり、それ以外（無い・空・999・10001・1e3・負・文字・繰り返し）は
// すべて要求なし（レート 0）にして、ストリームは止めない。要求ありで ticket（screen・attempt）が
// 無ければ要求なしにする（backend の INVALID_ARGUMENT を作らない）。screen・attempt は ticket から渡す。
const openFirstEvent = async (url: string): Promise<void> => {
  const response = await GET(new NextRequest(url));
  assert.equal(response.status, 200, `${url} はストリームを止めない`);
  assert.match(response.headers.get("content-type") ?? "", /text\/event-stream/);
  const events = await readEvents(response.body!, 1);
  assert.equal(events.length, 1, `${url} は最初の状態を届ける`);
};

test("refresh_ms の 4 つの選択肢は、そのレートと ticket の screen・attempt で backend を購読する", async () => {
  const server = await startTaktDashServer({ watch: [createDashboardState()] });
  const expected: Array<{ refreshRate: number; screen: string; attempt: number }> = [];
  try {
    await withServerEnv(server.address, async () => {
      for (const [index, refreshMs] of [1000, 2000, 5000, 10000].entries()) {
        const screen = freshScreen(SCREEN_B);
        const attempt = index + 3;
        await openFirstEvent(`${stateUrl(screen, attempt)}&refresh_ms=${refreshMs}`);
        expected.push({ refreshRate: refreshMs, screen, attempt });
      }
      // 引数の並びに依らない。
      const screen = freshScreen(SCREEN_B);
      await openFirstEvent(`http://localhost/api/state?refresh_ms=2000&attempt=7&screen=${screen}`);
      expected.push({ refreshRate: 2000, screen, attempt: 7 });
    });
    assert.deepEqual(server.watchRequests, expected);
  } finally {
    await server.shutdown();
  }
});

test("選択肢でない refresh_ms は要求なし（レート 0）で購読し、ストリームを止めない", async () => {
  const server = await startTaktDashServer({ watch: [createDashboardState()] });
  const invalid = [
    "",
    "0",
    "999",
    "1001",
    "10001",
    "15000",
    "1e3",
    "1000.5",
    "-1000",
    "abc",
    "NaN",
    "REFRESH_RATE_ONE_SECOND",
  ];
  const urls: string[] = [];
  try {
    await withServerEnv(server.address, async () => {
      for (const value of invalid) {
        const url = `${stateUrl(freshScreen(SCREEN_B), 1)}&refresh_ms=${encodeURIComponent(value)}`;
        urls.push(url);
        await openFirstEvent(url);
      }
      // 繰り返し（同じ値でも、違う値でも）。
      for (const repeated of ["refresh_ms=1000&refresh_ms=1000", "refresh_ms=1000&refresh_ms=2000"]) {
        const url = `${stateUrl(freshScreen(SCREEN_B), 1)}&${repeated}`;
        urls.push(url);
        await openFirstEvent(url);
      }
      // 鍵だけで値が無い。
      const keyOnly = `${stateUrl(freshScreen(SCREEN_B), 1)}&refresh_ms`;
      urls.push(keyOnly);
      await openFirstEvent(keyOnly);
    });
    assert.equal(server.watchRequests.length, urls.length);
    server.watchRequests.forEach((request, index) => {
      assert.equal(request.refreshRate, 0, `${urls[index]} は要求なし`);
    });
  } finally {
    await server.shutdown();
  }
});

test("要求ありでも ticket が無いか形が違えば、要求なし（レート 0・画面は空・試行 0）で購読する", async () => {
  const server = await startTaktDashServer({ watch: [createDashboardState()] });
  const urls = [
    "http://localhost/api/state?refresh_ms=1000",
    `http://localhost/api/state?refresh_ms=1000&screen=${freshScreen(SCREEN_B)}`,
    "http://localhost/api/state?refresh_ms=1000&attempt=1",
    "http://localhost/api/state?refresh_ms=1000&screen=not-a-screen&attempt=1",
    `http://localhost/api/state?refresh_ms=1000&screen=${freshScreen(SCREEN_B)}&attempt=0`,
    `http://localhost/api/state?refresh_ms=5000&screen=${freshScreen(SCREEN_B).toUpperCase()}&attempt=1`,
  ];
  try {
    await withServerEnv(server.address, async () => {
      for (const url of urls) {
        await openFirstEvent(url);
      }
    });
    assert.deepEqual(
      server.watchRequests,
      urls.map(() => ({ refreshRate: 0, screen: "", attempt: 0 })),
    );
  } finally {
    await server.shutdown();
  }
});

test("要求ありでも、同じ画面のもっと新しい試行が開いていれば 204 で、backend を購読しない", async () => {
  const calls: string[] = [];
  const server = await startTaktDashServer({ watch: [createDashboardState()], holdWatchOpen: true, calls });
  const screen = freshScreen(SCREEN_A);
  try {
    await withServerEnv(server.address, async () => {
      const newer = await GET(new NextRequest(`${stateUrl(screen, 2)}&refresh_ms=1000`));
      const newerReader = newer.body!.getReader();
      assert.equal((await newerReader.read()).done, false);
      const older = await GET(new NextRequest(`${stateUrl(screen, 1)}&refresh_ms=1000`));
      assert.equal(older.status, 204);
      assert.equal(older.body, null);
      await newerReader.cancel();
    });
  } finally {
    await server.shutdown();
  }
  assert.equal(calls.filter((call) => call === "WatchState").length, 1, "断った試行は backend を購読しない");
});

// ===== 終わりの理由の行（#483） =====

const readUntilDone = async (reader: ReadableStreamDefaultReader<Uint8Array>): Promise<void> => {
  let next = await readWithin(reader, 2_000);
  while (next !== "timeout" && !next.done) {
    next = await readWithin(reader, 2_000);
  }
  assert.notEqual(next, "timeout", "接続は終わる");
};

// 行が、要求の URL の画面と番号を持つことも確かめる。backend の行と突き合わせるのに使う。
const assertTicketLine = (lines: string[], reason: string, screen: string, attempt: number): string => {
  const line = assertOneWatchLine(lines, reason);
  assert.equal(watchLogField(line, "screen"), screen, line);
  assert.equal(watchLogField(line, "attempt"), String(attempt), line);
  return line;
};

test("backend がストリームを終えたら、画面と番号の付いた upstream_end の行を 1 本出す", async (t) => {
  const log = captureWatchLog();
  t.after(log.restore);
  const server = await startTaktDashServer({ watch: [createDashboardState()] });
  const screen = freshScreen(SCREEN_A);
  try {
    await withServerEnv(server.address, async () => {
      const response = await GET(new NextRequest(stateUrl(screen, 7)));
      await readUntilDone(response.body!.getReader());
    });
  } finally {
    await server.shutdown();
  }
  assertTicketLine(log.lines, "upstream_end", screen, 7);
});

test("backend がエラーで終えたら、状態の番号の付いた upstream_error の行を 1 本出す", async (t) => {
  const log = captureWatchLog();
  t.after(log.restore);
  const server = await startTaktDashServer({
    watch: [createDashboardState()],
    watchError: { code: status.UNAVAILABLE, details: "backend が閉じました" },
  });
  const screen = freshScreen(SCREEN_A);
  try {
    await withServerEnv(server.address, async () => {
      const response = await GET(new NextRequest(stateUrl(screen, 2)));
      await readUntilDone(response.body!.getReader());
    });
  } finally {
    await server.shutdown();
  }
  const line = assertTicketLine(log.lines, "upstream_error", screen, 2);
  assert.equal(watchLogField(line, "code"), String(status.UNAVAILABLE), line);
});

for (const [how, leave] of [
  ["要求の abort", async (controller: AbortController) => controller.abort()],
  [
    "本文の cancel",
    async (_controller: AbortController, reader: ReadableStreamDefaultReader<Uint8Array>) => reader.cancel(),
  ],
] as const) {
  test(`受け手が去ったら（${how}）、client_gone の行を 1 本出す`, async (t) => {
    const log = captureWatchLog();
    t.after(log.restore);
    const server = await startTaktDashServer({ watch: [createDashboardState()], holdWatchOpen: true });
    const screen = freshScreen(SCREEN_A);
    try {
      await withServerEnv(server.address, async () => {
        const controller = new AbortController();
        const response = await GET(new NextRequest(stateUrl(screen, 4), { signal: controller.signal }));
        const reader = response.body!.getReader();
        assert.equal((await reader.read()).done, false);
        assert.deepEqual(log.lines, [], "開いている間は行を出さない");
        await leave(controller, reader);
        // 後始末の cancel が先に終わらせると、この去り方の行の出し忘れが隠れるので、先に確かめる。
        try {
          assertTicketLine(log.lines, "client_gone", screen, 4);
        } finally {
          // 落ちても接続を残さない。残すと、後のテストの取り込みに行が混ざる。
          await reader.cancel();
        }
      });
    } finally {
      await server.shutdown();
    }
    assertTicketLine(log.lines, "client_gone", screen, 4);
  });
}

test("同じ画面の新しい試行が届いたら、古い接続の番号で superseded の行を 1 本出す", async (t) => {
  const log = captureWatchLog();
  t.after(log.restore);
  const server = await startTaktDashServer({ watch: [createDashboardState()], holdWatchOpen: true });
  const screen = freshScreen(SCREEN_A);
  try {
    await withServerEnv(server.address, async () => {
      const older = await GET(new NextRequest(stateUrl(screen, 1)));
      const olderReader = older.body!.getReader();
      assert.equal((await olderReader.read()).done, false);
      const newer = await GET(new NextRequest(stateUrl(screen, 2)));
      const newerReader = newer.body!.getReader();
      assert.equal((await newerReader.read()).done, false);
      assertTicketLine(log.lines, "superseded", screen, 1);
      await newerReader.cancel();
    });
  } finally {
    await server.shutdown();
  }
});

test("識別子の無い接続が終わるときも、理由の行を 1 本出す", async (t) => {
  const log = captureWatchLog();
  t.after(log.restore);
  const server = await startTaktDashServer({ watch: [createDashboardState()], holdWatchOpen: true });
  try {
    await withServerEnv(server.address, async () => {
      const response = await GET(new NextRequest("http://localhost/api/state"));
      const reader = response.body!.getReader();
      assert.equal((await reader.read()).done, false);
      await reader.cancel();
    });
  } finally {
    await server.shutdown();
  }
  assertOneWatchLine(log.lines, "client_gone");
});
