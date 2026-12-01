import test, { mock } from "node:test";
import assert from "node:assert/strict";
import { Writable } from "node:stream";
import { createElement } from "react";
import { renderToPipeableStream } from "react-dom/server";
import { JSDOM } from "jsdom";
import ActivityPage from "../../app/activity/page.tsx";
import { BACKEND_ADDR_ENV, closeBackendClient } from "../../src/grpc/client.ts";
import { ActivityKind, type ActivityEvent, type GetActivityResponse } from "../../src/proto/taktdash.ts";
import { createActivityResponse, createDashboardState } from "../support/fixtures.ts";
import { startTaktDashServer } from "../support/grpc-server.ts";

const NOW = new Date("2026-11-13T16:15:00Z");
const INQUIRY = ActivityKind.ACTIVITY_KIND_INQUIRY;
const STARTED = ActivityKind.ACTIVITY_KIND_RUN_STARTED;
const LOST = ActivityKind.ACTIVITY_KIND_CONNECTION_LOST;
const RESTORED = ActivityKind.ACTIVITY_KIND_CONNECTION_RESTORED;

const event = (body: string, overrides: Partial<ActivityEvent> = {}): ActivityEvent => ({
  body,
  occurredAt: NOW,
  kind: INQUIRY,
  project: "p1",
  serverId: "s1",
  ...overrides,
});

// 全体集計は一覧に含まれない履歴まで数えた値を返す。
const response = (events: ActivityEvent[]): GetActivityResponse => ({
  ...createActivityResponse(),
  events,
  dailySummaries: [{ date: "2026-11-14", total: 187, attention: 23 }],
  todayCountsByServer: [{ serverId: "s1", count: 158 }],
});

const renderActivity = async (url: string, events?: ActivityEvent[]): Promise<Document> => {
  const params = new URL(url, "http://127.0.0.1").searchParams;
  // Next のページ境界と同じ形で、繰り返し・空文字・キーなしを区別する。
  const searchParams = Object.fromEntries([...new Set(params.keys())].map((key) => {
    const values = params.getAll(key);
    return [key, values.length === 1 ? values[0] : values];
  }));
  const props = {
    searchParams: Promise.resolve(searchParams),
    ...(events === undefined ? {} : { state: createDashboardState(), response: response(events), now: NOW }),
  };
  const html = await new Promise<string>((resolve, reject) => {
    const chunks: Buffer[] = [];
    const stream = renderToPipeableStream(createElement(ActivityPage, props), {
      onAllReady() {
        stream.pipe(new Writable({
          write(chunk: Buffer, _encoding, done) {
            chunks.push(chunk);
            done();
          },
          final(done) {
            resolve(Buffer.concat(chunks).toString("utf8"));
            done();
          },
        }));
      },
      onError: reject,
    });
  });
  return new JSDOM(html).window.document;
};

const compact = (element: Element | null): string => (element?.textContent ?? "").replace(/\s/g, "");
const rows = (parent: ParentNode): Element[] => [...parent.querySelectorAll("ul.events > li.ev")];
const messages = (parent: ParentNode): string[] =>
  rows(parent).map((row) => compact(row.children.item(2)).replace(/^p[123]：/, ""));
const days = (document: Document): Element[] => [...document.querySelectorAll(".events-day")];
const checks = (document: Document, name: string): HTMLInputElement[] =>
  [...document.querySelectorAll<HTMLInputElement>(`input[type=checkbox][name=${name}]`)];
const selected = (document: Document, name: string): string[] =>
  checks(document, name).filter((input) => input.checked).map((input) => input.value);

