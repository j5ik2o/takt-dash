// run 詳細のログの追記分を画面の状態へ適用する契約。
//
// 初期表示は RSC が GetRunDetail から得た log_tail の行です。ポーリングで届いた追記分は、
// reset なら行を置き換え、そうでなければ末尾へ足す。保持する行は上限で止め、古い行から捨てる。
// 続きの位置（世代と最後の通し番号）と活動の印は、届いた応答の値へ差し替える。
import test from "node:test";
import assert from "node:assert/strict";
import { setImmediate as nextTurn } from "node:timers/promises";
import { startRunLogUpdates } from "../../src/components/run-log-updates.ts";
import type { RunLogView, RunUpdates } from "../../src/state/run-log-stream.ts";
import * as runLog from "../../src/state/run-log-stream.ts";

const {
  MAX_RUN_LOG_LINES,
  applyRunUpdates,
  degradeUnguaranteedUpdates,
  initialRunLogView,
  restoreRunUpdates,
  runUpdatesUrl,
} = runLog;

const texts = (view: RunLogView): string[] => view.lines.map((line) => line.text);

const updates = (overrides: Partial<RunUpdates> = {}): RunUpdates => ({
  epoch: 7,
  reset: false,
  lines: [],
  activity: { latestTool: undefined, toolUseCount: 0, updatedAt: undefined },
  logsRemoved: false,
  ...overrides,
});

const v1 = (fields: Record<string, unknown>) => restoreRunUpdates({ epoch: 7, recordVersion: 1, ...fields });

function windowRecord(sequence: number, source: "body" | "session" | "remote", content = "") {
  const record = {
    sequence, source, filename: { body: "run.jsonl", session: "session.jsonl", remote: undefined }[source],
    kind: source === "session" ? "provider_event" : "step_complete", step: "plan",
    redactedJson: JSON.stringify({ content }), wireSize: 0,
  };
  // wireSize 自身の桁とレコード間の区切り1バイトを含める。
  while (record.wireSize !== Buffer.byteLength(JSON.stringify(record)) + 1) {
    record.wireSize = Buffer.byteLength(JSON.stringify(record)) + 1;
  }
  return record;
}

const bodyRecord = (sequence: number, content = "") => windowRecord(sequence, "body", content);

test("初期表示は log_tail の行で、続きの位置も活動の印もまだ持たない", () => {
  const view = initialRunLogView("2026-11-13T09:01:00Z step_complete plan\n2026-11-13T09:05:00Z step_start implement", false);
  assert.deepEqual(texts(view), ["2026-11-13T09:01:00Z step_complete plan", "2026-11-13T09:05:00Z step_start implement"]);
  assert.equal(view.cursor, undefined, "最初のポーリングは位置を送らず、全体を受け取る");
  assert.equal(view.activity, undefined);
  assert.equal(view.logsRemoved, false);
});

test("空の log_tail は0行で、ログが残っていない run はそのことを保持する", () => {
  assert.deepEqual(texts(initialRunLogView("", false)), []);
  assert.equal(initialRunLogView("", true).logsRemoved, true);
});

test("reset の応答は行を置き換え、続きの位置を最後の行の番号にする", () => {
  const view = initialRunLogView("初期の行", false);
  const next = applyRunUpdates(
    view,
    updates({ reset: true, lines: [{ sequence: 3, text: "a" }, { sequence: 4, text: "b" }] }),
  );
  assert.deepEqual(texts(next), ["a", "b"], "初期の行を重複させず置き換える");
  assert.deepEqual(next.cursor, { epoch: 7, sequence: 4 });
});

test("差分の応答は既存の行を保ったまま末尾へ足す", () => {
  const base = applyRunUpdates(initialRunLogView("", false), updates({ reset: true, lines: [{ sequence: 1, text: "a" }] }));
  const next = applyRunUpdates(base, updates({ lines: [{ sequence: 2, text: "b" }, { sequence: 3, text: "c" }] }));
  assert.deepEqual(texts(next), ["a", "b", "c"]);
  assert.deepEqual(next.cursor, { epoch: 7, sequence: 3 });
});

test("行の無い差分の応答は行を変えず、続きの位置を保つ", () => {
  const base = applyRunUpdates(initialRunLogView("", false), updates({ reset: true, lines: [{ sequence: 5, text: "a" }] }));
  const next = applyRunUpdates(base, updates());
  assert.deepEqual(texts(next), ["a"]);
  assert.deepEqual(next.cursor, { epoch: 7, sequence: 5 }, "行が無い応答の後も前回の位置から続ける");
});

test("行の無い reset の応答は行を空にする", () => {
  const base = applyRunUpdates(initialRunLogView("", false), updates({ reset: true, lines: [{ sequence: 5, text: "a" }] }));
  const next = applyRunUpdates(base, updates({ epoch: 9, reset: true, lines: [] }));
  assert.deepEqual(texts(next), [], "reset は行が無くても前の世代の行を残さない");
});

