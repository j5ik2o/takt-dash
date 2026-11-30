// run 詳細のログの追記分を返す Route Handler の契約（BFF の取得境界）。
//
// ブラウザは開いている run 詳細の分だけ、この Route Handler へ前回の続きの位置（?epoch= と ?after=）を
// 付けて要求する。最初の要求は位置を付けない。Route Handler は backend の GetRunUpdates へ位置を渡し、
// 応答を proto の JSON 表現で返す。位置の誤りは 400、見つからない run は 404、backend 不通は 503 にする。
import test from "node:test";
import assert from "node:assert/strict";
import * as grpc from "@grpc/grpc-js";
import { NextRequest } from "next/server";
import { reserveClosedAddress, startTaktDashServer } from "../support/grpc-server.ts";
import { GET as getRunUpdates } from "../../app/api/runs/[slug]/updates/route.ts";
import { GetRunUpdatesResponse, type GetRunUpdatesRequest } from "../../src/proto/taktdash.ts";
import { verifiedRunProjection } from "../support/fixtures.ts";
import { closeBackendClient } from "../../src/grpc/client.ts";
import {
  applyRunUpdates,
  initialRunLogView,
  restoreRunUpdates,
  runLogRequestVersion,
} from "../../src/state/run-log-stream.ts";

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

const runContext = (slug: string) => ({ params: Promise.resolve({ slug }) });

const updatesResponse = (overrides: Partial<GetRunUpdatesResponse> = {}): GetRunUpdatesResponse => ({
  ...GetRunUpdatesResponse.create(),
  ...verifiedRunProjection,
  runSlug: "run-aaa",
  epoch: 7,
  reset: false,
  lines: [{ sequence: 13, text: "2026-11-13T09:20:00Z step_complete implement" }],
  activity: { latestTool: "Bash", toolUseCount: 12, updatedAt: new Date("2026-11-13T09:12:00Z") },
  logsRemoved: false,
  ...overrides,
});

test("位置付きの要求は、世代と番号を GetRunUpdates へ渡し、追記分の JSON を返す", async () => {
  let received: GetRunUpdatesRequest | undefined;
  const server = await startTaktDashServer({
    runUpdates: updatesResponse(),
    onGetRunUpdates: (request) => {
      received = request;
    },
  });
  try {
    await withServerEnv(server.address, async () => {
      const response = await getRunUpdates(
        new NextRequest("http://localhost/api/runs/run-aaa/updates?epoch=7&after=12"),
        runContext("run-aaa"),
      );
      assert.equal(response.status, 200);
      assert.equal(response.headers.get("cache-control"), "no-store");
      assert.deepEqual(restoreRunUpdates(await response.json()), {
        epoch: 7,
        reset: false,
        lines: [{ sequence: 13, text: "2026-11-13T09:20:00Z step_complete implement" }],
        activity: { latestTool: "Bash", toolUseCount: 12, updatedAt: new Date("2026-11-13T09:12:00Z") },
        logsRemoved: false,
      });
    });
    assert.equal(received?.runSlug, "run-aaa");
    assert.equal(received?.epoch, 7);
    assert.equal(received?.afterSequence, 12);
  } finally {
    await server.shutdown();
  }
});

for (const version of [undefined, 7]) {
  test(`公開保証が${version === undefined ? "欠落" : "未知"}の v0 応答は、未保証の本文と道具名を伏せて行順と活動件数を保つ`, async () => {
    const lineMark = ["Unverified", "Update", "578"].join("");
    const toolMark = ["Unverified", "Tool", "578"].join("");
    const runUpdates = GetRunUpdatesResponse.fromJSON({
      runSlug: "run-aaa", epoch: 7, reset: true, publicProjectionVersion: version,
      lines: [{ sequence: 12, text: `first ${lineMark}` }, { sequence: 13, text: `second ${lineMark}` }],
      activity: { latestTool: toolMark, toolUseCount: 12 },
    });
    const server = await startTaktDashServer({ runUpdates });
    try {
      await withServerEnv(server.address, async () => {
        const response = await getRunUpdates(new NextRequest("http://localhost/api/runs/run-aaa/updates"), runContext("run-aaa"));
        assert.equal(response.status, 200);
        const wire = await response.text();
        const restored = restoreRunUpdates(JSON.parse(wire));
        assert.deepEqual(restored.lines.map((line) => line.sequence), [12, 13]);
        assert.equal(restored.epoch, 7);
        assert.equal(restored.reset, true);
        assert.equal(restored.activity.toolUseCount, 12);
        assert.deepEqual([wire.includes(lineMark), wire.includes(toolMark)], [false, false], "BFF 応答の行・道具名に残った印");
      });
    } finally {
      await server.shutdown();
    }
  });
}

