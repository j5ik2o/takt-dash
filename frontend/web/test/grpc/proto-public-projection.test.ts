import assert from "node:assert/strict";
import test from "node:test";
import { BinaryReader } from "@bufbuild/protobuf/wire";
import { toPublicUpdates } from "../../src/grpc/public-projection.ts";
import { GetRunDetailResponse, GetRunUpdatesResponse, Run, type MessageFns } from "../../src/proto/taktdash.ts";

// A nonzero sample tests transport only. It does not declare which version the Web may trust.
function checkProjectionVersion<T>(codec: MessageFns<T>, tag?: number): void {
  const input = { publicProjectionVersion: 7 };
  const projected = codec.fromJSON(input);
  const json = codec.toJSON(projected) as Record<string, unknown>;
  assert.equal(String(json.publicProjectionVersion), "7", "保証版を JSON に残す");
  const encoded = codec.encode(projected).finish();
  if (tag !== undefined) assert.equal(new BinaryReader(encoded).uint32() >>> 3, tag);
  assert.deepEqual(codec.toJSON(codec.decode(encoded)), json);
  const legacy = codec.toJSON(codec.decode(new Uint8Array())) as Record<string, unknown>;
  assert.ok(!legacy.publicProjectionVersion, "old wire has no backend guarantee");
}

test("A1 detail の公開保証版は field 32 で JSON と wire を往復する", () => {
  checkProjectionVersion(GetRunDetailResponse, 32);
});

test("A1 updates の公開保証版は recordVersion と独立した field 12 で往復する", () => {
  checkProjectionVersion(GetRunUpdatesResponse, 12);
});

test("A1 一覧の Run も公開保証版を JSON と wire に保存する", () => {
  checkProjectionVersion(Run);
});

test("未保証の v1 応答は toPublicUpdates で historyOmitted を残さない", () => {
  const unguaranteed = GetRunUpdatesResponse.fromJSON({
    runSlug: "run-1",
    epoch: 7,
    reset: true,
    recordVersion: 1,
    oldestSequence: 1,
    nextSequence: 1,
    historyOmitted: true,
    tailUnconfirmed: true,
    publicProjectionVersion: 0,
  });
  const degraded = toPublicUpdates(unguaranteed);
  assert.equal(Boolean(degraded.historyOmitted), false);
  const json = GetRunUpdatesResponse.toJSON(degraded) as Record<string, unknown>;
  assert.equal(json.historyOmitted, undefined);
});