test("A1 空 reset は末尾0で確定し、非ゼロなら表示と省略注記を保って位置なしで取り直す", () => {
  const base = applyRunUpdates(initialRunLogView("", false), v1({
    reset: true, oldestSequence: 2, nextSequence: 2, historyOmitted: true, records: [bodyRecord(2)],
  }));
  assert.deepEqual(texts(base), ["step_complete plan"]);
  assert.equal(base.historyOmitted, true);
  const empty = { epoch: 8, reset: true, oldestSequence: 1, records: [] };
  const valid = applyRunUpdates(base, v1({ ...empty, nextSequence: 0 }));
  assert.deepEqual(texts(valid), []);
  assert.deepEqual(valid.cursor, { epoch: 8, sequence: 0 });
  assert.equal(valid.historyOmitted, false);

  const retry = applyRunUpdates(base, v1({ ...empty, nextSequence: 4 }));
  assert.equal(retry.cursor, undefined);
  assert.deepEqual(texts(retry), texts(base));
  assert.equal(retry.historyOmitted, true);
});

test("A1 末尾0でも oldest が1でない空 reset は確定しない", () => {
  const base = applyRunUpdates(initialRunLogView("", false), v1({
    reset: true, oldestSequence: 2, nextSequence: 2, historyOmitted: true, records: [bodyRecord(2)],
  }));
  const retry = applyRunUpdates(base, v1({ epoch: 8, reset: true, oldestSequence: 3, nextSequence: 0 }));
  assert.equal(retry.cursor, undefined);
  assert.deepEqual(retry.lines, base.lines);
  assert.equal(retry.historyOmitted, true);

  const confirmed = applyRunUpdates(retry, v1({ epoch: 8, reset: true, oldestSequence: 1 }));
  assert.deepEqual(confirmed.lines, []);
  assert.deepEqual(confirmed.cursor, { epoch: 8, sequence: 0 });
  assert.equal(confirmed.historyOmitted, false);
});

test("A1 after が oldest−1 より前なら、番号が続く差分でも位置なし reset を待つ", () => {
  const base = applyRunUpdates(initialRunLogView("", false), v1({
    reset: true, oldestSequence: 1, nextSequence: 1, records: [bodyRecord(1)],
  }));
  const diff = { nextSequence: 3, historyOmitted: true, records: [bodyRecord(2), bodyRecord(3)] };
  const adjacent = applyRunUpdates(base, v1({ ...diff, oldestSequence: 2 }));
  assert.deepEqual(adjacent.cursor, { epoch: 7, sequence: 3 });
  assert.deepEqual(adjacent.lines.slice(-2).map(line => line.sequence), [2, 3]);
  assert.equal(adjacent.historyOmitted, true);

  const retry = applyRunUpdates(base, v1({ ...diff, oldestSequence: 3 }));
  assert.equal(retry.cursor, undefined);
  assert.deepEqual(retry.lines, base.lines);
  assert.equal(retry.historyOmitted, false);
  const confirmed = applyRunUpdates(retry, v1({
    reset: true, oldestSequence: 3, nextSequence: 3, historyOmitted: true, records: [bodyRecord(3)],
  }));
  assert.deepEqual(confirmed.lines.map(line => line.sequence), [3]);
  assert.deepEqual(confirmed.cursor, { epoch: 7, sequence: 3 });
  assert.equal(confirmed.historyOmitted, true);
});

test("A1 本体とセッションの混在する reset は全記録で200件までを確定し、本体の行を表示する", () => {
  const sessions = Array.from({ length: 199 }, (_, i) => windowRecord(i + 2, "session"));
  const records = [...sessions, bodyRecord(201)];
  const page = { reset: true, oldestSequence: 2, historyOmitted: true, records, nextSequence: 201 };
  const previous = applyRunUpdates(initialRunLogView("", false), v1({
    reset: true, oldestSequence: 1, nextSequence: 1, records: [bodyRecord(1)],
  }));
  const base = applyRunUpdates(previous, v1(page));
  assert.deepEqual(base.lines.map(line => line.sequence), [201]);
  assert.deepEqual(base.cursor, { epoch: 7, sequence: 201 });
  assert.equal(base.historyOmitted, true);

  const retry = applyRunUpdates(base, v1({
    ...page, epoch: 8, oldestSequence: 1, historyOmitted: false, records: [bodyRecord(1), ...records],
  }));
  assert.equal(retry.cursor, undefined);
  assert.deepEqual(retry.lines, base.lines);
  assert.equal(retry.historyOmitted, true);
});

