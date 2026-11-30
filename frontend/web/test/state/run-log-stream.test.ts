// run 詳細のログの追記分を画面の状態へ適用する契約。
//
// 初期表示は RSC が GetRunDetail から得た log_tail の行です。ポーリングで届いた追記分は、
// reset なら行を置き換え、そうでなければ末尾へ足す。保持する行は上限で止め、古い行から捨てる。
// 続きの位置（世代と最後の通し番号）と活動の印は、届いた応答の値へ差し替える。
import test from "node:test";
import assert from "node:assert/strict";
import type { RunLogView, RunUpdates } from "../../src/state/run-log-stream.ts";
import * as runLog from "../../src/state/run-log-stream.ts";

const {
  MAX_RUN_LOG_LINES,
  applyRunUpdates,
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

function windowRecord(sequence: number, source: "body" | "session", content = "") {
  const record = {
    sequence, source, filename: source === "body" ? "run.jsonl" : "session.jsonl",
    kind: source === "body" ? "step_complete" : "provider_event", step: "plan",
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