test("#79 受信100件を時刻降順に並べ、同時刻の応答順と JST の日付境界を保つ", async () => {
  const today = new Date("2026-11-13T15:00:00Z");
  const yesterday = new Date("2026-11-13T14:59:00Z");
  const older = Array.from({ length: 98 }, (_, index) =>
    event(`前日${index}。`, { occurredAt: yesterday }));
  const document = await renderActivity("/activity", [
    ...older.slice(0, 49),
    event("同時刻の先。", { occurredAt: today }),
    ...older.slice(49),
    event("同時刻の後。", { occurredAt: today }),
  ]);

  assert.deepEqual(messages(document), ["同時刻の先。", "同時刻の後。", ...older.map(({ body }) => body)]);
  assert.deepEqual(days(document).map((day) => rows(day).length), [2, 98]);
  assert.match(compact(days(document)[0]!.querySelector("h2.day-head")), /11月14日（今日）/);
  assert.match(compact(days(document)[1]!.querySelector("h2.day-head")), /11月13日/);
  assert.match(compact(days(document)[0]!), /表示2件/);
  assert.match(compact(days(document)[1]!), /表示98件/);
  assert.match(compact(document.body), /最新の取得100件のうち100件を表示/);
});

test("#79 日またぎの接続集約は最新の構成日で数え、復帰を絞っても前後の切断行をつなげない", async () => {
  const events = [
    event("新しい切断。", { kind: LOST, occurredAt: new Date("2026-11-13T15:01:00Z") }),
    event("日をまたぐ切断。", { kind: LOST, occurredAt: new Date("2026-11-13T14:59:00Z") }),
    event("中間の復帰。", { kind: RESTORED, occurredAt: new Date("2026-11-13T14:58:00Z") }),
    event("古い切断。", { kind: LOST, occurredAt: new Date("2026-11-13T14:57:00Z") }),
  ];
  const full = await renderActivity("/activity", events);
  assert.deepEqual(messages(full), ["新しい切断。", "中間の復帰。", "古い切断。"]);
  assert.equal(compact(rows(full)[0]!.querySelector("time")), "11-1323:59〜00:01");

  const filtered = await renderActivity("/activity?kind=connection_lost", events);
  assert.deepEqual(messages(filtered), ["新しい切断。", "古い切断。"]);
  assert.match(compact(days(full)[0]!), /表示2件/);
  assert.match(compact(days(full)[1]!), /表示2件/);
  assert.match(compact(days(filtered)[0]!), /表示2件/);
  assert.match(compact(days(filtered)[1]!), /表示1件/);
  assert.match(compact(filtered.body), /最新の取得4件のうち3件を表示/);
});

const filterEvents = [
  event("P1の問い合わせ。"),
  event("P1のrun。", { kind: STARTED }),
  event("P2の問い合わせ。", { project: "p2" }),
  event("別種別。", { kind: ActivityKind.ACTIVITY_KIND_TASK_COMPLETED, project: "p2" }),
  event("別プロジェクト。", { kind: STARTED, project: "p3" }),
  event("別サーバーの前日。", { serverId: "s2", occurredAt: new Date("2026-11-13T14:59:00Z") }),
];

test("#79 GET の複数条件は欄内 OR・欄間 AND で適用し、全体集計と候補を保つ", async () => {
  const full = await renderActivity("/activity", filterEvents);
  const filtered = await renderActivity(
    "/activity?kind=inquiry&kind=run_started&kind=inquiry&project=p1&project=p2&server=s1&unused=ignored",
    filterEvents,
  );
  assert.deepEqual(messages(filtered), ["P1の問い合わせ。", "P1のrun。", "P2の問い合わせ。"]);
  assert.equal(days(filtered).length, 1, "一致する行がない日は見出しも消える");
  assert.match(compact(days(filtered)[0]!), /表示3件/);
  assert.match(compact(filtered.body), /最新の取得6件のうち3件を表示/);
  for (const [name, values] of [["kind", ["inquiry", "run_started"]], ["project", ["p1", "p2"]], ["server", ["s1"]]] as const) {
    assert.deepEqual(selected(filtered, name).sort(), [...values].sort());
  }
  assert.deepEqual(checks(filtered, "project").map(({ value }) => value).sort(), ["p1", "p2", "p3"]);
  assert.deepEqual(checks(filtered, "server").map(({ value }) => value).sort(), ["s1", "s2"]);
  for (const [heading, count] of [["h-daily", "187件"], ["h-today", "158件"]]) {
    const selector = `section[aria-labelledby=${heading}]`;
    const before = compact(full.querySelector(selector));
    assert.ok(before.includes(count));
    assert.equal(compact(filtered.querySelector(selector)), before);
  }
  assert.match(compact(filtered.body), /全体の集計/);
});

