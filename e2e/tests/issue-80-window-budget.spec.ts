// Inspect the real Route Handler's HTTP body and the backend's serialized unary
// response. The fixture has no compression or missing pages to account for.
import { createRequire } from "node:module";
import path from "node:path";
import { GetRunUpdatesRequest, GetRunUpdatesResponse, TaktDashServiceService } from "../../frontend/web/src/proto/taktdash";
import { RUN_SLUG } from "../support/fixture";
import { expect, test } from "../support/test";

const KiB = 1024;
const webRequire = createRequire(path.resolve(__dirname, "../../frontend/web/package.json"));

async function protobufWindow(address: string): Promise<Buffer> {
  const grpc = webRequire("@grpc/grpc-js");
  const client = new grpc.Client(address, grpc.credentials.createInsecure());
  const method = TaktDashServiceService.getRunUpdates;
  try {
    return await new Promise<Buffer>((resolve, reject) => client.makeUnaryRequest(
      method.path, method.requestSerialize, (raw: Buffer) => raw,
      GetRunUpdatesRequest.fromJSON({ runSlug: RUN_SLUG, recordVersion: 1 }),
      (error: Error | null, bytes: Buffer) => error ? reject(error) : resolve(bytes),
    ));
  } finally {
    client.close();
  }
}

test("A1 再エスケープ後の記録窓が JSON と protobuf の予算に収まる", async ({ isolatedStack: stack }) => {
  const url = `${stack.webUrl}/api/runs/${RUN_SLUG}/updates?record_version=1`;
  const read = async (query = "") => {
    const reply = await fetch(url + query);
    expect(reply.status).toBe(200);
    const bytes = Buffer.from(await reply.arrayBuffer());
    return { bytes: bytes.length, data: JSON.parse(bytes.toString("utf8")) };
  };
  // Each application JSON string contains escaped control characters, quotes
  // and backslashes. Embedding that JSON string in the HTTP response escapes it again.
  const content = ('\u0001'.repeat(8) + '"\\').repeat(50);
  const count = 196;
  const rows = Array.from({ length: count }, (_, i) => ({
    type: "step_complete", step: "plan", persona: "architect", status: "done",
    timestamp: "2026-11-30T01:00:00Z", iteration: i + 1, content,
  }));
  await stack.appendRunLog(rows.slice(0, 1));
  const control = (await read()).data;
  expect(control.recordVersion).toBe(1);
  const sample = control.records.at(-1);
  expect(JSON.parse(sample.redactedJson).content === content).toBe(true);
  const sampleBytes = Buffer.byteLength(JSON.stringify(sample));
  expect(sampleBytes * count).toBeGreaterThan(512 * KiB);
  const through = async (iteration: number) => {
    let window = await read();
    await expect.poll(async () => {
      if (Number(window.data.records?.at(-1)?.iteration) !== iteration) window = await read();
      return Number(window.data.records?.at(-1)?.iteration);
    }).toBe(iteration);
    return window;
  };
  // Capture the actual records before eviction to verify that adding the
  // immediately preceding record would exceed the byte budget.
  const half = count / 2;
  await stack.appendRunLog(rows.slice(1, half));
  const prefix = (await through(half)).data.records;
  await stack.appendRunLog(rows.slice(half));
  const window = await through(count);
  const { data } = window;
  const records: { sequence: number; iteration: number; wireSize: number; redactedJson: string }[] = data.records;
  expect(data.reset).toBe(true);
  expect(data.historyOmitted).toBe(true);
  expect(records.length).toBeLessThan(count);
  const oldest = Number(data.oldestSequence);
  const next = Number(data.nextSequence);
  expect(records.map(r => Number(r.sequence))).toEqual(Array.from({ length: records.length }, (_, i) => oldest + i));
  expect(records.map(r => Number(r.iteration))).toEqual(Array.from({ length: records.length }, (_, i) => count - records.length + 1 + i));
  expect(Number(records.at(-1)!.sequence)).toBe(next);

  const proto = await protobufWindow(stack.backendAddress);
  const protoJson = GetRunUpdatesResponse.toJSON(GetRunUpdatesResponse.decode(proto)) as Record<string, unknown>;
  expect([protoJson.epoch, protoJson.oldestSequence, protoJson.nextSequence, protoJson.historyOmitted])
    .toEqual([data.epoch, data.oldestSequence, data.nextSequence, true]);
  expect((protoJson.records as unknown[]).length).toBe(records.length);
  expect.soft(proto.length, "protobuf response bytes").toBeLessThanOrEqual(512 * KiB);
  expect.soft(window.bytes, `BFF response bytes (protobuf ${proto.length}, records ${records.length}, next ${next})`).toBeLessThanOrEqual(512 * KiB);
  expect.soft(Buffer.byteLength(JSON.stringify(records)), "BFF records bytes").toBeLessThanOrEqual(508 * KiB);
  // Half of these identical-size inputs fit even after re-escaping. A shorter
  // suffix already lost at least one record that was within budget.
  expect.soft(records.length).toBeGreaterThanOrEqual(half);
  const previous = prefix.find((r: { sequence: number }) => Number(r.sequence) === oldest - 1);
  expect.soft(Boolean(previous), "先頭の直前にあった実レコード").toBe(true);
  if (previous) {
    const candidate = [previous, ...records];
    const jsonBytes = Buffer.byteLength(JSON.stringify(candidate));
    const protoBytes = GetRunUpdatesResponse.encode(GetRunUpdatesResponse.fromJSON({ records: candidate })).finish().length;
    expect.soft(Math.max(jsonBytes, protoBytes), "直前の1件まで含めると記録予算を超える").toBeGreaterThan(508 * KiB);
  }
  const sizes = records.map(r => Buffer.byteLength(JSON.stringify(r)));
  expect.soft(Math.max(...sizes)).toBeLessThanOrEqual(16 * KiB);
  expect.soft(records.every((r, i) => Number(r.wireSize) >= sizes[i] + 1), "wireSize covers the actual JSON record").toBe(true);

  const delta = (await read(`&epoch=${data.epoch}&after=${next}`)).data;
  expect(delta.epoch).toBe(data.epoch);
  expect(delta.reset ?? false).toBe(false);
  expect(delta.records ?? []).toEqual([]);
  expect(Number(delta.nextSequence)).toBe(next);
  expect.soft(delta.historyOmitted ?? false, "空差分でも同じ世代の欠落注記を残す").toBe(true);
});
