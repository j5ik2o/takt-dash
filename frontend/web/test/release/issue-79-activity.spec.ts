// npm run build の後に NODE_ENV=production で明示実行する公開判定。
// Chrome の観測には e2e のインストール済み依存と Chrome を使う。
// 通常のコンポーネント試験には含めない。
import assert from "node:assert/strict";
import { mkdtemp, rm, writeFile } from "node:fs/promises";
import { get } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { JSDOM } from "jsdom";
import { BACKEND_ADDR_ENV } from "../../src/grpc/client.ts";
import { ACTIVITY_VIEWS_DB_ENV, ACTIVITY_VIEWS_ID_ENV } from "../../src/state/activity-views.ts";
import type { AnswerInquiryRequest } from "../../src/proto/taktdash.ts";
import { NOW } from "../support/fixtures.ts";
import { activityFixture, activityStateCases, LAST_ROW, profiles, ROW_COUNT } from "../support/issue-79-activity-fixtures.ts";
import { checkActivityInChrome, checkDocumentNavigation, checkProjectKeys } from "../support/issue-79-activity-browser.mjs";
import { activityDetailCounts, assertActivityRows, activityRows } from "../support/issue-79-activity-document.mjs";
import { startProductionWeb } from "../support/issue-79-production-web.mjs";
import { startTaktDashServer } from "../support/grpc-server.ts";

const LIMIT = 40_000;

// fetch の透過展開を避け、HTTP 本文のバイト列をストリームの終端まで読む。
const readHtml = (url: URL): Promise<Buffer> => new Promise((resolve, reject) => {
  const request = get(url, { headers: { "Accept-Encoding": "identity" } }, async (response) => {
    try {
      const chunks: Buffer[] = [];
      for await (const chunk of response) {
        chunks.push(chunk);
      }
      assert.equal(response.statusCode, 200);
      assert.match(response.headers["content-type"] ?? "", /^text\/html(?:;|$)/i);
      assert.equal(response.headers["content-encoding"] ?? "identity", "identity");
      resolve(Buffer.concat(chunks));
    } catch (error) {
      reject(error);
    }
  });
  request.setTimeout(15_000, () => request.destroy(new Error("HTML の取得がタイムアウトしました")));
  request.on("error", reject);
});

// HTML のストリームに分割された子を、React の ID 対応に従って戻す。
// Flight とインラインスクリプトは実行せず、SSR 本文だけで全行の内容を照合する。
const joinStreamedChildren = (document: Document): void => {
  for (const script of document.scripts) {
    for (const match of (script.textContent ?? "").matchAll(/\$RS\("(S:[^"]+)","(P:[^"]+)"\)/g)) {
      const detached = document.getElementById(match[1]!);
      const placeholder = document.getElementById(match[2]!);
      assert.ok(detached && placeholder, "遅延した HTML の挿入先を特定できる");
      placeholder.replaceWith(...detached.childNodes);
      detached.remove();
    }
  }
};