test("位置の無い最初の要求は、世代も番号も付けずに GetRunUpdates を呼ぶ", async () => {
  let received: GetRunUpdatesRequest | undefined;
  const server = await startTaktDashServer({
    runUpdates: updatesResponse({ reset: true }),
    onGetRunUpdates: (request) => {
      received = request;
    },
  });
  try {
    await withServerEnv(server.address, async () => {
      const response = await getRunUpdates(new NextRequest("http://localhost/api/runs/run-aaa/updates"), runContext("run-aaa"));
      assert.equal(response.status, 200);
      assert.equal(restoreRunUpdates(await response.json()).reset, true);
    });
    assert.equal(received?.runSlug, "run-aaa");
    assert.equal(received?.epoch, undefined, "位置の無い要求に世代を付けない");
    assert.equal(received?.afterSequence, undefined, "位置の無い要求に番号を付けない");
  } finally {
    await server.shutdown();
  }
});

test("位置の片方だけ、負の値、整数でない値、不正な runSlug の要求は 400 で、backend を呼ばない", async () => {
  const calls: string[] = [];
  const server = await startTaktDashServer({ runUpdates: updatesResponse(), calls });
  try {
    await withServerEnv(server.address, async () => {
      for (const [slug, query] of [
        ["run-aaa", "?epoch=7"],
        ["run-aaa", "?after=12"],
        ["run-aaa", "?epoch=&after="],
        ["run-aaa", "?epoch=-1&after=0"],
        ["run-aaa", "?epoch=7&after=-1"],
        ["run-aaa", "?epoch=7&after=1.5"],
        ["run-aaa", "?epoch=abc&after=1"],
        ["..", ""],
      ] as const) {
        const response = await getRunUpdates(
          new NextRequest(`http://localhost/api/runs/${encodeURIComponent(slug)}/updates${query}`),
          runContext(slug),
        );
        assert.equal(response.status, 400, `slug=${slug} query=${JSON.stringify(query)} は 400 です`);
      }
    });
    assert.deepEqual(calls, [], "指定の誤りは backend へ渡さない");
  } finally {
    await server.shutdown();
  }
});

test("GetRunUpdates が NOT_FOUND のとき Route Handler は 404 を返す", async () => {
  const server = await startTaktDashServer({ runUpdates: { code: grpc.status.NOT_FOUND, details: "missing" } });
  try {
    await withServerEnv(server.address, async () => {
      const response = await getRunUpdates(new NextRequest("http://localhost/api/runs/run-aaa/updates"), runContext("run-aaa"));
      assert.equal(response.status, 404);
    });
  } finally {
    await server.shutdown();
  }
});

test("backend の応答の runSlug が要求と違うときは 404 を返す", async () => {
  const server = await startTaktDashServer({ runUpdates: updatesResponse({ runSlug: "run-other" }) });
  try {
    await withServerEnv(server.address, async () => {
      const response = await getRunUpdates(new NextRequest("http://localhost/api/runs/run-aaa/updates"), runContext("run-aaa"));
      assert.equal(response.status, 404);
    });
  } finally {
    await server.shutdown();
  }
});

test("backend に接続できないとき Route Handler は 503 を返す", async () => {
  const closedAddress = await reserveClosedAddress();
  await withServerEnv(closedAddress, async () => {
    const response = await getRunUpdates(new NextRequest("http://localhost/api/runs/run-aaa/updates"), runContext("run-aaa"));
    assert.equal(response.status, 503);
    assert.deepEqual(await response.json(), { error: "backend に接続できません。" });
  });
});

test("v1 の保護枠が満杯なら BFF が 429 と再試行時刻を返す", async () => {
  const server = await startTaktDashServer({ runUpdates: { code: grpc.status.RESOURCE_EXHAUSTED, details: "fixture full" } });
  try {
    await withServerEnv(server.address, async () => {
      const response = await getRunUpdates(new NextRequest("http://localhost/api/runs/run-aaa/updates?record_version=1"), runContext("run-aaa"));
      assert.equal(response.status, 429);
      assert.ok(response.headers.get("retry-after"), "Retry-After を受け取れる");
      const body = await response.json();
      assert.equal(body.failure, "capacity");
      assert.ok(typeof body.error === "string" && body.error.length > 0 && !body.error.includes("fixture full"));
    });
  } finally {
    await server.shutdown();
  }
});

test("分類なしの期限終了は上流の遅れと断定せず、診断文を公開しない", async () => {
  const details = "SyntheticDeadlineDiagnostic";
  const server = await startTaktDashServer({ runUpdates: { code: grpc.status.DEADLINE_EXCEEDED, details } });
  try {
    await withServerEnv(server.address, async () => {
      const response = await getRunUpdates(new NextRequest("http://localhost/api/runs/run-aaa/updates"), runContext("run-aaa"));
      assert.ok(response.status >= 500 && response.status < 600);
      const body = await response.json();
      assert.doesNotMatch(body.error, /SyntheticDeadlineDiagnostic|takt-mcp/);
      assert.notEqual(body.failure, "upstream-slow");
      assert.match(body.error, /backend が応答しません/, "ローカルの期限終了を接続不能と区別する");
    });
  } finally {
    await server.shutdown();
  }
});