test("A1 合法な差分を足すときも累積508 KiB以内の連続末尾と省略注記を保つ", () => {
  const budget = 508 * 1024;
  const records = Array.from({ length: 64 }, (_, i) => bodyRecord(i + 1, "x".repeat(16_000)));
  const first = records.slice(0, 32);
  const second = records.slice(32);
  const bytes = (page: typeof records) => page.reduce((sum, record) => sum + record.wireSize, 0);
  assert.ok(records.every(record => record.wireSize <= 16 * 1024));
  assert.ok(bytes(first) <= budget && bytes(second) <= budget);
  assert.ok(bytes(second) + first[31].wireSize > budget, "33番の直前の1件を残すと上限を超える");
  const base = applyRunUpdates(initialRunLogView("", false), v1({
    reset: true, oldestSequence: 1, nextSequence: 32, records: first,
  }));
  assert.deepEqual(base.lines.map(line => line.sequence), first.map(record => record.sequence));
  assert.deepEqual(base.cursor, { epoch: 7, sequence: 32 });
  assert.equal(base.historyOmitted, false);

  const next = applyRunUpdates(base, v1({
    oldestSequence: 33, nextSequence: 64, historyOmitted: true, records: second,
  }));
  assert.deepEqual(next.cursor, { epoch: 7, sequence: 64 });
  assert.equal(next.historyOmitted, true);
  assert.deepEqual(next.lines.map(line => line.sequence), second.map(record => record.sequence));
});

test("A1 非表示のセッションの wireSize も差分をまたいで累積し、収まる本体行だけを残す", () => {
  const body = [bodyRecord(1, "x".repeat(8_000)), bodyRecord(2)];
  const sessions = Array.from({ length: 32 }, (_, i) => windowRecord(i + 3, "session", "x".repeat(16_000)));
  const budget = 508 * 1024;
  const bytes = (records: typeof body) => records.reduce((sum, row) => sum + row.wireSize, 0);
  assert.ok(body.length + sessions.length < 200);
  assert.ok([...body, ...sessions].every(row => row.wireSize <= 16 * 1024));
  assert.ok(bytes(body) + bytes(sessions.slice(0, 16)) <= budget);
  assert.ok(bytes(body) + bytes(sessions) > budget && body[1].wireSize + bytes(sessions) <= budget);

  const base = applyRunUpdates(initialRunLogView("", false), v1({
    reset: true, oldestSequence: 1, nextSequence: 2, records: body,
  }));
  const halfway = applyRunUpdates(base, v1({ oldestSequence: 1, nextSequence: 18, records: sessions.slice(0, 16) }));
  assert.deepEqual(halfway.lines.map(line => line.sequence), [1, 2]);
  assert.deepEqual(halfway.cursor, { epoch: 7, sequence: 18 });
  assert.equal(halfway.historyOmitted, false);

  const full = applyRunUpdates(halfway, v1({
    oldestSequence: 2, nextSequence: 34, historyOmitted: true, records: sessions.slice(16),
  }));
  assert.deepEqual(full.cursor, { epoch: 7, sequence: 34 });
  assert.equal(full.historyOmitted, true);
  assert.deepEqual(full.lines.map(line => line.sequence), [2]);
});

for (const [label, fields] of [
  ["差分", { oldestSequence: 1, nextSequence: 5, records: [bodyRecord(5)] }],
  ["reset", { reset: true, oldestSequence: 5, nextSequence: 5, historyOmitted: true, records: [bodyRecord(5)] }],
  ["末尾未確認応答", { tailUnconfirmed: true }],
] as const) {
  test(`A1 v0 の位置への v1 ${label}は捨て、位置なし reset を受けて版・行・位置を確定する`, () => {
    const legacy = applyRunUpdates(initialRunLogView("", false), updates({
      reset: true, lines: [{ sequence: 4, text: "legacy" }],
    }));
    assert.equal(legacy.recordVersion, 0);
    assert.deepEqual(legacy.cursor, { epoch: 7, sequence: 4 });
    const retry = applyRunUpdates(legacy, v1(fields));
    assert.equal(retry.cursor, undefined);
    assert.deepEqual(texts(retry), ["legacy"]);
    assert.equal(retry.historyOmitted, legacy.historyOmitted);
    assert.notEqual(retry.tailUnconfirmed, true);
    assert.equal(runLog.runLogRequestVersion(retry), 1, "位置なしの要求で v1 の窓を取得する");

    const confirmed = applyRunUpdates(retry, v1({
      epoch: 8, reset: true, oldestSequence: 1, nextSequence: 1, records: [bodyRecord(1)],
    }));
    assert.equal(confirmed.recordVersion, 1);
    assert.deepEqual(texts(confirmed), ["step_complete plan"]);
    assert.deepEqual(confirmed.cursor, { epoch: 8, sequence: 1 });
  });
}

test("保持する行は上限で止め、古い行から捨てる", () => {
  const many = Array.from({ length: MAX_RUN_LOG_LINES + 5 }, (_, index) => ({ sequence: index + 1, text: `line-${index + 1}` }));
  const next = applyRunUpdates(initialRunLogView("", false), updates({ reset: true, lines: many }));
  assert.equal(next.lines.length, MAX_RUN_LOG_LINES);
  assert.equal(texts(next)[0], "line-6", "古い行から捨てる");
  assert.equal(texts(next).at(-1), `line-${MAX_RUN_LOG_LINES + 5}`);

  const appended = applyRunUpdates(next, updates({ lines: [{ sequence: MAX_RUN_LOG_LINES + 6, text: "newest" }] }));
  assert.equal(appended.lines.length, MAX_RUN_LOG_LINES, "差分で足しても上限を超えない");
  assert.equal(texts(appended).at(-1), "newest");
  assert.equal(texts(appended)[0], "line-7");
});