test("#79 サーバー未指定なら同じプロジェクト・種類の行は別サーバーからも表示する", async () => {
  const events = [
    event("S1の問い合わせ。", { serverId: "s1", project: "p1" }),
    event("S2の問い合わせ。", { serverId: "s2", project: "p1" }),
    event("S2の別プロジェクト。", { serverId: "s2", project: "p2" }),
    event("S2の別種別。", { serverId: "s2", project: "p1", kind: STARTED }),
  ];
  const query = "/activity?project=p1&kind=inquiry";
  const allServers = await renderActivity(query, events);
  assert.deepEqual(messages(allServers), ["S1の問い合わせ。", "S2の問い合わせ。"]);
  assert.deepEqual(selected(allServers, "server"), []);

  const onlyS2 = await renderActivity(query + "&server=s2", events);
  assert.deepEqual(messages(onlyS2), ["S2の問い合わせ。"]);
  assert.deepEqual(selected(onlyS2, "server"), ["s2"]);
});

test("#79 選択済み候補が取得範囲から消えても、0件と選択を残して解除できる", async () => {
  const filtered = await renderActivity("/activity?project=gone", filterEvents);
  assert.deepEqual(messages(filtered), []);
  assert.match(compact(filtered.body), /条件に合う出来事はありません/);
  assert.deepEqual(selected(filtered, "project"), ["gone"]);
  assert.match(compact(filtered.body), /すべて解除/);
});

test("#79 その他は未知の列挙値をまとめ、不正なクエリ値をその他として扱わない", async () => {
  const events = [
    event("未知その一。", { kind: 901 as ActivityKind }),
    event("未知その二。", { kind: 902 as ActivityKind }),
    event("既知。"),
  ];
  const full = await renderActivity("/activity", events);
  assert.deepEqual(rows(full).map((row) => compact(row.children.item(1))), ["その他", "その他", "問い合わせ"]);
  const other = await renderActivity("/activity?kind=other", events);
  assert.deepEqual(messages(other), ["未知その一。", "未知その二。"]);
  assert.deepEqual(selected(other, "kind"), ["other"]);
  const invalid = await renderActivity("/activity?kind=unknown", events);
  assert.deepEqual(messages(invalid), []);
  assert.ok(!selected(invalid, "kind").includes("other"));
});

test("#79 server キーなし、明示した空サーバー、空サーバーと s1 の OR を区別する", async () => {
  const events = [
    event("起動。", { kind: ActivityKind.ACTIVITY_KIND_BACKEND_STARTED, serverId: "", project: undefined }),
    event("S1。"),
    event("S2。", { serverId: "s2" }),
  ];
  const full = await renderActivity("/activity", events);
  assert.deepEqual(messages(full), ["起動。", "S1。", "S2。"]);
  assert.equal(compact(rows(full)[0]!.lastElementChild), "taktDash");
  assert.deepEqual(selected(full, "server"), []);
  const empty = await renderActivity("/activity?server=", events);
  assert.deepEqual(messages(empty), ["起動。"]);
  assert.deepEqual(selected(empty, "server"), [""]);
  const both = await renderActivity("/activity?server=&server=s1", events);
  assert.deepEqual(messages(both), ["起動。", "S1。"]);
  assert.deepEqual(selected(both, "server").sort(), ["", "s1"]);
});