test("上流の遅れと明示された期限終了は固定の504応答になる", async () => {
  const metadata = new grpc.Metadata();
  metadata.set("x-takt-dash-failure", "upstream-slow");
  const server = await startTaktDashServer({
    runUpdates: { code: grpc.status.DEADLINE_EXCEEDED, details: "SyntheticDeadlineDiagnostic", metadata },
  });
  try {
    await withServerEnv(server.address, async () => {
      const response = await getRunUpdates(new NextRequest("http://localhost/api/runs/run-aaa/updates"), runContext("run-aaa"));
      assert.equal(response.status, 504);
      assert.deepEqual(await response.json(), {
        error: "takt-mcp からの取得に時間がかかっています。",
        failure: "upstream-slow",
      });
    });
  } finally {
    await server.shutdown();
  }
});

test("未保証の応答でも未知の記録版だけは交渉に残す", async () => {
  const marker = "UnverifiedFixtureContent";
  const unknownVersion = 77;
  const server = await startTaktDashServer({
    runUpdates: GetRunUpdatesResponse.fromJSON({
      runSlug: "run-aaa", epoch: 7, reset: true, recordVersion: unknownVersion,
      lines: [{ sequence: 1, text: marker }],
      records: [{ sequence: 1, source: "body", redactedJson: JSON.stringify({ text: marker }) }],
      activity: { latestTool: marker, toolUseCount: 4 },
    }),
  });
  try {
    await withServerEnv(server.address, async () => {
      const response = await getRunUpdates(new NextRequest("http://localhost/api/runs/run-aaa/updates"), runContext("run-aaa"));
      assert.equal(response.status, 200);
      const wire = await response.text();
      assert.ok(!wire.includes(marker));
      const restored = restoreRunUpdates(JSON.parse(wire));
      assert.equal(restored.records?.length ?? 0, 0);
      assert.equal(restored.activity.toolUseCount, 4);
      assert.equal(restored.recordVersion, unknownVersion);
      const initial = initialRunLogView("confirmed fixture line", false);
      const probe = applyRunUpdates(initial, restored);
      assert.equal(runLogRequestVersion(probe), 0);
      assert.equal(probe.cursor, undefined);
      assert.deepEqual(probe.lines, initial.lines);
      assert.notEqual(probe.unsupportedVersion, true);
      const unsupported = applyRunUpdates(probe, restored);
      assert.equal(unsupported.unsupportedVersion, true, "two unknown replies stop version negotiation");
      assert.deepEqual(unsupported.lines, initial.lines);
    });
  } finally {
    await server.shutdown();
  }
});

for (const projectionVersion of [undefined, 1]) {
  test(`空の v1 reset の確定は公開保証がある場合だけ（保証版 ${projectionVersion ?? "なし"}）`, async () => {
    const previousAt = new Date("2026-11-13T09:12:00Z");
    const resetAt = new Date("2026-11-13T09:13:00Z");
    const behavior = {
      runUpdates: GetRunUpdatesResponse.fromJSON({
        ...verifiedRunProjection, runSlug: "run-aaa", epoch: 7, reset: true,
        recordVersion: 1, oldestSequence: 1, nextSequence: 1, lastSuccessAt: previousAt.toISOString(),
        records: [{ sequence: 1, source: "body", kind: "step_complete", step: "plan", redactedJson: "{}", wireSize: 160 }],
      }),
    };
    const server = await startTaktDashServer(behavior);
    const fetchUpdates = async (query: string) => {
      const route = await getRunUpdates(
        new NextRequest(`http://localhost/api/runs/run-aaa/updates?${query}`), runContext("run-aaa"),
      );
      assert.equal(route.status, 200);
      return restoreRunUpdates(await route.json());
    };
    try {
      await withServerEnv(server.address, async () => {
        const initial = initialRunLogView("", false);
        const confirmed = applyRunUpdates(initial, await fetchUpdates("record_version=1"));
        assert.deepEqual(confirmed.cursor, { epoch: 7, sequence: 1 });
        assert.deepEqual(confirmed.lastSuccessAt, previousAt);
        assert.deepEqual(confirmed.lines.map((line) => line.text), ["step_complete plan"]);

        behavior.runUpdates = GetRunUpdatesResponse.fromJSON({
          runSlug: "run-aaa", epoch: 8, reset: true, recordVersion: 1,
          oldestSequence: 1, nextSequence: 0, lastSuccessAt: resetAt.toISOString(),
          publicProjectionVersion: projectionVersion,
        });
        const next = applyRunUpdates(confirmed, await fetchUpdates("record_version=1&epoch=7&after=1"));
        if (projectionVersion === 1) {
          assert.deepEqual(next.cursor, { epoch: 8, sequence: 0 });
          assert.deepEqual(next.lastSuccessAt, resetAt);
          assert.deepEqual(next.lines, []);
        } else {
          // Re-negotiation may clear the old cursor, while the unverified epoch must never be accepted.
          assert.deepEqual(
            { adoptedEpoch: next.cursor?.epoch === 8, lastSuccessAt: next.lastSuccessAt, lines: next.lines },
            { adoptedEpoch: false, lastSuccessAt: previousAt, lines: confirmed.lines },
            "未保証の空 reset で位置・鮮度・表示を確定しない",
          );
        }
      });
    } finally {
      await server.shutdown();
    }
  });
}