test("活動の印とログが残っていないことは、届いた応答の値へ差し替える", () => {
  const updatedAt = new Date("2026-11-13T09:12:00Z");
  const next = applyRunUpdates(
    initialRunLogView("", false),
    updates({ activity: { latestTool: "Bash", toolUseCount: 12, updatedAt } }),
  );
  assert.deepEqual(next.activity, { latestTool: "Bash", toolUseCount: 12, updatedAt });

  const removed = applyRunUpdates(next, updates({ logsRemoved: true }));
  assert.equal(removed.logsRemoved, true);
});

test("適用は元の状態を書き換えない", () => {
  const base = applyRunUpdates(initialRunLogView("", false), updates({ reset: true, lines: [{ sequence: 1, text: "a" }] }));
  applyRunUpdates(base, updates({ lines: [{ sequence: 2, text: "b" }] }));
  assert.deepEqual(texts(base), ["a"]);
  assert.deepEqual(base.cursor, { epoch: 7, sequence: 1 });
});

test("Route Handler の URL は、位置が無ければ問い合わせを付けず、あれば世代と番号を付ける", () => {
  assert.equal(runUpdatesUrl("run-aaa", undefined), "/api/runs/run-aaa/updates");
  assert.equal(runUpdatesUrl("run-aaa", { epoch: 7, sequence: 12 }), "/api/runs/run-aaa/updates?epoch=7&after=12");
});

test("応答の JSON（proto の JSON 表現）から追記分を復元する", () => {
  // proto の JSON 表現は既定値（reset=false、空の行、0件）を省き、int64 を文字列で表すことがある。
  assert.deepEqual(
    restoreRunUpdates({
      runSlug: "run-aaa",
      epoch: "1731488400000",
      reset: true,
      lines: [{ sequence: "3", text: "2026-11-13T09:05:00Z step_start implement" }],
      activity: { latestTool: "Bash", toolUseCount: "12", updatedAt: "2026-11-13T09:12:00Z" },
    }),
    {
      epoch: 1731488400000,
      reset: true,
      lines: [{ sequence: 3, text: "2026-11-13T09:05:00Z step_start implement" }],
      activity: { latestTool: "Bash", toolUseCount: 12, updatedAt: new Date("2026-11-13T09:12:00Z") },
      logsRemoved: false,
    },
  );
  assert.deepEqual(restoreRunUpdates({ runSlug: "run-aaa", epoch: 7, activity: {} }), {
    epoch: 7,
    reset: false,
    lines: [],
    activity: { latestTool: undefined, toolUseCount: 0, updatedAt: undefined },
    logsRemoved: false,
  });
  assert.equal(restoreRunUpdates({ runSlug: "run-aaa", epoch: 7, logsRemoved: true }).logsRemoved, true);
});

const confirmedAt = "2026-11-13T09:12:00Z";
const laterAt = "2026-11-13T09:13:00Z";

function unconfirmedRemoteWindow(): RunLogView {
  const confirmed = applyRunUpdates(initialRunLogView("", false), v1({
    reset: true, oldestSequence: 4, nextSequence: 4, records: [windowRecord(4, "remote")],
    activity: { toolUseCount: 2 }, historyOmitted: true, lastSuccessAt: confirmedAt,
  }));
  return applyRunUpdates(confirmed, v1({ tailUnconfirmed: true, activity: { toolUseCount: 2 } }));
}

const legacyReset = () => restoreRunUpdates({
  epoch: 11, reset: true, lines: [{ sequence: 3, text: "legacy row" }], activity: { toolUseCount: 3 },
});

test("A1 v1 位置への旧版応答は、位置なしの v0 reset を待つ間の表示・活動・鮮度を変えない", () => {
  const base = unconfirmedRemoteWindow();
  assert.deepEqual(base.cursor, { epoch: 7, sequence: 4 });
  assert.equal(base.tailUnconfirmed, true);
  assert.equal(base.lastSuccessAt?.toISOString(), new Date(confirmedAt).toISOString());

  const retry = applyRunUpdates(base, legacyReset());
  assert.equal(retry.cursor, undefined);
  assert.deepEqual(retry.lines, base.lines);
  assert.deepEqual(retry.activity, base.activity);
  assert.equal(retry.tailUnconfirmed, true);
  assert.deepEqual(retry.lastSuccessAt, base.lastSuccessAt);
  assert.equal(retry.historyOmitted, true);
});

test("A1 位置なしの v0 reset で旧表示を確定すると、v1 の末尾未確認と成功時刻を消す", () => {
  const retry = applyRunUpdates(unconfirmedRemoteWindow(), legacyReset());
  const legacy = applyRunUpdates(retry, legacyReset());
  assert.equal(legacy.recordVersion, 0);
  assert.deepEqual(texts(legacy), ["legacy row"]);
  assert.deepEqual(legacy.cursor, { epoch: 11, sequence: 3 });
  assert.equal(legacy.activity?.toolUseCount, 3);
  assert.deepEqual([legacy.tailUnconfirmed === true, legacy.lastSuccessAt], [false, undefined]);
});