test("#79 日時欠落は epoch とその1秒前より後ろに置き、欠落同士の応答順を保つ", async () => {
  const document = await renderActivity("/activity", [
    event("日時欠落の先。", { occurredAt: undefined }),
    event("epoch。", { occurredAt: new Date(0) }),
    event("epochの1秒前。", { occurredAt: new Date(-1000) }),
    event("日時欠落の後。", { occurredAt: undefined }),
  ]);
  assert.deepEqual(days(document).map(messages), [
    ["epoch。", "epochの1秒前。"], ["日時欠落の先。", "日時欠落の後。"],
  ]);
  assert.match(compact(days(document)[0]!.querySelector("h2.day-head")), /1970年1月1日/);
  assert.match(compact(days(document)[1]!.querySelector("h2.day-head")), /日付不明/);
  assert.deepEqual(rows(document).map((row) => compact(row.querySelector("time"))), ["09:00", "08:59", "—", "—"]);
});

test("#79 次の GET で切断を通知し、未加工の控えを今回の条件で絞り直して復帰時に更新する", async () => {
  const addressBefore = process.env[BACKEND_ADDR_ENV];
  const first = await startTaktDashServer({
    overview: createDashboardState(),
    activity: response([
      event("P1の問い合わせ。", { project: "p1" }),
      event("P2の問い合わせ。", { project: "p2" }),
      event("P2のrun。", { project: "p2", kind: STARTED }),
      event("P3の問い合わせ。", { project: "p3", serverId: "s2" }),
    ]),
  });
  const renderAt = async (address: string, url: string): Promise<Document> => {
    await closeBackendClient();
    process.env[BACKEND_ADDR_ENV] = address;
    return renderActivity(url);
  };
  const p1 = "/activity?project=p1&kind=inquiry";
  const p2 = "/activity?project=p2&kind=inquiry";
  const alert = (document: Document): Element | null => document.querySelector("[role=alert]");
  const lastRead = (document: Document): string => compact(document.querySelector("main header"));
  const reloadedAt = new Date("2026-11-13T20:46:00Z");
  mock.timers.enable({ apis: ["Date"], now: NOW });
  try {
    const before = await renderAt(first.address, p1);
    await first.shutdown();
    mock.timers.setTime(reloadedAt.getTime());
    const disconnected = await renderAt(first.address, p1);
    const changed = await renderAt(first.address, p2);

    const recovered = await startTaktDashServer({
      overview: createDashboardState(),
      activity: response([event("復帰後のP2。", { project: "p2" }), event("復帰後のP1。")]),
    });
    let after: Document;
    try {
      after = await renderAt(recovered.address, p2);
    } finally {
      await recovered.shutdown();
    }

    assert.equal(alert(before), null);
    for (const current of [disconnected, changed]) {
      const banner = alert(current);
      const heading = current.querySelector("h1");
      assert.ok(banner && heading);
      assert.ok(banner.compareDocumentPosition(heading) & current.defaultView!.Node.DOCUMENT_POSITION_FOLLOWING);
      assert.match(compact(banner), /backendに接続できません/);
      assert.match(lastRead(current), /最終更新は01:15/);
    }
    assert.equal(alert(after), null);
    assert.match(lastRead(after), /最終更新は05:46/);
    assert.deepEqual(messages(changed), ["P2の問い合わせ。"], "切断中に条件を変えても未加工の控えから絞れる");
    assert.deepEqual(messages(before), ["P1の問い合わせ。"]);
    assert.deepEqual(messages(disconnected), ["P1の問い合わせ。"]);
    assert.deepEqual(messages(after), ["復帰後のP2。"]);
    assert.deepEqual(selected(disconnected, "project"), ["p1"]);
    assert.deepEqual(selected(changed, "project"), ["p2"]);
    assert.deepEqual(selected(after, "project"), ["p2"]);
    assert.deepEqual(selected(after, "kind"), ["inquiry"]);
  } finally {
    await closeBackendClient();
    await first.shutdown();
    mock.timers.reset();
    if (addressBefore === undefined) {
      delete process.env[BACKEND_ADDR_ENV];
    } else {
      process.env[BACKEND_ADDR_ENV] = addressBefore;
    }
  }
});
