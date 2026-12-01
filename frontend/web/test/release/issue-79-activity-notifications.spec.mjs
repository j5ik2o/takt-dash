// 本番ビルドに対し、アクティビティ専用の通知経路だけを検査する。
import assert from "node:assert/strict";
import { mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { BACKEND_ADDR_ENV } from "../../src/grpc/client.ts";
import { DashboardState } from "../../src/proto/taktdash.ts";
import { ACTIVITY_VIEWS_DB_ENV, ACTIVITY_VIEWS_ID_ENV } from "../../src/state/activity-views.ts";
import { requireE2e, visibleRows } from "../support/issue-79-activity-browser.mjs";
import { activityFixture, QUESTION_TAIL } from "../support/issue-79-activity-fixtures.ts";
import { startProductionWeb } from "../support/issue-79-production-web.mjs";
import { startTaktDashServer } from "../support/grpc-server.ts";

const changesPath = "/api/activity/changes/v1";
const statePath = "/api/state";
const notification = { v: 1, type: "activity-changed" };
const timeout = 4_000;
const observationWindow = 500;
const updatedSummary = "通知後の合成質問ですか？";
const outsideSummary = "条件外の合成質問ですか？";
const frame = (value) => `data: ${JSON.stringify(value)}\n\n`;
const pathOf = (url) => new URL(url).pathname;
const listingGet = (request) => pathOf(request.url()) === "/activity" && request.method() === "GET";

async function readNotification(url) {
  const response = await fetch(url, {
    headers: { Accept: "text/event-stream" },
    redirect: "manual",
    signal: AbortSignal.timeout(timeout),
  });
  try {
    assert.equal(response.status, 200, "専用URLはリダイレクトなしで購読を受ける");
    assert.match(response.headers.get("content-type") ?? "", /^text\/event-stream(?:;|$)/i);
    const decoder = new TextDecoder();
    let body = "";
    for await (const chunk of response.body) {
      body += decoder.decode(chunk, { stream: true });
      assert.ok(!body.includes(QUESTION_TAIL), "専用SSEはWatchStateの質問本文を送らない");
      for (const message of body.split(/\r?\n\r?\n/).slice(0, -1)) {
        const data = message.split(/\r?\n/).filter((line) => line.startsWith("data:"));
        if (data.length > 0) return JSON.parse(data.map((line) => line.slice(5).trimStart()).join("\n"));
      }
    }
    assert.fail("終端までに専用通知のフレームがない");
  } finally {
    await response.body?.cancel();
  }
}

async function openBrowser(t) {
  const { chromium } = requireE2e("@playwright/test");
  const browser = await chromium.launch({ channel: "chrome", headless: true });
  t.after(() => browser.close());
  return browser.newPage();
}

test("#79 アクティビティの専用通知と旧BFFでの縮退", { timeout: 50_000 }, async (t) => {
  assert.equal(process.env.NODE_ENV, "production");
  const fixture = activityFixture("normal");
  const first = fixture.activity.events[0];
  const behavior = { overview: fixture.state, activity: fixture.activity, watch: [fixture.state] };
  const backend = await startTaktDashServer(behavior);
  t.after(() => backend.shutdown());

  const directory = await mkdtemp(join(tmpdir(), "issue79-notifications-"));
  t.after(() => rm(directory, { recursive: true }));
  const authorityPath = join(directory, "activity-authority.json");
  await writeFile(
    authorityPath,
    JSON.stringify({
      version: 1,
      dashboardId: "test-notifications",
      publisherId: "test-boot",
      publisherPid: process.pid,
      generation: 1,
      status: "active",
      scope: "default",
    }),
    { encoding: "utf8", mode: 0o600 },
  );
  const environment = {
    [BACKEND_ADDR_ENV]: backend.address,
    [ACTIVITY_VIEWS_DB_ENV]: join(directory, "activity-views.sqlite"),
    [ACTIVITY_VIEWS_ID_ENV]: undefined,
    TAKTDASH_ACTIVITY_AUTHORITY_PATH: authorityPath,
    TAKTDASH_DASHBOARD_ID: "test-notifications",
  };
  for (const [name, value] of Object.entries(environment)) {
    const previous = process.env[name];
    if (value === undefined) delete process.env[name];
    else process.env[name] = value;
    t.after(() => {
      if (previous === undefined) delete process.env[name];
      else process.env[name] = previous;
    });
  }

  // 送信契約の対照は実ルートに届く。受信側の対照ではこの口だけを試験用の応答に替える。
  let respondToChanges;
  const { origin, close } = await startProductionWeb((request, response) => {
    if (!respondToChanges || new URL(request.url, "http://in-process").pathname !== changesPath) return false;
    respondToChanges(response);
    return true;
  });
  t.after(close);

  const listing = new URL("/activity", origin);
  listing.search = new URLSearchParams({ kind: "inquiry", server: first.serverId, project: first.project }).toString();
  const initialSummary = fixture.expected[0].summary;
  const reset = () => { behavior.activity = fixture.activity; };
  const update = () => {
    behavior.activity = {
      ...fixture.activity,
      events: [
        { ...first, body: updatedSummary },
        { ...first, serverId: fixture.state.servers[1].serverId, body: outsideSummary },
        ...fixture.activity.events.slice(1),
      ],
    };
  };
  const { expect } = requireE2e("@playwright/test");
  const checkRows = async (page, summary) => {
    await expect(page).toHaveURL(listing.href);
    await expect(visibleRows(page)).toHaveCount(1);
    await expect(visibleRows(page).first()).toContainText(summary);
  };
  const legacyResponse = (response) => response.writeHead(404, { "Content-Type": "text/plain" }).end();

  await t.test("専用URLは元の状態を送らず、固定フレームを返す", async () => {
    assert.ok(fixture.state.pendingDecisions[0].body.includes(QUESTION_TAIL));
    const before = backend.watchRequests.length;
    assert.deepEqual(await readNotification(new URL(changesPath, origin)), notification);
    assert.equal(backend.watchRequests.length, before + 1, "実BFFが合成WatchStateを購読した");
  });

  await t.test("正常対照：通知が使えなくても明示GETで今の条件の行を更新する", async (st) => {
    respondToChanges = legacyResponse;
    reset();
    const page = await openBrowser(st);
    await page.goto(listing.href);
    await checkRows(page, initialSummary);
    update();
    await page.reload();
    await checkRows(page, updatedSummary);
  });

  await t.test("旧BFFの404で通常状態へ接続せず、表示済みの行を保つ", async (st) => {
    respondToChanges = legacyResponse;
    reset();
    const page = await openBrowser(st);
    const requests = [];
    const before = backend.watchRequests.length;
    page.on("request", (request) => requests.push(pathOf(request.url())));
    const [response] = await Promise.all([
      page.waitForResponse((candidate) => pathOf(candidate.url()) === changesPath, { timeout }),
      page.goto(listing.href),
    ]);
    assert.equal(response.status(), 404);
    assert.equal((await response.body()).byteLength, 0, "旧BFFは状態フレームを返さない");
    update();
    await assert.rejects(page.waitForRequest((request) => pathOf(request.url()) === statePath || listingGet(request), {
      timeout: observationWindow,
    }), { name: "TimeoutError" });
    await checkRows(page, initialSummary);
    assert.equal(requests.filter((path) => path === "/activity").length, 1, "404を理由に一覧を取り直さない");
    assert.ok(!requests.includes(statePath), "404を受けても通常状態のURLへ切り替えない");
    assert.equal(backend.watchRequests.length, before, "旧BFFでWatchStateは開始されない");
  });

  await t.test("状態JSON・型違い・余分なフィールドを無視し、通知だけが現在URLを更新する", async (st) => {
    reset();
    const streams = new Set();
    respondToChanges = (response) => {
      response.writeHead(200, { "Content-Type": "text/event-stream", "Cache-Control": "no-store" });
      response.flushHeaders();
      streams.add(response);
      response.once("close", () => streams.delete(response));
    };
    const page = await openBrowser(st);
    await page.addInitScript((pathname) => {
      // 実ブラウザーがフレームを受信したことだけを数える。受理の判断は製品に任せる。
      window.__issue79Frames = 0;
      window.EventSource = class extends window.EventSource {
        constructor(url, options) {
          super(url, options);
          if (new URL(url, location.href).pathname === pathname) {
            this.addEventListener("message", () => { window.__issue79Frames++; });
          }
        }
      };
    }, changesPath);
    const requests = [];
    page.on("request", (request) => { if (listingGet(request)) requests.push(request.url()); });
    await page.goto(listing.href);
    await checkRows(page, initialSummary);
    await expect.poll(() => streams.size, { timeout, message: "活動画面が専用SSEへ接続する" }).toBe(1);
    const [stream] = streams;

    update();
    const rejected = [
      DashboardState.toJSON(fixture.state),
      { ...notification, v: 2 },
      { ...notification, type: "state" },
      { v: 1 },
      { ...notification, body: QUESTION_TAIL },
    ];
    for (const message of rejected) stream.write(frame(message));
    await page.waitForFunction((count) => window.__issue79Frames === count, rejected.length, { timeout });
    await assert.rejects(page.waitForRequest(listingGet, { timeout: observationWindow }), { name: "TimeoutError" });
    assert.deepEqual(requests, [listing.href], "不正フレームの受信で一覧を取り直さない");
    await checkRows(page, initialSummary);

    const refreshed = page.waitForRequest(listingGet, { timeout });
    stream.write(frame(notification));
    assert.equal((await refreshed).url(), listing.href, "有効な通知は現在URLの条件で取り直す");
    await checkRows(page, updatedSummary);
    assert.deepEqual(requests, [listing.href, listing.href]);
  });

  await t.test("専用通知で行が更新されても未適用の種類チェックとフォーカスを保つ", async (st) => {
    respondToChanges = undefined;
    behavior.holdWatchOpen = true;
    reset();
    const page = await openBrowser(st);
    const releaseRefresh = Promise.withResolvers();
    let initialGetStarted = false;
    let refreshUrl;
    // 実SSEが起こしたGETを、未適用の選択を作るまで待たせる。
    await page.route((url) => url.pathname === listing.pathname, async (route) => {
      const request = route.request();
      if (listingGet(request)) {
        if (initialGetStarted) {
          refreshUrl = request.url();
          await releaseRefresh.promise;
        }
        initialGetStarted = true;
      }
      await route.continue();
    });

    try {
      const [stream] = await Promise.all([
        page.waitForResponse((response) => pathOf(response.url()) === changesPath
          && response.request().resourceType() === "eventsource", { timeout }),
        page.goto(listing.href),
      ]);
      assert.equal(stream.status(), 200);
      assert.match(stream.headers()["content-type"], /^text\/event-stream(?:;|$)/i);
      await checkRows(page, initialSummary);
      const applied = page.locator('input[name="kind"][value="inquiry"]');
      const draft = page.locator('input[name="kind"][value="run_started"]');
      await expect(applied).toBeChecked();
      await expect(draft).not.toBeChecked();
      await draft.check();
      await draft.focus();
      await expect(draft).toBeChecked();
      await expect(draft).toBeFocused();

      update();
      await expect.poll(() => refreshUrl, { timeout, message: "専用通知が現在のURLを取り直す" }).toBe(listing.href);
      releaseRefresh.resolve();
      await checkRows(page, updatedSummary);
      await expect(applied).toBeChecked();
      const selection = await draft.evaluate((input) => ({
        checked: input.checked,
        focused: document.activeElement === input,
      }));
      assert.deepEqual(selection, { checked: true, focused: true }, "未適用の種類チェックとフォーカスを保持する");
    } finally {
      releaseRefresh.resolve();
    }
  });
});
