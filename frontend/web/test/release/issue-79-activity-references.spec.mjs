// 本番ビルドに対する参照の公開判定。
// 既定の隔離起動補助は専用SQLiteと実BFFを使う。閲覧範囲の試験接続は
// ISSUE79_TEST_ADAPTER で指定できる。
// initialize({directory}) は専用SQLiteの {path, id?} を返す。
// start({database, backendAddress, now, maxRecords?, dashboard?, scope?}) は独立したBFFを
// 起動し、{origin, pid, close, setClock, setFault, setScope} を返す。時刻はUTCのepoch ms。
// maxRecords は四種の論理記録の件数上限。setFault("read"|"commit"|null) は
// 対象DB操作に障害を注入し、setScope は合成閲覧範囲を切り替える。
// 配備・時計・障害の試験接続面だけを指定し、製品のSQLite方式や閲覧範囲の情報源は指定しない。
import assert from "node:assert/strict";
import { mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { backup, DatabaseSync } from "node:sqlite";
import test from "node:test";
import { pathToFileURL } from "node:url";
import { credentials, status } from "@grpc/grpc-js";
import { JSDOM } from "jsdom";
import { TaktDashServiceClient } from "../../src/proto/taktdash.ts";
import { NOW } from "../support/fixtures.ts";
import * as isolated from "../support/issue-79-activity-adapter.mjs";
import * as sqliteAdapter from "../support/issue-79-activity-sqlite.mjs";
import { activityFixture, GOAL_TAIL, QUESTION_TAIL } from "../support/issue-79-activity-fixtures.ts";
import { applyButton, candidateName, pickerCheckboxes, projectPicker, requireE2e, visibleRows } from "../support/issue-79-activity-browser.mjs";
import { activityDetailCounts, activityRows, assertNoActivityDetails } from "../support/issue-79-activity-document.mjs";
import { startTaktDashServer } from "../support/grpc-server.ts";

const issuedAt = NOW.getTime();
const expiresAt = issuedAt + 24 * 60 * 60 * 1000;
const logicalPurposes = ["activity-copy", "overview-copy", "selection", "snapshot"];
const knownParams = new Set(["kind", "server", "project", "pid"]);
const main = (origin) => new URL("/activity", origin);
const on = (origin, url) => new URL(url.pathname + url.search, origin);
const read = (url) => fetch(url, { redirect: "manual", signal: AbortSignal.timeout(8_000) });

async function documentResult(url, check) {
  const response = await read(url);
  const html = await response.text();
  assert.match(response.headers.get("content-type") ?? "", /^text\/html(?:;|$)/i);
  assertNoActivityDetails(html);
  const dom = new JSDOM(html, { url: url.href });
  try {
    return check(dom.window.document, response);
  } finally {
    dom.window.close();
  }
}

const rows = (document) => document.querySelectorAll("ul.events > li.ev").length;
const namesOf = (document) => [...document.querySelectorAll('input[type="checkbox"][name="pid"]')]
  .map((input) => input.labels?.[0]?.textContent).sort();
const fullNames = (fixture) => [...new Set(fixture.expected.map((event) => event.project))].sort();
const refParameter = (url, kind) => {
  const entries = [...url.searchParams].filter(([name, value]) => !knownParams.has(name) && value !== "");
  assert.equal(entries.length, 1, kind + "の参照が一つ");
  return entries[0];
};
const withReference = (url, key, reference) => {
  const changed = new URL(url);
  changed.searchParams.set(key, reference);
  return changed;
};
const unknownRef = (ref) => ref.slice(0, -3) + (ref.endsWith("a00") ? "b00" : "a00");

async function harness(t, adapter, profile = "long-projects", openBrowser = true) {
  const directory = await mkdtemp(join(tmpdir(), "issue79-references-"));
  const fixture = activityFixture(profile);
  const apps = new Set();
  const healthy = { overview: fixture.state, activity: fixture.activity };
  const behavior = { ...healthy };
  let backend;
  let browser;
  t.after(async () => {
    try {
      await browser?.close();
    } finally {
      try {
        await Promise.all([...apps].map((app) => app.close()));
      } finally {
        try {
          await backend?.shutdown();
        } finally {
          await rm(directory, { recursive: true });
        }
      }
    }
  });
  backend = await startTaktDashServer(behavior);
  const database = await adapter.initialize({ directory });
  const start = async (options = {}) => {
    const app = await adapter.start({ database, backendAddress: backend.address, now: issuedAt, ...options });
    apps.add(app);
    const origin = new URL(app.origin);
    assert.equal(origin.protocol, "http:");
    assert.equal(origin.hostname, "127.0.0.1", "試験用BFFはループバックだけで使う");
    return app;
  };
  const stop = async (app) => {
    await app.close();
    apps.delete(app);
  };
  const setRpcFault = (rpc, failure) => {
    assert.ok(Object.hasOwn(healthy, rpc), "概要または活動の合成RPCを指定する");
    behavior[rpc] = failure ?? healthy[rpc];
  };
  const resources = { directory, database, fixture, start, stop, backendAddress: backend.address, setRpcFault };
  if (!openBrowser) return resources;
  const { chromium, expect } = requireE2e("@playwright/test");
  browser = await chromium.launch({ channel: "chrome", headless: true });
  const page = await browser.newPage({ javaScriptEnabled: false });
  page.setDefaultTimeout(3_000);
  return { ...resources, page, expect };
}

async function openCandidates(page, listing, expect) {
  await page.goto(listing.href);
  await expect(projectPicker(page), "製品の候補文書を開く入口").toBeVisible({ timeout: 3_000 });
  await projectPicker(page).press("Enter");
  return new URL(page.url());
}

async function applyProjects(page, expect, except) {
  const boxes = pickerCheckboxes(page);
  await expect(boxes).toHaveCount(100);
  for (const box of await boxes.all()) await box.check();
  if (except !== undefined) await candidateName(page, except).uncheck();
  await applyButton(page).press("Enter");
  await expect(visibleRows(page)).toHaveCount(except === undefined ? 100 : 99);
  return new URL(page.url());
}

function assertCandidates(url, fixture) {
  return documentResult(url, (document, response) => {
    assert.equal(response.status, 200);
    assert.deepEqual(namesOf(document), fullNames(fixture));
  });
}

function readStoredViews(database) {
  const db = new DatabaseSync(database.path, { readOnly: true });
  try {
    const initialized = db.prepare("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'records'").get();
    if (!initialized) return { id: undefined, records: [], metadata: [] };
    const metadata = db.prepare("SELECT key, value FROM meta ORDER BY key").all();
    const id = metadata.find(({ key }) => key === "id").value;
    const records = db.prepare(
      "SELECT purpose, ref, payload, issued_at, expires_at, size FROM records ORDER BY purpose, ref",
    ).all();
    return { id, records, metadata };
  } finally {
    db.close();
  }
}

function seedLegacyViews(database, scope, fixture) {
  // cf7292d が確定する旧スキーマと二種の控えを、合成データだけで組み立てる。
  const id = "issue79-synthetic-legacy-db";
  const db = new DatabaseSync(database.path);
  try {
    db.exec(
      "CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);" +
      "CREATE TABLE records (ref TEXT PRIMARY KEY, purpose TEXT NOT NULL, scope TEXT NOT NULL," +
      "payload TEXT NOT NULL, issued_at INTEGER NOT NULL, expires_at INTEGER NOT NULL, size INTEGER NOT NULL);" +
      "INSERT INTO meta VALUES ('schema', '1');",
    );
    db.prepare("INSERT INTO meta VALUES ('id', ?)").run(id);
    const save = db.prepare("INSERT INTO records VALUES (?, ?, ?, ?, ?, ?, ?)");
    for (const [purpose, value] of [
      ["overview-copy", { state: fixture.state }],
      ["activity-copy", { response: fixture.activity }],
    ]) {
      const payload = JSON.stringify({ ...value, readAt: NOW.toISOString() });
      const ref = "copy:" + purpose + ":" + scope;
      const size = Buffer.byteLength(JSON.stringify([ref, purpose, scope, issuedAt, expiresAt, payload]));
      save.run(ref, purpose, scope, payload, issuedAt, expiresAt, size);
    }
  } finally {
    db.close();
  }
  return id;
}

const candidateUrl = (document) => {
  const link = [...document.links].find((element) => /^全プロジェクトを選ぶ/.test(element.textContent ?? ""));
  return link === undefined ? undefined : new URL(link.href);
};

async function issueCandidates(listing, count) {
  return documentResult(listing, (document, response) => {
    assert.equal(response.status, 200);
    assert.equal(rows(document), count);
    const picker = candidateUrl(document);
    assert.ok(picker, "両方を取得できた文書で候補を発行する");
    return picker;
  });
}

const selectionFrom = (picker) => documentResult(picker, (document) => ({
  namesByPid: Object.fromEntries([...document.querySelectorAll('input[type="checkbox"][name="pid"]')]
    .map((input) => [input.value, input.labels[0].textContent])),
  extraNames: [],
}));

async function backupViews(database, path) {
  const source = new DatabaseSync(database.path, { readOnly: true });
  try {
    await backup(source, path);
  } finally {
    source.close();
  }
}

test("#79 専用SQLiteの参照・失効・障害・閲覧範囲", { timeout: 150_000 }, async (t) => {
  const source = process.env.ISSUE79_TEST_ADAPTER;
  const adapter = source ? await import(pathToFileURL(resolve(source)).href) : sqliteAdapter;

  await t.test("基準対照：専用試験DBで二つのBFFが起動し、片方の時計だけを進められる", async (st) => {
    const { start, fixture } = await harness(st, adapter, "normal", false);
    const [first, peer] = await Promise.all([start(), start()]);
    assert.notEqual(first.pid, peer.pid);
    assert.notEqual(first.origin, peer.origin);
    const listing = async (app, clock) => {
      const url = main(app.origin);
      url.searchParams.set("project", fixture.expected[0].project);
      url.searchParams.set("kind", "inquiry");
      const response = await read(url);
      assert.equal(response.status, 200);
      assert.match(response.headers.get("content-type") ?? "", /^text\/html(?:;|$)/i);
      const dom = new JSDOM(await response.text());
      try {
        const document = dom.window.document;
        // 基点でも検査できる一覧GET。遅延配置になる場合もSSRの対象行を数える。
        assert.equal(document.querySelectorAll("li.ev").length, 1);
        assert.match(document.body.textContent ?? "", clock);
      } finally {
        dom.window.close();
      }
    };
    await Promise.all([listing(first, /最終更新は\s+16:30/), listing(peer, /最終更新は\s+16:30/)]);
    await first.setClock(issuedAt + 60_000);
    await Promise.all([listing(first, /最終更新は\s+16:31/), listing(peer, /最終更新は\s+16:30/)]);
  });

  await t.test("基準対照：概要と活動の合成RPCに個別に障害を出し、元に戻せる", async (st) => {
    const { backendAddress, fixture, setRpcFault } = await harness(st, isolated, "normal", false);
    const client = new TaktDashServiceClient(backendAddress, credentials.createInsecure());
    st.after(() => client.close());
    const readRpc = (method) => new Promise((resolve, reject) => {
      client[method]({}, { deadline: Date.now() + 3_000 }, (error, response) => error ? reject(error) : resolve(response));
    });
    const fault = { code: status.UNAVAILABLE, details: "試験用のRPC障害" };
    setRpcFault("overview", fault);
    await assert.rejects(readRpc("getOverview"), { code: fault.code });
    assert.equal((await readRpc("getActivity")).events.length, fixture.expected.length);
    setRpcFault("overview", null);
    setRpcFault("activity", fault);
    await assert.rejects(readRpc("getActivity"), { code: fault.code });
    assert.equal((await readRpc("getOverview")).servers.length, fixture.state.servers.length);
    setRpcFault("activity", null);
    assert.equal((await readRpc("getActivity")).events.length, fixture.expected.length);
  });

  await t.test("両成功で発行した候補と選択は同一DBの別BFF・再起動で復元でき、24時間ちょうどで失効する", async (st) => {
    const { database, start, stop, fixture } = await harness(st, adapter, "long-projects", false);
    const first = await start();
    const picker = await issueCandidates(main(first.origin), 100);
    const omitted = fixture.expected.at(-1).project;
    const pids = await documentResult(picker, (document, response) => {
      assert.equal(response.status, 200);
      assert.deepEqual(namesOf(document), fullNames(fixture));
      return [...document.querySelectorAll('input[type="checkbox"][name="pid"]')]
        .filter((box) => box.labels?.[0]?.textContent !== omitted)
        .map(({ value }) => value);
    });
    assert.equal(pids.length, 99);
    const submitted = main(first.origin);
    for (const pid of pids) submitted.searchParams.append("pid", pid);
    const apply = await read(submitted);
    const location = apply.headers.get("location");
    assert.ok(apply.status >= 300 && apply.status < 400 && location, "多数選択した条件を短い履歴URLに残す");
    await apply.body?.cancel();
    const selection = new URL(location, submitted);
    assert.deepEqual(selection.searchParams.getAll("pid"), []);
    refParameter(selection, "選択");
    const { id } = readStoredViews(database);
    const openBeforeExpiry = () => start({ database: { ...database, id }, now: expiresAt - 1 });
    const restore = async (app) => {
      await assertCandidates(on(app.origin, picker), fixture);
      await documentResult(on(app.origin, selection), (document, response) => {
        assert.equal(response.status, 200);
        assert.deepEqual(
          [...document.querySelectorAll("ul.events > li.ev time")].map((time) => time.getAttribute("datetime")),
          fixture.expected.slice(0, -1).map(({ at }) => at.toISOString()),
          "適用した99件を元の順序で復元する",
        );
      });
    };
    const peer = await openBeforeExpiry();
    assert.notEqual(peer.pid, first.pid);
    await restore(peer);
    await stop(first);
    const restarted = await openBeforeExpiry();
    await restore(restarted);
    for (const now of [expiresAt, expiresAt + 1]) {
      await restarted.setClock(now);
      await documentResult(on(restarted.origin, picker), (document) => {
        assert.match(document.body.textContent ?? "", /候補の期限が切れました/);
        assert.deepEqual(namesOf(document), []);
      });
      await documentResult(on(restarted.origin, selection), (document) => {
        assert.match(document.body.textContent ?? "", /以前の選択を復元できません|選び直して/);
        assert.equal(rows(document), 0);
      });
    }
  });

  await t.test("両成功で永続化した概要と活動の控えに詳細本文を残さない", async (st) => {
    const { database, start, fixture } = await harness(st, adapter, "normal", false);
    assert.ok(fixture.inquiry.body.includes(QUESTION_TAIL));
    assert.ok(fixture.activity.events.some(({ body }) => body.includes(GOAL_TAIL)));
    const app = await start();
    await issueCandidates(main(app.origin), 100);
    const { records } = readStoredViews(database);
    const copies = records.filter(({ purpose }) => purpose === "activity-copy" || purpose === "overview-copy");
    assert.deepEqual(copies.map(({ purpose }) => purpose), ["activity-copy", "overview-copy"]);
    assert.deepEqual(copies.map(({ payload }) => activityDetailCounts(payload)), [
      { question: 0, goal: 0 },
      { question: 0, goal: 0 },
    ], "永続化した活動・概要の控えに合成本文の印を残さない");
  });

  for (const [rpc, code, purpose] of [
    ["overview", status.UNAVAILABLE, "overview-copy"],
    ["activity", status.INTERNAL, "activity-copy"],
  ]) {
    await t.test(`片側の ${rpc} ${status[code]} では失敗側の控えと既発行候補を保ち、新規発行しない`, async (st) => {
      const { database, start, fixture, setRpcFault } = await harness(st, adapter, "normal", false);
      const app = await start();
      const listing = main(app.origin);
      listing.searchParams.set("kind", "inquiry");
      listing.searchParams.set("project", fixture.expected[0].project);
      const picker = await issueCandidates(listing, 1);
      const [key, ref] = refParameter(picker, "候補");
      const stored = () => readStoredViews(database).records;
      const before = stored();
      const previousCopy = before.find((record) => record.purpose === purpose);
      assert.ok(previousCopy, "障害の前に取得した控えがある");
      await app.setClock(issuedAt + 60_000);
      setRpcFault(rpc, { code, details: "合成RPC障害" });
      const shown = await documentResult(listing, (document, response) => {
        assert.equal(response.status, 200);
        assert.equal(rows(document), 1, "適用済み条件で控えを表示する");
        return candidateUrl(document);
      });
      await assertCandidates(picker, fixture);
      const after = stored();
      const preservedCopy = after.find((record) => record.purpose === purpose);
      assert.ok(preservedCopy, "失敗側の控えを保持する");
      assert.equal(preservedCopy.payload === previousCopy.payload, true, "失敗側の控えの値を更新しない");
      assert.equal(preservedCopy.issued_at, previousCopy.issued_at, "失敗側の控えの読取時刻を進めない");
      assert.equal(preservedCopy.expires_at, previousCopy.expires_at, "失敗側の控えの期限を延ばさない");
      const countCandidates = (records) => records.filter(({ purpose }) => purpose === "snapshot").length;
      assert.equal(countCandidates(after), countCandidates(before), "新規候補をSQLiteに保存しない");
      assert.ok(shown === undefined || shown.searchParams.get(key) === ref, "表示できる候補は既発行の参照に限る");
    });
  }

  await t.test("入れ子の定型文と改行を含む要約は活動控えからも同じ文面で表示する", async (st) => {
    const { fixture, start, setRpcFault } = await harness(st, adapter, "normal", false);
    const innerInquiry = "問い合わせ「内側の質問」を受け付けました。";
    const innerGoal = "ゴール「内側の目標」が登録されました。";
    const [inquiry, goal] = fixture.activity.events;
    const cases = [
      { ...inquiry, body: "問い合わせ「" + innerInquiry + "」を受け付けました。" },
      { ...goal, body: "ゴール「\\n" + innerGoal + "」が登録されました。" },
      { ...inquiry, occurredAt: new Date(issuedAt - 7_200_000), body: "問い合わせ「先頭行ですか？\n次の行」を受け付けました。" },
    ];
    fixture.activity.events = cases;
    const app = await start();
    const listing = main(app.origin);
    const observe = () => documentResult(listing, (document, response) => {
      assert.equal(response.status, 200);
      return {
        alert: document.querySelector('[role="alert"]') !== null,
        summaries: activityRows([...document.querySelectorAll("ul.events > li.ev")]).map(({ summary }) => summary),
        updated: document.querySelector(".page-head p")?.textContent,
      };
    });
    const initial = await observe();
    assert.equal(initial.alert, false);
    assert.deepEqual(initial.summaries, [innerInquiry, innerGoal, "先頭行ですか？…"]);
    assert.match(initial.updated, /16:30/);
    await app.setClock(issuedAt + 60_000);
    setRpcFault("activity", { code: status.INTERNAL, details: "合成RPC障害" });
    const fallback = await observe();
    assert.equal(fallback.alert, true);
    assert.equal(fallback.updated, initial.updated, "活動の読取時刻を保つ");
    assert.deepEqual(fallback.summaries, initial.summaries, "確定した要約を控えから再表示しても変えない");
  });

  await t.test("概要の控えがない片側成功では活動だけ保存し、表示は不通案内に縮退する", async (st) => {
    const { database, start, setRpcFault } = await harness(st, adapter, "normal", false);
    const app = await start();
    setRpcFault("overview", { code: status.UNAVAILABLE, details: "合成RPC障害" });
    const result = await documentResult(main(app.origin), (document) => ({
      alert: document.querySelector('[role="alert"]') !== null,
      hasCandidates: candidateUrl(document) !== undefined,
      rows: rows(document),
    }));
    assert.deepEqual(readStoredViews(database).records.map(({ purpose }) => purpose), ["activity-copy"]);
    assert.deepEqual(result, { alert: true, hasCandidates: false, rows: 0 });
  });

  await t.test("旧スキーマの未検証の控えを障害時の表示へ使わない", async (st) => {
    const { database, backendAddress, fixture, start, setRpcFault } = await harness(st, adapter, "normal", false);
    const legacyName = "合成の旧控えサーバー";
    fixture.state.servers[0].name = legacyName;
    const id = seedLegacyViews(database, backendAddress, fixture);
    assert.ok(readStoredViews(database).records.some(({ payload }) => activityDetailCounts(payload).question > 0));
    const app = await start({ database: { ...database, id }, now: issuedAt + 60_000 });
    setRpcFault("overview", { code: status.UNAVAILABLE, details: "合成RPC障害" });
    setRpcFault("activity", { code: status.INTERNAL, details: "合成RPC障害" });
    await documentResult(main(app.origin), (document) => {
      assert.ok(document.querySelector('[role="alert"]'));
      assert.equal(rows(document), 0);
      assert.equal(candidateUrl(document), undefined);
      assert.equal(document.body.textContent.includes(legacyName), false, "旧控えの辞書を公開しない");
    });
  });

  await t.test("三種の依存記録を容量2に収められない候補発行は一括で取り消す", async (st) => {
    const { database, start } = await harness(st, adapter, "normal", false);
    const app = await start({ maxRecords: 2 });
    await documentResult(main(app.origin), (document, response) => {
      assert.equal(response.status, 200);
      assert.equal(rows(document), 100, "今回読めた行は表示する");
      assert.equal(candidateUrl(document), undefined, "確定できない参照は公開しない");
      assert.match(document.body.textContent, /候補を保存できません/);
    });
    assert.deepEqual(readStoredViews(database).records.map(({ purpose }) => purpose), [], "依存する控えも部分確定しない");
  });

  await t.test("候補・選択・概要控え・活動控えの四種が件数枠ちょうどに収まる", async (st) => {
    const { database, backendAddress, start } = await harness(st, adapter, "normal", false);
    const app = await start({ maxRecords: 4, now: Date.now() });
    const picker = await issueCandidates(main(app.origin), 100);
    const selection = await selectionFrom(picker);
    const { id } = readStoredViews(database);
    // 一覧の再取得による候補発行を混ぜず、同じ製品ストアへ選択集合を1件保存する。
    const { storeSelection } = await import("../../src/state/activity-views.ts");
    const env = {
      TAKTDASH_ACTIVITY_VIEWS_DB: database.path,
      TAKTDASH_ACTIVITY_VIEWS_ID: id,
      TAKTDASH_ACTIVITY_VIEWS_MAX_RECORDS: "4",
    };
    assert.doesNotThrow(() => storeSelection(backendAddress, selection, env), "第4の論理記録を確定する");
    assert.throws(() => storeSelection(backendAddress, selection, env), "第5の論理記録は拒否する");
    const { records } = readStoredViews(database);
    assert.deepEqual(records.map(({ purpose }) => purpose).filter((purpose) => logicalPurposes.includes(purpose)), logicalPurposes);
  });

  await t.test("四種の保存長ちょうどなら確定し、1バイト超過は取り消す", async (st) => {
    const { database, directory, backendAddress, start } = await harness(st, adapter, "normal", false);
    const app = await start({ now: Date.now() });
    const selection = await selectionFrom(await issueCandidates(main(app.origin), 100));
    const { id } = readStoredViews(database);
    const exact = join(directory, "exact.sqlite");
    const short = join(directory, "short.sqlite");
    await backupViews(database, exact);
    await backupViews(database, short);
    const { storeSelection } = await import("../../src/state/activity-views.ts");
    const persist = (path, maxBytes) => storeSelection(backendAddress, selection, {
      TAKTDASH_ACTIVITY_VIEWS_DB: path,
      TAKTDASH_ACTIVITY_VIEWS_ID: id,
      ...(maxBytes === undefined ? {} : { TAKTDASH_ACTIVITY_VIEWS_MAX_BYTES: String(maxBytes) }),
    });
    persist(database.path);
    const { records } = readStoredViews(database);
    const logical = records.filter(({ purpose }) => logicalPurposes.includes(purpose));
    assert.deepEqual(logical.map(({ purpose }) => purpose), logicalPurposes);
    const size = logical.reduce((total, record) => total + record.size, 0);
    await st.test("上限ちょうどは成功する", () => {
      assert.doesNotThrow(() => persist(exact, size));
    });
    await st.test("1バイト超過は既存の記録を変えず拒否する", () => {
      const metadata = () => readStoredViews({ path: short }).records.map(({ purpose, ref, size }) => ({ purpose, ref, size }));
      const before = metadata();
      assert.throws(() => persist(short, size - 1));
      assert.deepEqual(metadata(), before);
    });
  });

  await t.test("同一DBの別プロセスと再起動で元の候補と選択を復元し、24時間ちょうどで失効する", async (st) => {
    const { start, stop, fixture, page, expect } = await harness(st, adapter);
    const first = await start();
    const picker = await openCandidates(page, main(first.origin), expect);
    const selection = await applyProjects(page, expect);
    await first.setClock(issuedAt + 1);
    await page.goto(picker.href);
    const laterSelection = await applyProjects(page, expect, fixture.expected.at(-1).project);
    const [laterKey, laterRef] = refParameter(laterSelection, "選択");
    const peer = await start({ now: expiresAt - 1 });
    assert.notEqual(peer.pid, first.pid, "別のOSプロセスが同じDBを開く");
    await assertCandidates(on(peer.origin, picker), fixture);
    await page.goto(on(peer.origin, selection).href);
    await expect(visibleRows(page)).toHaveCount(100);
    await projectPicker(page).press("Enter");
    await expect(page.locator('input[name="pid"]:checked')).toHaveCount(100);

    await stop(first);
    const restarted = await start({ now: expiresAt - 1 });
    await assertCandidates(on(restarted.origin, picker), fixture);
    await page.goto(on(restarted.origin, selection).href);
    await expect(visibleRows(page)).toHaveCount(100);
    assert.ok(await page.locator('input[name="pid"]:checked').count() <= 6);
    await projectPicker(page).press("Enter");
    await expect(page.locator('input[name="pid"]:checked')).toHaveCount(100);

    const requested = on(restarted.origin, picker);
    requested.searchParams.append("kind", "inquiry");
    requested.searchParams.append("kind", "run_started");
    requested.searchParams.append("server", "");
    requested.searchParams.append("project", fixture.expected[2].project);
    await restarted.setFault("read");
    const retryUrl = await documentResult(requested, (document) => {
      assert.match(document.body.textContent ?? "", /候補を取得できません/);
      assert.doesNotMatch(document.body.textContent ?? "", /期限が切れ/);
      const retry = [...document.links].find((link) => /再試行/.test(link.textContent ?? ""));
      assert.ok(retry);
      return new URL(retry.href);
    });
    await restarted.setFault(null);
    await assertCandidates(requested, fixture);
    const expires = async (now) => {
      await restarted.setClock(now);
      const refresh = await documentResult(requested, (document) => {
        assert.match(document.body.textContent ?? "", /期限が切れ/);
        assert.deepEqual(namesOf(document), []);
        const link = [...document.links].find((entry) => new URL(entry.href).pathname === "/activity");
        assert.ok(link);
        return new URL(link.href);
      });
      for (const name of ["kind", "server", "project"]) {
        assert.deepEqual(refresh.searchParams.getAll(name), requested.searchParams.getAll(name));
      }
      await documentResult(on(restarted.origin, selection), (document) => {
        assert.match(document.body.textContent ?? "", /以前の選択を復元できません|選び直して/);
        assert.equal(rows(document), 0, "失われた選択を全件として適用しない");
      });
      return refresh;
    };
    await expires(expiresAt);
    const stillSelected = withReference(requested, laterKey, laterRef);
    await documentResult(stillSelected, (document) => {
      assert.match(document.body.textContent ?? "", /期限が切れ/);
      const link = [...document.links].find((entry) => new URL(entry.href).pathname === "/activity");
      assert.ok(link);
      assert.equal(new URL(link.href).searchParams.get(laterKey), laterRef, "候補だけが失効しても有効な選択を保つ");
    });
    await documentResult(on(restarted.origin, laterSelection), (document) => assert.equal(rows(document), 99));
    const refresh = await expires(expiresAt + 1);
    const recovered = await openCandidates(page, refresh, expect);
    await assertCandidates(recovered, fixture);
    assert.equal(retryUrl.href === requested.href, true, "読取障害の再試行は元のURLを使う");
  });

  const prepareExpiry = async (st) => {
    const context = await harness(st, adapter);
    const { start, fixture, database, setRpcFault } = context;
    const app = await start();
    const picker = await issueCandidates(main(app.origin), 100);
    const [candidateKey, candidateRef] = refParameter(picker, "候補");
    const { namesByPid } = await selectionFrom(picker);
    const omitted = fixture.expected.at(-1);
    const submitted = main(app.origin);
    for (const [pid, name] of Object.entries(namesByPid)) {
      if (name !== omitted.project) submitted.searchParams.append("pid", pid);
    }
    assert.equal(submitted.searchParams.getAll("pid").length, 99);

    // 後から作る選択集合の期限を候補と分ける。概要だけ失敗させ、既発行の候補を使う。
    await app.setClock(issuedAt + 1_000);
    setRpcFault("overview", { code: status.UNAVAILABLE, details: "合成RPC障害" });
    const applied = await read(submitted);
    const location = applied.headers.get("location");
    assert.ok(applied.status >= 300 && applied.status < 400 && location, "選択を短い参照で適用する");
    await applied.body?.cancel();
    const selection = new URL(location, submitted);
    const [selectionKey, selectionRef] = refParameter(selection, "選択");
    const { records } = readStoredViews(database);
    assert.equal(records.find(({ ref }) => ref === candidateRef)?.expires_at, expiresAt);
    assert.equal(records.find(({ ref }) => ref === selectionRef)?.expires_at, expiresAt + 1_000);
    return {
      ...context, app, picker, candidateKey, candidateRef, selection, selectionKey, selectionRef, omitted, namesByPid,
    };
  };

  const recoveryLink = (page) => page.getByRole("link", { name: /候補を取り直す|再取得/ });

  for (const currentForm of [true, false]) {
    const route = currentForm ? "現行フォーム" : "旧直接URL";
    await t.test(`${route}：候補だけが失効したら適用済み条件と有効な選択を保って明示再取得する`, async (st) => {
      const {
        app, database, fixture, page, expect, setRpcFault, picker, candidateKey, candidateRef, selection, selectionKey, selectionRef,
      } = await prepareExpiry(st);
      const [first, second] = fixture.expected;
      const applied = new URL(selection);
      applied.search = new URLSearchParams([
        ["kind", "inquiry"], ["server", first.server.serverId], [selectionKey, selectionRef],
      ]).toString();
      const legacy = new URL(picker);
      for (const [key, value] of applied.searchParams) legacy.searchParams.append(key, value);
      await app.setClock(expiresAt - 1);
      await assertCandidates(legacy, fixture);

      if (currentForm) {
        await page.goto(applied.href);
        await expect(visibleRows(page)).toHaveCount(1);
        const checkbox = (name, value) => page.locator(`input[type="checkbox"][name="${name}"][value="${value}"]`);
        await checkbox("kind", "inquiry").uncheck();
        await checkbox("kind", "task_completed").check();
        await checkbox("server", first.server.serverId).uncheck();
        await checkbox("server", second.server.serverId).check();
      }
      const before = readStoredViews(database);
      await app.setClock(expiresAt);
      setRpcFault("overview", null);
      if (currentForm) await projectPicker(page).press("Enter");
      else await page.goto(legacy.href);
      await expect(page.getByText("候補の期限が切れました")).toBeVisible();
      assert.deepEqual(readStoredViews(database), before, "期限切れの表示だけでは再取得しない");
      const link = recoveryLink(page);
      const target = new URL(await link.getAttribute("href"), page.url());
      assert.equal(target.searchParams.get(selectionKey), selectionRef, "有効な選択を失わない");
      assert.equal(target.searchParams.has(candidateKey), false, "失効した候補参照を持ち越さない");
      await link.press("Enter");
      const returned = new URL(page.url());
      assert.equal(returned.searchParams.get(selectionKey), selectionRef);
      const rowCount = await visibleRows(page).count();
      await projectPicker(page).press("Enter");
      const current = readStoredViews(database).records.filter(({ purpose, issued_at }) =>
        purpose === "snapshot" && issued_at === expiresAt);
      assert.ok(current.length > 0 && current.every(({ ref }) => ref !== candidateRef), "明示GETで新しい候補を発行する");
      await expect(pickerCheckboxes(page)).toHaveCount(100);
      await expect(page.locator('input[name="pid"]:checked')).toHaveCount(99);
      const filters = (url) => Object.fromEntries(
        [...knownParams, selectionKey].map((key) => [key, url.searchParams.getAll(key)]),
      );
      assert.equal(target.origin + target.pathname, applied.origin + applied.pathname);
      assert.equal(returned.origin + returned.pathname, applied.origin + applied.pathname);
      assert.deepEqual(
        { target: filters(target), returned: filters(returned), rowCount },
        { target: filters(applied), returned: filters(applied), rowCount: 1 },
      );
    });
  }

  await t.test("候補と選択がともに失効したら明示条件を保ち、全選択へ広げず再選択を案内する", async (st) => {
    const { app, database, fixture, page, expect, setRpcFault, picker, selection, selectionKey, selectionRef, omitted } =
      await prepareExpiry(st);
    const applied = new URL(selection);
    applied.search = new URLSearchParams([
      ["kind", "task_completed"], ["server", omitted.server.serverId], [selectionKey, selectionRef],
    ]).toString();
    const legacy = new URL(picker);
    for (const [key, value] of applied.searchParams) legacy.searchParams.append(key, value);
    await app.setClock(expiresAt + 999);
    setRpcFault("overview", null);
    await page.goto(applied.href);
    assert.equal(await visibleRows(page).count(), fixture.expected.slice(0, -1).filter(({ kindLabel, server }) =>
      kindLabel === omitted.kindLabel && server.serverId === omitted.server.serverId).length);
    const before = readStoredViews(database);
    await app.setClock(expiresAt + 1_000);
    await page.goto(legacy.href);
    await expect(page.getByText("候補の期限が切れました")).toBeVisible();
    assert.deepEqual(readStoredViews(database), before, "期限切れの表示だけでは再取得しない");
    const selectAgain = () => page.getByText(/以前の選択を復元できません|選び直してください/).first().isVisible();
    const noticeBefore = await selectAgain();
    const link = recoveryLink(page);
    const target = new URL(await link.getAttribute("href"), page.url());
    assert.equal(target.searchParams.has(selectionKey), false);
    assert.deepEqual(target.searchParams.getAll("kind"), applied.searchParams.getAll("kind"));
    assert.deepEqual(target.searchParams.getAll("server"), applied.searchParams.getAll("server"));
    await link.press("Enter");
    assert.deepEqual(
      { selectionLostNotice: noticeBefore || await selectAgain(), rows: await visibleRows(page).count() },
      { selectionLostNotice: true, rows: 0 },
      "失った選択を全選択として適用しない",
    );
  });

  await t.test("全条件未指定の現行フォームは候補が失効しても明示再取得で全100行に戻る", async (st) => {
    const { start, database, fixture, page, expect } = await harness(st, adapter);
    const app = await start();
    const applied = main(app.origin);
    await page.goto(applied.href);
    await expect(visibleRows(page)).toHaveCount(100);
    await page.locator('input[name="kind"][value="inquiry"]').check();
    const serverId = fixture.expected[0].server.serverId;
    await page.locator(`input[name="server"][value="${serverId}"]`).check();
    const before = readStoredViews(database);

    await app.setClock(expiresAt);
    await projectPicker(page).press("Enter");
    await expect(page.getByText("候補の期限が切れました")).toBeVisible();
    assert.deepEqual(readStoredViews(database), before, "期限切れの表示ではDBを書き換えない");
    const link = recoveryLink(page);
    const target = new URL(await link.getAttribute("href"), page.url());
    await link.press("Enter");
    const returned = new URL(page.url());
    const rowCount = await visibleRows(page).count();
    const conditions = (url) => [...url.searchParams].filter(([key]) => knownParams.has(key));
    assert.equal(target.origin + target.pathname, applied.origin + applied.pathname);
    assert.equal(returned.origin + returned.pathname, applied.origin + applied.pathname);
    assert.deepEqual(
      { target: conditions(target), returned: conditions(returned), rowCount },
      { target: [], returned: [], rowCount: 100 },
      "未適用の種類とサーバーを再取得で適用しない",
    );
  });

  await t.test("両失効後の選び直しで明示したprojectとpidに対応する2件をチェックする", async (st) => {
    const {
      app, database, fixture, page, expect, setRpcFault, picker, selectionKey, selectionRef, namesByPid,
    } = await prepareExpiry(st);
    const [byName, , byId] = fixture.expected;
    const pid = Object.keys(namesByPid).find((key) => namesByPid[key] === byId.project);
    assert.ok(pid);
    const legacy = new URL(picker);
    legacy.searchParams.set("project", byName.project);
    legacy.searchParams.set("pid", pid);
    legacy.searchParams.set(selectionKey, selectionRef);
    const before = readStoredViews(database);
    await app.setClock(expiresAt + 1_000);
    setRpcFault("overview", null);
    await page.goto(legacy.href);
    await expect(page.getByText("候補の期限が切れました")).toBeVisible();
    assert.deepEqual(readStoredViews(database), before, "期限切れの表示ではDBを書き換えない");

    const link = recoveryLink(page);
    const target = new URL(await link.getAttribute("href"), page.url());
    assert.equal(target.searchParams.get("project"), byName.project);
    assert.equal(target.searchParams.get("pid"), pid);
    assert.equal(target.searchParams.has(selectionKey), false);
    await link.press("Enter");
    await page.getByRole("link", { name: "プロジェクトを選び直す" }).press("Enter");
    await expect(pickerCheckboxes(page)).toHaveCount(100);
    const checkedNames = await page.locator('input[name="pid"]:checked').evaluateAll((inputs) =>
      inputs.map((input) => input.labels?.[0]?.textContent).sort());
    assert.deepEqual(checkedNames, [byName.project, byId.project].sort(), "明示指定の2件を復元する");
  });

  await t.test("同時発行の満杯、コミット失敗、異なるDBで成功した参照を発行しない", async (st) => {
    const { start, directory, database, fixture, page, expect } = await harness(st, adapter);
    const first = await start({ maxRecords: 4 });
    const saved = await openCandidates(page, main(first.origin), expect);
    const before = readStoredViews(database);
    assert.equal(before.records.length, 3, "二つの控えと候補が確定し、候補1件分の空きがある");
    const peer = await start({ database: { ...database, id: before.id }, maxRecords: 4 });
    assert.notEqual(peer.pid, first.pid);
    const issue = (app) => documentResult(main(app.origin), (document) => {
      const failure = /候補を保存できません/.test(document.body.textContent ?? "");
      const control = [...document.querySelectorAll("button,a,input[type=submit]")].find((node) =>
        /全プロジェクトを選ぶ/.test(node.textContent || node.value || ""));
      return { failure, canOpen: Boolean(control && !control.disabled) };
    });
    // 上限に空きがある状態でコミットを失敗させる。失敗分で空きは消費されない。
    await first.setFault("commit");
    assert.deepEqual(await issue(first), { failure: true, canOpen: false });
    await first.setFault(null);
    assert.deepEqual(readStoredViews(database), before, "COMMIT失敗では記録・対応・保存長を変えない");
    await assertCandidates(on(peer.origin, saved), fixture);

    const captures = await Promise.all([issue(first), issue(peer)]);
    assert.equal(captures.filter(({ failure, canOpen }) => failure && !canOpen).length, 1);
    assert.equal(captures.filter(({ failure, canOpen }) => !failure && canOpen).length, 1);
    assert.equal(readStoredViews(database).records.length, 4);
    await assertCandidates(on(peer.origin, saved), fixture);
    const emptyDb = join(directory, "empty.sqlite");
    await writeFile(emptyDb, Buffer.alloc(0));
    const wrong = await start({ database: { path: emptyDb, id: before.id } });
    await documentResult(on(wrong.origin, saved), (document) => {
      assert.deepEqual(namesOf(document), []);
      assert.match(document.body.textContent ?? "", /取得できません|保存できません|再試行/);
    });
    assert.equal((await readFile(emptyDb)).length, 0, "誤DBを初期化して運用を継続しない");
    const otherDirectory = join(directory, "other");
    await mkdir(otherDirectory);
    const otherDb = await adapter.initialize({ directory: otherDirectory });
    const other = await start({ database: otherDb });
    await issueCandidates(main(other.origin), 100);
    const otherBefore = readStoredViews(otherDb);
    assert.notEqual(otherBefore.id, before.id);
    const wrongIdentity = await start({ database: { path: otherDb.path, id: before.id } });
    await documentResult(on(wrongIdentity.origin, saved), (document) => {
      assert.deepEqual(namesOf(document), []);
      assert.match(document.body.textContent ?? "", /取得できません|保存できません|再試行/);
    });
    assert.deepEqual(readStoredViews(otherDb), otherBefore, "識別子が異なるDBを変更しない");
  });

  await t.test("用途違いと範囲外を拒否し、未知参照と公開応答が同じになる", async (st) => {
    const { start, fixture, page, expect } = await harness(st, adapter);
    const home = await start({ dashboard: "合成ダッシュボード甲" });
    const picker = await openCandidates(page, main(home.origin), expect);
    const selection = await applyProjects(page, expect);
    const [snapshotKey, snapshot] = refParameter(picker, "候補");
    const [choiceKey, choice] = refParameter(selection, "選択");
    const publicDenial = (url) => documentResult(url, (document, response) => {
      assert.deepEqual(namesOf(document), []);
      assert.equal(rows(document), 0);
      for (const name of fullNames(fixture)) assert.ok(!document.body.textContent.includes(name));
      return {
        status: response.status,
        text: (document.body.textContent ?? "").replace(/\s+/g, " ").trim(),
        cache: response.headers.get("cache-control"),
      };
    });
    const unknownPicker = withReference(picker, snapshotKey, unknownRef(snapshot));
    const unknownSelection = withReference(selection, choiceKey, unknownRef(choice));
    assert.deepEqual(await publicDenial(withReference(picker, snapshotKey, choice)), await publicDenial(unknownPicker));
    assert.deepEqual(await publicDenial(withReference(selection, choiceKey, snapshot)), await publicDenial(unknownSelection));

    const other = await start({ dashboard: "合成ダッシュボード乙" });
    for (const [valid, unknown] of [[picker, unknownPicker], [selection, unknownSelection]]) {
      assert.deepEqual(await publicDenial(on(other.origin, valid)), await publicDenial(on(other.origin, unknown)));
    }
    await home.setScope("restricted");
    assert.deepEqual(await publicDenial(picker), await publicDenial(unknownPicker));
    assert.deepEqual(await publicDenial(selection), await publicDenial(unknownSelection));
  });

  await t.test("同じ候補GETが失敗しても適用済みAと未適用Bを保持し、再試行でBを復元する", async (st) => {
    const { database, start, fixture, page, expect } = await harness(st, adapter, "normal");
    const app = await start();
    const applied = main(app.origin);
    const picker = await issueCandidates(applied, 100);
    const { namesByPid } = await selectionFrom(picker);
    const appliedProject = Object.keys(namesByPid).find((key) => namesByPid[key] === fixture.expected[0].project);
    assert.ok(appliedProject);
    applied.searchParams.set("kind", "inquiry");
    applied.searchParams.set("pid", appliedProject);
    await page.goto(applied.href);
    await expect(visibleRows(page), "JavaScript無効の文書GETで適用済みの行を表示する").toHaveCount(1, { timeout: 3_000 });
    const before = readStoredViews(database);
    const peer = await start({ database: { ...database, id: before.id } });
    assert.notEqual(app.pid, peer.pid);
    await candidateName(page, fixture.expected[1].project).check();
    await app.setFault("read");
    await projectPicker(page).press("Enter");
    const failed = new URL(page.url());
    const error = page.getByText(/候補を取得できません/);
    await expect(error).toBeVisible();
    const back = page.getByRole("link", { name: /一覧に戻る/ });
    assert.equal(new URL(await back.getAttribute("href"), page.url()).href, applied.href);
    const retry = page.getByRole("link", { name: /再試行/ });
    const retryUrl = new URL(await retry.getAttribute("href"), page.url());
    assert.equal(on(failed.origin, retryUrl).href, failed.href, "再試行は同じ候補と条件を送る");
    await app.setFault(null);
    await assertCandidates(on(peer.origin, failed), fixture);
    await retry.press("Enter");
    await expect(page).toHaveURL(retryUrl.href);
    const draftRestored = await candidateName(page, fixture.expected[1].project).isChecked();
    assert.deepEqual(readStoredViews(database), before, "候補取得の失敗と再試行では選択を保存しない");
    await back.press("Enter");
    await expect(page).toHaveURL(on(retryUrl.origin, applied).href);
    await expect(visibleRows(page)).toHaveCount(1);
    await expect(candidateName(page, fixture.expected[0].project)).toBeChecked();
    await expect(candidateName(page, fixture.expected[1].project)).not.toBeChecked();
    assert.deepEqual(
      { sameRetryUrl: retryUrl.href === failed.href, draftRestored, sameAppliedUrl: page.url() === applied.href },
      { sameRetryUrl: true, draftRestored: true, sameAppliedUrl: true },
    );
  });

  for (const injectReadFault of [false, true]) {
    const mode = injectReadFault ? "実SQLite読取障害からの再試行" : "正常時";
    const backLink = (page) => page.getByRole("link", { name: "一覧に戻る", exact: true });
    const filterCheckbox = (page, name, value) => page.locator(`input[type="checkbox"][name="${name}"][value="${value}"]`);
    const candidateFilters = (page) => applyButton(page).evaluate((button) => {
      const form = new FormData(button.form);
      return { kind: form.getAll("kind"), server: form.getAll("server") };
    });
    const open = async (app, page, expect, applied) => {
      await expect(projectPicker(page)).toBeVisible();
      if (injectReadFault) await app.setFault("read");
      await projectPicker(page).press("Enter");
      const requested = new URL(page.url());
      assert.equal(requested.pathname, "/activity/projects");
      const backHref = async () => new URL(await backLink(page).getAttribute("href"), page.url());
      if (!injectReadFault) return { backHref };

      await expect(page.getByText("候補を取得できません")).toBeVisible();
      const retry = page.getByRole("link", { name: "再試行", exact: true });
      const retryHref = await retry.getAttribute("href");
      const failureBack = await backHref();
      await app.setFault(null);
      await retry.press("Enter");
      return {
        backHref,
        failure: {
          sameRelativeRetry: retryHref === requested.pathname + requested.search,
          appliedUrlOnFailure: failureBack.href === applied.href,
        },
      };
    };
    const expectedFailure = injectReadFault ? { sameRelativeRetry: true, appliedUrlOnFailure: true } : undefined;

    await t.test(`${mode}：旧project付き一覧から候補を開いて戻っても元の1行を保つ`, async (st) => {
      const { database, start, fixture, page, expect } = await harness(st, adapter, "normal");
      const [selected, unselected] = fixture.activity.events;
      // 同じ種類で別のプロジェクトも作り、project が落ちると表示が1行から2行になるようにする。
      fixture.activity.events[1] = { ...unselected, kind: selected.kind, body: selected.body };
      const app = await start();
      const applied = main(app.origin);
      applied.searchParams.set("kind", "inquiry");
      applied.searchParams.set("project", selected.project);
      await page.goto(applied.href);
      await expect(visibleRows(page)).toHaveCount(1);
      const before = readStoredViews(database);

      const { backHref, failure } = await open(app, page, expect, applied);
      await expect(candidateName(page, selected.project)).toBeChecked();
      await expect(candidateName(page, unselected.project)).not.toBeChecked();
      assert.deepEqual(readStoredViews(database), before, "候補を開いても記録を変更しない");
      const returnUrl = await backHref();
      await backLink(page).press("Enter");
      assert.deepEqual(
        { failure, returnUrl: returnUrl.href, appliedUrl: page.url(), rowCount: await visibleRows(page).count() },
        { failure: expectedFailure, returnUrl: applied.href, appliedUrl: applied.href, rowCount: 1 },
      );
    });

    await t.test(`${mode}：候補で未適用の種類とサーバーを保持し、戻り先では元の条件を使う`, async (st) => {
      const { database, start, fixture, page, expect } = await harness(st, adapter, "normal");
      const [selected, alternate] = fixture.expected;
      const app = await start();
      const applied = main(app.origin);
      const { namesByPid } = await selectionFrom(await issueCandidates(applied, 100));
      const pid = Object.keys(namesByPid).find((key) => namesByPid[key] === selected.project);
      assert.ok(pid);
      applied.searchParams.set("kind", "inquiry");
      applied.searchParams.set("server", selected.server.serverId);
      applied.searchParams.set("pid", pid);
      await page.goto(applied.href);
      await expect(visibleRows(page)).toHaveCount(1);
      const before = readStoredViews(database);

      await filterCheckbox(page, "kind", "inquiry").uncheck();
      await filterCheckbox(page, "kind", "run_started").check();
      await filterCheckbox(page, "server", selected.server.serverId).uncheck();
      await filterCheckbox(page, "server", alternate.server.serverId).check();
      const { backHref, failure } = await open(app, page, expect, applied);
      const draft = await candidateFilters(page);
      assert.deepEqual(readStoredViews(database), before, "候補を開いても未適用の条件を保存しない");
      const returnUrl = await backHref();
      await backLink(page).press("Enter");
      assert.deepEqual(
        { failure, draft, returnUrl: returnUrl.href, appliedUrl: page.url(), rowCount: await visibleRows(page).count() },
        {
          failure: expectedFailure,
          draft: { kind: ["run_started"], server: [alternate.server.serverId] },
          returnUrl: applied.href,
          appliedUrl: applied.href,
          rowCount: 1,
        },
      );
    });

    for (const [name, includeKind, includeServer, initialRows] of [
      ["全条件が未指定", false, false, 100],
      ["種類だけ未指定", false, true, 49],
      ["サーバーだけ未指定", true, false, 3],
    ]) {
      await t.test(`${mode}：${name}の一覧へ戻ると未適用条件は一覧に混ざらない`, async (st) => {
        const { database, start, fixture, page, expect } = await harness(st, adapter, "normal");
        const [first, second, third] = fixture.activity.events;
        const server = first.serverId;
        // 同じ種類を二つのサーバーと空IDに置き、各条件の混入で行数が変わる対照にする。
        fixture.activity.events[1] = { ...second, kind: first.kind, body: first.body };
        fixture.activity.events[2] = { ...third, kind: first.kind, body: first.body, serverId: "" };
        const app = await start();
        const draft = { kind: ["inquiry"], server: [server] };
        const listing = (conditions) => {
          const url = main(app.origin);
          url.search = new URLSearchParams(conditions).toString();
          return url;
        };

        const observe = async (applied, count) => {
          await page.goto(applied.href);
          await expect(visibleRows(page)).toHaveCount(count);
          const before = readStoredViews(database);
          for (const key of ["kind", "server"]) {
            if (applied.searchParams.get(key) === "") await filterCheckbox(page, key, "").uncheck();
            await filterCheckbox(page, key, draft[key][0]).check();
          }
          const { backHref, failure } = await open(app, page, expect, applied);
          const onCandidate = await candidateFilters(page);
          assert.deepEqual(readStoredViews(database), before, "候補を開いても未適用の条件を保存しない");
          const returnUrl = await backHref();
          await backLink(page).press("Enter");
          return { failure, draft: onCandidate, returnUrl: returnUrl.href, appliedUrl: page.url(), rowCount: await visibleRows(page).count() };
        };
        const expected = (applied, rowCount) => ({
          failure: expectedFailure, draft, returnUrl: applied.href, appliedUrl: applied.href, rowCount,
        });
        if (!includeKind && !includeServer) {
          for (const [conditions, count] of [
            [[["kind", "inquiry"], ["server", ""]], 1],
            [[["kind", ""], ["server", server]], 0],
          ]) {
            const explicitEmpty = listing(conditions);
            assert.deepEqual(await observe(explicitEmpty, count), expected(explicitEmpty, count), "明示された空値を戻り先に保つ");
          }

          // 直接開いた旧候補URLの条件は適用済みとする。新フォームの未適用値との違いを戻り先で観測する。
          const legacyListing = listing([["kind", "inquiry"], ["server", server], ["project", first.project]]);
          const legacyPicker = await issueCandidates(legacyListing, 1);
          await page.goto(legacyPicker.href);
          await backLink(page).press("Enter");
          await expect(page).toHaveURL(legacyListing.href);
          await expect(visibleRows(page)).toHaveCount(1);
        }

        const conditions = [];
        if (includeKind) conditions.push(["kind", "inquiry"]);
        if (includeServer) conditions.push(["server", server]);
        const applied = listing(conditions);
        assert.deepEqual(await observe(applied, initialRows), expected(applied, initialRows));
      });
    }
  }
});