for (const context of ["版切替待ち", "初回"] as const) {
  test(`A1 ${context}の位置なし v0 差分は、確認済みの行に足さず正規の reset を待つ`, () => {
    const diff = restoreRunUpdates({ epoch: 11, lines: [{ sequence: 6, text: "delta" }], activity: { toolUseCount: 9 } });
    const waiting = context === "初回" ? initialRunLogView("initial", false)
      : applyRunUpdates(unconfirmedRemoteWindow(), legacyReset());
    const retry = applyRunUpdates(waiting, diff);
    assert.deepEqual(retry.lines, waiting.lines);
    assert.equal(retry.cursor, undefined);
    assert.deepEqual(retry.activity, waiting.activity);
    assert.deepEqual(retry.lastSuccessAt, waiting.lastSuccessAt);
    const confirmed = applyRunUpdates(retry, legacyReset());
    assert.deepEqual(texts(confirmed), ["legacy row"]);
    assert.deepEqual(confirmed.cursor, { epoch: 11, sequence: 3 });
  });
}

for (const logsRemoved of [false, true]) {
  test(`A1 v0 位置への v1 応答は活動・鮮度を採用せず、logsRemoved=${logsRemoved} を先に扱う`, () => {
    const legacy = applyRunUpdates(initialRunLogView("", false), legacyReset());
    const reply = v1({
      reset: true, epoch: 12, oldestSequence: 1, nextSequence: 1, records: [bodyRecord(1)],
      activity: { toolUseCount: 99 }, historyOmitted: true, lastSuccessAt: laterAt, logsRemoved,
    });
    const retry = applyRunUpdates(legacy, reply);
    assert.equal(retry.logsRemoved, logsRemoved);
    assert.equal(retry.cursor, undefined);
    assert.deepEqual(retry.lines, logsRemoved ? [] : legacy.lines);
    assert.deepEqual(retry.lastSuccessAt, legacy.lastSuccessAt);
    assert.deepEqual(retry.activity, legacy.activity);
  });
}

function sizedRecord(sequence: number, size: number) {
  const overhead = bodyRecord(sequence, "x".repeat(size)).wireSize - size;
  const record = bodyRecord(sequence, "x".repeat(size - overhead));
  assert.equal(record.wireSize, size, "区切りと wireSize 自身を含む実際の JSON のサイズ");
  return record;
}

for (const badField of ["sequence=0", "wireSize missing", "wireSize>16 KiB"] as const) {
  test(`A1 非空レコードの ${badField} を拒否し、位置なし reset で回復する`, () => {
    const base = unconfirmedRemoteWindow();
    const sequence = badField === "sequence=0" ? 0 : 1;
    const row = badField === "wireSize>16 KiB" ? sizedRecord(sequence, 16 * 1024 + 1) : bodyRecord(sequence);
    const wireRecord: Partial<typeof row> = { ...row };
    if (badField === "wireSize missing") delete wireRecord.wireSize;
    const retry = applyRunUpdates(base, v1({
      reset: true, epoch: 17, oldestSequence: sequence, nextSequence: sequence,
      records: [wireRecord],
    }));
    assert.equal(retry.cursor, undefined);
    assert.deepEqual(retry.lines, base.lines);
    assert.equal(retry.historyOmitted, true);
    const valid = applyRunUpdates(retry, v1({
      reset: true, epoch: 17, oldestSequence: 1, nextSequence: 1, records: [bodyRecord(1)],
    }));
    assert.deepEqual(valid.cursor, { epoch: 17, sequence: 1 });
  });
}

test("A1 空窓の末尾0に、16 KiBちょうどの1番の記録を追記できる", () => {
  const empty = applyRunUpdates(initialRunLogView("", false), v1({ reset: true, oldestSequence: 1, nextSequence: 0 }));
  assert.deepEqual(empty.cursor, { epoch: 7, sequence: 0 });
  const maximum = sizedRecord(1, 16 * 1024);
  const next = applyRunUpdates(empty, v1({ oldestSequence: 1, nextSequence: 1, records: [maximum] }));
  assert.deepEqual(texts(next), ["step_complete plan"]);
  assert.deepEqual(next.cursor, { epoch: 7, sequence: 1 });
  assert.equal(next.lines[0]?.wireSize, maximum.wireSize);
});