test("#79 公開判定は本番の初回HTMLと判断待ちへの導線を検査する", { timeout: 120_000 }, async (t) => {
  assert.equal(process.env.NODE_ENV, "production", "本番モードで実行する");
  const { state, inquiry, activity } = activityFixture("normal");
  assert.ok(inquiry.body.length > 1000 && activity.events[1]!.body.length > 1000);
  const calls: string[] = [];
  const behavior = {
    calls,
    overview: state,
    watch: [state],
    holdWatchOpen: true,
    activity,
    answerInquiry: { inquiryId: inquiry.inquiryId },
  };
  const backend = await startTaktDashServer(behavior);
  t.after(() => backend.shutdown());
  const directory = await mkdtemp(join(tmpdir(), "issue79-activity-"));
  t.after(() => rm(directory, { recursive: true, force: true }));
  const authorityPath = join(directory, "activity-authority.json");
  await writeFile(
    authorityPath,
    JSON.stringify({
      version: 1,
      dashboardId: "test-activity",
      publisherId: "test-boot",
      publisherPid: process.pid,
      generation: 1,
      status: "active",
      scope: "default",
    }),
    { encoding: "utf8", mode: 0o600 },
  );
  const envOverrides: Record<string, string | undefined> = {
    [BACKEND_ADDR_ENV]: backend.address,
    [ACTIVITY_VIEWS_DB_ENV]: join(directory, "activity-views.sqlite"),
    [ACTIVITY_VIEWS_ID_ENV]: undefined,
    TAKTDASH_ACTIVITY_AUTHORITY_PATH: authorityPath,
    TAKTDASH_DASHBOARD_ID: "test-activity",
  };
  for (const [name, value] of Object.entries(envOverrides)) {
    const previous = process.env[name];
    if (value === undefined) delete process.env[name];
    else process.env[name] = value;
    t.after(() => {
      if (previous === undefined) delete process.env[name];
      else process.env[name] = previous;
    });
  }

  const { origin, close } = await startProductionWeb();
  t.after(close);
  t.mock.timers.enable({ apis: ["Date"], now: NOW });

  for (const profile of profiles) {
    await t.test(profile, async (profileTest) => {
      const fixture = activityFixture(profile);
      behavior.overview = fixture.state;
      behavior.watch = [fixture.state];
      behavior.activity = fixture.activity;
      const raw = await readHtml(new URL("/activity", origin));
      const html = raw.toString("utf8");
      const dom = new JSDOM(html, { includeNodeLocations: true });
      profileTest.after(() => dom.window.close());
      const document = dom.window.document;
      assert.ok(document.querySelector('section[aria-label="出来事の一覧"]'));
      const rows = [...document.querySelectorAll("li.ev")];
      const rowHtmlBytes = rows.reduce((bytes, row) => {
        const location = dom.nodeLocation(row);
        assert.ok(location);
        return bytes + Buffer.byteLength(html.slice(location.startOffset, location.endOffset));
      }, 0);
      profileTest.diagnostic(JSON.stringify({ profile, rows: rows.length, htmlBytes: raw.length, rowHtmlBytes }));

      await profileTest.test("初回のSSRは全100件の時刻・日付・元件数・種類・要約を保つ", () => {
        assert.equal(rows.length, ROW_COUNT);
        joinStreamedChildren(document);
        const assembled = [...document.querySelectorAll("ul.events > li.ev")];
        const fields = activityRows(assembled);
        assertActivityRows(fields, fixture.expected);
        if (profile === "normal" || profile === "repeated-96") {
          assert.ok(fields.at(-1)?.summary.endsWith(LAST_ROW));
        }
        const dayFormat = new Intl.DateTimeFormat("ja-JP", { month: "long", day: "numeric", timeZone: "Asia/Tokyo" });
        const expectedDays = new Map<string, number>();
        for (const { at } of fixture.expected) {
          const label = dayFormat.format(at) + (dayFormat.format(at) === dayFormat.format(NOW) ? "（今日）" : "");
          expectedDays.set(label, (expectedDays.get(label) ?? 0) + 1);
        }
        const headings = [...document.querySelectorAll(".events-day .day-head")].map((node) => node.textContent);
        const counts = [...document.querySelectorAll(".events-day .day-count")]
          .map((node) => Number((node.textContent ?? "").match(/表示\s*(\d+)\s*件/)?.[1]));
        assert.deepEqual(headings, [...expectedDays.keys()]);
        assert.deepEqual(counts, [...expectedDays.values()]);
        if (profile === "escaped") {
          assert.match(html, /&lt;002&gt; &amp; (?:&quot;|")甲(?:&quot;|")/);
        }
      });

      await profileTest.test("初回の全HTMLは圧縮前40,000バイト以下、本文の両印は0", () => {
        assert.deepEqual(
          { withinLimit: raw.length <= LIMIT, markers: activityDetailCounts(html) },
          { withinLimit: true, markers: { question: 0, goal: 0 } },
          `受信した全HTMLが ${raw.length} バイト`,
        );
      });

      await checkActivityInChrome(profileTest, origin, fixture, calls, profile === "normal" ? () => {
        behavior.activity = activityStateCases();
      } : undefined);
    });
  }

  await t.test("正式名の旧URLと同名・空サーバーの既存対照", async () => {
    // 固定5入力とは別に、同名が異なるサーバーにあるケースを組む。
    const alternate = activityFixture("normal");
    const same = "合成 <同名>";
    for (const index of [0, 1]) {
      alternate.activity.events[index]!.project = same;
    }
    Object.assign(alternate.activity.events[2]!, { project: "合成所属甲", runSlug: "synthetic-same-slug" });
    Object.assign(alternate.activity.events[3]!, { project: "合成所属乙", runSlug: "synthetic-same-slug" });
    alternate.activity.events[4]!.serverId = "";
    behavior.activity = alternate.activity;
    const old = new URL("/activity", origin);
    old.searchParams.set("project", same);
    old.searchParams.set("server", "down");
    const oldDoc = new JSDOM((await readHtml(old)).toString("utf8"));
    t.after(() => oldDoc.window.close());
    assertActivityRows(activityRows([...oldDoc.window.document.querySelectorAll("ul.events > li.ev")]), [alternate.expected[1]!]);
    const empty = new URL("/activity?server=", origin);
    const emptyDoc = new JSDOM((await readHtml(empty)).toString("utf8"));
    t.after(() => emptyDoc.window.close());
    assertActivityRows(activityRows([...emptyDoc.window.document.querySelectorAll("ul.events > li.ev")]), [alternate.expected[4]!]);
    const owned = new URL("/activity", origin);
    owned.searchParams.set("project", "合成所属乙");
    const ownedDoc = new JSDOM((await readHtml(owned)).toString("utf8"));
    t.after(() => ownedDoc.window.close());
    assertActivityRows(activityRows([...ownedDoc.window.document.querySelectorAll("ul.events > li.ev")]), [alternate.expected[3]!]);
    assert.equal(ownedDoc.window.document.querySelectorAll('ul.events a[href^="/runs/"]').length, 0);
  });
  await t.test("旧URLと安定キーを併用し、同名と正規化で似た別名を扱える", async () => {
    const alternate = activityFixture("normal");
    const names = ["合成 <同名>", "合成 <同名>", "é", "e\u0301"];
    for (const [index, name] of names.entries()) {
      alternate.activity.events[index]!.project = name;
      alternate.expected[index]!.project = name;
    }
    behavior.activity = alternate.activity;
    await checkProjectKeys(origin, alternate, () => {
      alternate.activity.events[3]!.occurredAt = new Date(NOW.getTime() + 3_600_000);
    });
  });

  behavior.overview = state;
  behavior.watch = [state];
  behavior.activity = activity;
  await t.test("通常画面から /activity へは文書GETで進む", () => checkDocumentNavigation(origin));
  await t.test("一覧から元の合成質問にたどり着き、既存の回答先と絞り込みを保つ", async () => {
    const filteredUrl = new URL("/activity?kind=inquiry", origin);
    const filtered = new JSDOM((await readHtml(filteredUrl)).toString("utf8"));
    t.after(() => filtered.window.close());
    const filteredDocument = filtered.window.document;
    const link = filteredDocument.querySelector('ul.events .ev a[href="/decisions"]');
    assert.equal(link?.textContent, "判断待ち一覧を見る");
    const badge = filteredDocument.querySelector('.nav a[href="/decisions"]')?.parentElement?.querySelector(".badge");
    assert.equal(badge?.textContent, "1件");
    const decisions = new JSDOM((await readHtml(new URL(link!.getAttribute("href")!, filteredUrl))).toString("utf8"));
    t.after(() => decisions.window.close());
    const question = decisions.window.document.querySelector(".tray-item");
    assert.equal(question?.querySelector(".desc")?.textContent, inquiry.body);
    const answer = question?.querySelector<HTMLButtonElement>("button");
    assert.equal(answer?.textContent, "今週");
    assert.equal(answer?.disabled, false);

    const answerResponse = await fetch(new URL("/api/decisions/answer", origin), {
      method: "POST",
      headers: { "Content-Type": "application/json", Origin: origin },
      body: JSON.stringify({
        serverId: inquiry.serverId, project: inquiry.project, goalId: inquiry.goalId,
        inquiryId: inquiry.inquiryId, text: "今週",
      }),
    });
    assert.equal(answerResponse.status, 200);
    assert.equal((await answerResponse.json()).ok, true);
    assert.deepEqual(backend.requests.map((call) => call.method), ["answerInquiry"]);
    const sent = backend.requests[0]!.request as AnswerInquiryRequest;
    assert.equal(sent.serverId, inquiry.serverId);
    assert.equal(sent.project, inquiry.project);
    assert.equal(sent.goalId, inquiry.goalId);
    assert.equal(sent.inquiryId, inquiry.inquiryId);
    assert.equal(sent.text, "今週");

    const back = new JSDOM((await readHtml(filteredUrl)).toString("utf8"));
    t.after(() => back.window.close());
    assert.equal(back.window.document.querySelector<HTMLInputElement>('input[name="kind"][value="inquiry"]')?.checked, true);
    assert.equal(back.window.document.querySelectorAll("ul.events > li.ev").length, 1);
  });
});