test("A1 要求版に従う上流が v1 対応→旧版→v1 対応に戻ると、位置なし reset で同じ run の窓を復元する", async (t) => {
  t.mock.timers.enable({ apis: ["Date", "setTimeout"], now: Date.parse(confirmedAt) });
  const controller = new AbortController();
  t.after(() => controller.abort());
  let phase: "initial" | "old" | "upgraded" = "initial";
  let latest = initialRunLogView("", false);
  let cursorlessV1Reset = false;
  let fetchError: unknown;
  const handle = startRunLogUpdates({
    initialView: latest, intervalMs: 1000, signal: controller.signal,
    fetchUpdates: async (cursor, requestedVersion) => {
      // 旧上流は版指定を無視する。再対応後の上流も、v0 要求には v0 を返す。
      if (phase === "old" || requestedVersion === 0) {
        return cursor?.epoch === 11 ? restoreRunUpdates({ epoch: 11 }) : legacyReset();
      }
      assert.equal(requestedVersion, 1);
      const epoch = phase === "upgraded" ? 19 : 7;
      if (phase === "upgraded" && cursor === undefined) cursorlessV1Reset = true;
      return v1({
        epoch, reset: true, oldestSequence: 1, nextSequence: 1, records: [windowRecord(1, "remote")],
        activity: { toolUseCount: 8 }, lastSuccessAt: laterAt,
      });
    },
    onView: (view) => {
      latest = view;
      if (phase === "initial" && view.cursor?.epoch === 7) phase = "old";
      if (phase === "old" && view.cursor?.epoch === 11) {
        assert.deepEqual(texts(view), ["legacy row"]);
        phase = "upgraded";
      }
      if (view.cursor?.epoch === 19) assert.ok(cursorlessV1Reset, "旧位置に返った v1 reset は確定しない");
    },
    onError: (error) => { fetchError = error; },
  });
  // 通常のポーリングを仮想時計で進める。監視期限は試験の無限ループ防止用で、
  // 再交渉までの周期数・経過時間・v0 要求の回数は表明しない。
  const watchdog = AbortSignal.timeout(1500);
  try {
    while (latest.cursor?.epoch !== 19 && fetchError === undefined && !watchdog.aborted) {
      await nextTurn();
      t.mock.timers.tick(1000);
    }
  } finally {
    handle.stop();
  }
  assert.ifError(fetchError);
  assert.equal(phase, "upgraded", "v1 の確定後、旧 backend の位置なし reset も確定した");
  assert.ok(cursorlessV1Reset, "上流の再対応後、Web から位置なしの v1 要求が届く");
  assert.equal(latest.recordVersion, 1);
  assert.deepEqual(latest.cursor, { epoch: 19, sequence: 1 });
  assert.deepEqual(texts(latest), ["step_complete plan"]);
  assert.equal(latest.activity?.toolUseCount, 8);
  assert.deepEqual(latest.lastSuccessAt, new Date(laterAt));
});

test("A1 旧 backend の位置なし初回を1回で確定し、次の v0 差分を足せる", () => {
  const legacy = applyRunUpdates(initialRunLogView("initial", false), legacyReset());
  assert.equal(legacy.recordVersion, 0);
  assert.deepEqual(texts(legacy), ["legacy row"]);
  assert.deepEqual(legacy.cursor, { epoch: 11, sequence: 3 });
  const next = applyRunUpdates(legacy, restoreRunUpdates({
    epoch: 11, lines: [{ sequence: 4, text: "next legacy row" }], activity: { toolUseCount: 4 },
  }));
  assert.deepEqual(texts(next), ["legacy row", "next legacy row"]);
  assert.deepEqual(next.cursor, { epoch: 11, sequence: 4 });
  assert.equal(next.activity?.toolUseCount, 4);
});

function confirmedDisplay(view: RunLogView) {
  const { recordVersion, lines, activity, lastSuccessAt, tailUnconfirmed, historyOmitted } = view;
  return { recordVersion, lines, activity, lastSuccessAt, tailUnconfirmed, historyOmitted };
}

type LogRequest = { version: number; cursor: RunLogView["cursor"] };

function legacyReply(cursor: LogRequest["cursor"], last: number): RunUpdates {
  const reset = cursor?.epoch !== 11;
  const first = reset ? Math.max(1, last - 19) : cursor.sequence + 1;
  return restoreRunUpdates({
    epoch: 11,
    reset,
    lines: Array.from({ length: last - first + 1 }, (_, offset) => {
      const sequence = first + offset;
      return { sequence, text: `legacy row ${sequence}` };
    }),
    activity: { latestTool: "Read", toolUseCount: last, updatedAt: confirmedAt },
  });
}

for (const outcome of ["旧版 reset", "通信失敗", "未知版"] as const) {
  test(`A1 v1 探索が「${outcome}」なら確定表示を保ち、次は通常取得か旧版探索に移る`, async (t) => {
    t.mock.timers.enable({ apis: ["setTimeout"] });
    const controller = new AbortController();
    t.after(() => controller.abort());

    const first = applyRunUpdates(initialRunLogView("", false), legacyReply(undefined, 20));
    const legacy = applyRunUpdates(first, legacyReply(first.cursor, 40));
    assert.equal(legacy.lines.length, 40, "旧 backend の reset で返る20行より十分に多く積む");
    let latest = legacy;
    let probe: LogRequest | undefined;
    let requestAfterProbe: LogRequest | undefined;
    let viewBeforeNextRequest: RunLogView | undefined;
    let failureNotifications = 0;
    const transportFailure = new Error("synthetic transport failure");

    const handle = startRunLogUpdates({
      signal: controller.signal,
      intervalMs: 1000,
      initialView: legacy,
      fetchUpdates: async (cursor, version) => {
        if (probe !== undefined) {
          requestAfterProbe = { version, cursor };
          viewBeforeNextRequest = latest;
          return legacyReply(cursor, 41);
        }
        if (version === 1) {
          probe = { version, cursor };
          if (outcome === "通信失敗") throw transportFailure;
          if (outcome === "未知版") return restoreRunUpdates({ epoch: 17, recordVersion: 9 });
          // 旧 backend は要求版を無視し、位置を送らない要求には末尾20行を返す。
          return legacyReply(cursor, 41);
        }
        return legacyReply(cursor, 40);
      },
      onView: (view) => { latest = view; },
      onError: () => { failureNotifications += 1; },
    });

    // 探索の周期数は受け入れ条件にせず、最初の探索の次の要求まで進める。
    const watchdog = AbortSignal.timeout(1500);
    try {
      while (requestAfterProbe === undefined && !watchdog.aborted) {
        await nextTurn();
        t.mock.timers.tick(1000);
      }
      await nextTurn();
    } finally {
      handle.stop();
    }

    assert.deepEqual(probe, { version: 1, cursor: undefined }, "v1 を位置なしで探索する");
    assert.ok(viewBeforeNextRequest, "探索の次の取得が始まる");
    if (outcome === "未知版") {
      assert.deepEqual(requestAfterProbe, { version: 0, cursor: undefined }, "未知版には位置なし v0 を一度試す");
      assert.deepEqual(confirmedDisplay(viewBeforeNextRequest), confirmedDisplay(legacy));
    } else {
      assert.deepEqual(
        { nextRequest: requestAfterProbe, cursor: viewBeforeNextRequest.cursor, display: confirmedDisplay(viewBeforeNextRequest) },
        { nextRequest: { version: 0, cursor: legacy.cursor }, cursor: legacy.cursor, display: confirmedDisplay(legacy) },
        "探索の結果を表示に混ぜず、確定済みの位置から v0 の通常取得を再開する",
      );
      assert.deepEqual(latest.cursor, { epoch: 11, sequence: 41 });
      assert.deepEqual(texts(latest), [...texts(legacy), "legacy row 41"]);
      assert.equal(latest.activity?.toolUseCount, 41);
      assert.equal(failureNotifications, 0, "探索だけの失敗は通常取得の失敗として通知しない");
    }
  });
}

test("A1 初回の位置なし v0 空応答は RSC の行を保って活動を反映し、正規 reset を受けられる", () => {
  const initial = initialRunLogView("初期の行", false);
  const activity = { latestTool: "Read", toolUseCount: 4 };
  const empty = applyRunUpdates(initial, restoreRunUpdates({ epoch: 11, activity }));
  assert.equal(empty.recordVersion, 0);
  assert.deepEqual(texts(empty), ["初期の行"]);
  assert.equal(empty.cursor, undefined);
  assert.deepEqual(empty.activity, { ...activity, updatedAt: undefined });
  assert.equal(runLog.runLogRequestVersion(empty), 0);

  const next = applyRunUpdates(empty, legacyReset());
  assert.deepEqual(texts(next), ["legacy row"]);
  assert.deepEqual(next.cursor, { epoch: 11, sequence: 3 });
});

test("A1 v0 への切替待ちでは空差分で版・活動・鮮度を確定せず、正規 reset を待つ", () => {
  const base = unconfirmedRemoteWindow();
  const waiting = applyRunUpdates(base, legacyReset());
  const empty = applyRunUpdates(waiting, restoreRunUpdates({ epoch: 11, activity: { toolUseCount: 99 } }));
  assert.deepEqual(confirmedDisplay(empty), confirmedDisplay(base));
  assert.equal(empty.cursor, undefined);
  assert.equal(runLog.runLogRequestVersion(empty), 0);

  const confirmed = applyRunUpdates(empty, legacyReset());
  assert.equal(confirmed.recordVersion, 0);
  assert.deepEqual(texts(confirmed), ["legacy row"]);
  assert.deepEqual(confirmed.cursor, { epoch: 11, sequence: 3 });
  assert.equal(confirmed.activity?.toolUseCount, 3);
  assert.equal(confirmed.lastSuccessAt, undefined);
  assert.notEqual(confirmed.tailUnconfirmed, true);
});

test("A1 v1 への切替待ちでは末尾未確認で版・活動・鮮度を確定せず、正規 reset を待つ", () => {
  const legacy = applyRunUpdates(initialRunLogView("", false), legacyReset());
  const waiting = applyRunUpdates(legacy, v1({ tailUnconfirmed: true }));
  const unconfirmed = applyRunUpdates(waiting, v1({
    tailUnconfirmed: true, activity: { toolUseCount: 99 }, lastSuccessAt: laterAt,
  }));
  assert.deepEqual(confirmedDisplay(unconfirmed), confirmedDisplay(legacy));
  assert.equal(unconfirmed.cursor, undefined);
  assert.equal(runLog.runLogRequestVersion(unconfirmed), 1);

  const confirmed = applyRunUpdates(unconfirmed, v1({
    reset: true, epoch: 17, oldestSequence: 1, nextSequence: 1,
    records: [bodyRecord(1)], activity: { toolUseCount: 8 }, lastSuccessAt: laterAt,
  }));
  assert.equal(confirmed.recordVersion, 1);
  assert.deepEqual(texts(confirmed), ["step_complete plan"]);
  assert.deepEqual(confirmed.cursor, { epoch: 17, sequence: 1 });
  assert.equal(confirmed.activity?.toolUseCount, 8);
  assert.deepEqual(confirmed.lastSuccessAt, new Date(laterAt));
});

test("A1 切替待ちの位置なし v0 差分でも、他の項目より先に logsRemoved を採用する", () => {
  const base = unconfirmedRemoteWindow();
  const waiting = applyRunUpdates(base, legacyReset());
  const removed = applyRunUpdates(waiting, restoreRunUpdates({
    epoch: 11, logsRemoved: true, lines: [{ sequence: 6, text: "delta" }], activity: { toolUseCount: 99 },
  }));
  assert.equal(removed.logsRemoved, true);
  assert.deepEqual(removed.lines, []);
  assert.equal(removed.cursor, undefined);
  assert.equal(removed.recordVersion, base.recordVersion);
  assert.deepEqual(removed.activity, base.activity);
  assert.deepEqual(removed.lastSuccessAt, base.lastSuccessAt);
});

test("番号が飛んだ差分では活動と取得成功時刻を表示に反映しない", () => {
  const confirmedAt = new Date("2026-11-13T09:01:00Z");
  const base = applyRunUpdates(initialRunLogView("", false), v1({
    reset: true, oldestSequence: 1, nextSequence: 1, records: [bodyRecord(1)],
    activity: { latestTool: "Read", toolUseCount: 8, updatedAt: confirmedAt.toISOString() },
    lastSuccessAt: confirmedAt.toISOString(),
  }));
  const retry = applyRunUpdates(base, v1({
    oldestSequence: 1, nextSequence: 3, records: [bodyRecord(3)],
    activity: { latestTool: "Write", toolUseCount: 1 },
    lastSuccessAt: "2026-11-13T09:02:00Z",
  }));
  assert.deepEqual(base.lastSuccessAt, confirmedAt);
  assert.equal(base.activity?.toolUseCount, 8);

  assert.equal(retry.cursor, undefined);
  assert.deepEqual(retry.lines, base.lines);
  assert.equal(retry.lastSuccessAt, base.lastSuccessAt);
  assert.deepEqual(retry.activity, base.activity);
});

test("ブラウザー側の保証拒否では既知v1の空resetを確定しない", () => {
  const confirmedAt = "2026-11-13T09:01:00Z";
  const newerAt = "2026-11-13T09:02:00Z";
  const initial = initialRunLogView("", false);
  const confirmed = applyRunUpdates(initial, v1({
    reset: true, oldestSequence: 1, nextSequence: 1, records: [bodyRecord(1)], lastSuccessAt: confirmedAt,
  }));
  assert.deepEqual(texts(confirmed), ["step_complete plan"]);
  const empty = v1({ epoch: 8, reset: true, oldestSequence: 1, nextSequence: 0, lastSuccessAt: newerAt });
  const allowed = applyRunUpdates(confirmed, empty);
  assert.deepEqual(allowed.cursor, { epoch: 8, sequence: 0 });
  assert.deepEqual(allowed.lastSuccessAt, new Date(newerAt));

  const refused = applyRunUpdates(confirmed, degradeUnguaranteedUpdates(empty));
  assert.deepEqual(
    { adoptedEpoch: refused.cursor?.epoch === 8, lastSuccessAt: refused.lastSuccessAt, lines: refused.lines },
    { adoptedEpoch: false, lastSuccessAt: confirmed.lastSuccessAt, lines: confirmed.lines },
  );
});

test("ブラウザー側の保証拒否では未保証 v1 の historyOmitted を落とす", () => {
  const initial = initialRunLogView("", false);
  const confirmed = applyRunUpdates(initial, v1({
    epoch: 0, reset: true, oldestSequence: 1, nextSequence: 0, historyOmitted: false, records: [],
  }));
  assert.equal(confirmed.historyOmitted, false);

  const unguaranteed = v1({
    epoch: 8, reset: true, oldestSequence: 1, nextSequence: 0, historyOmitted: true, records: [],
  });
  const degraded = degradeUnguaranteedUpdates(unguaranteed);
  assert.equal(degraded.historyOmitted, undefined);

  const refused = applyRunUpdates(confirmed, degraded);
  assert.equal(refused.historyOmitted, false);
});
