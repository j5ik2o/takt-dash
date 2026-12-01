// #79 残接続（設定世代・閲覧範囲と共有通知経路）の固定赤テスト。
// PR #491（#80 A1）合流後の最新 main 上で、未接続の契約が赤（表明失敗）に
// なることを固定する。接続の本番実装が済むとすべて緑へ転じる。
import assert from "node:assert/strict";
import { existsSync } from "node:fs";
import { mkdtemp, rm, writeFile } from "node:fs/promises";
import { createRequire } from "node:module";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { status } from "@grpc/grpc-js";
import { JSDOM } from "jsdom";
import { NextRequest } from "next/server";
import { GET as getActivityDocument } from "../../app/activity-document/route.ts";
import { GET as getActivityProjects } from "../../app/activity/projects/route.ts";
import { GET as getActivityChanges } from "../../app/api/activity/changes/v1/route.ts";
import { GET as getStateStream } from "../../app/api/state/route.ts";
import { BACKEND_ADDR_ENV, closeBackendClient } from "../../src/grpc/client.ts";
import { DashboardState } from "../../src/proto/taktdash.ts";
import { ACTIVITY_VIEWS_DB_ENV, ACTIVITY_VIEWS_ID_ENV } from "../../src/state/activity-views.ts";
import { createScreenId, withStreamTicket } from "../../src/state/stream-ticket.ts";
import { createMixedProjectionState } from "../support/fixtures.ts";
import { startTaktDashServer, type ServerBehavior } from "../support/grpc-server.ts";
import { activityFixture, QUESTION_TAIL } from "../support/issue-79-activity-fixtures.ts";

const AUTHORITY_PATH_ENV = "TAKTDASH_ACTIVITY_AUTHORITY_PATH";
const ACTIVITY_FRAME = 'data: {"v":1,"type":"activity-changed"}';

type AuthorityRecord = {
  version: 1;
  dashboardId: string;
  publisherId: string;
  publisherPid: number;
  generation: number;
  status: "applying" | "active";
  scope: string;
};

type SqliteDb = { prepare(sql: string): { get(): unknown }; close(): void };
const { DatabaseSync } = createRequire(import.meta.url)("../../src/state/activity-store.mjs") as {
  DatabaseSync: new (path: string, options?: { readOnly?: boolean }) => SqliteDb;
};

const authority = (overrides: Partial<AuthorityRecord> = {}): AuthorityRecord => ({
  version: 1,
  dashboardId: "dash-alpha",
  publisherId: "boot-1",
  publisherPid: process.pid,
  generation: 1,
  status: "active",
  scope: "scope-a",
  ...overrides,
});

const readFirstEvent = async (reader: ReadableStreamDefaultReader<Uint8Array>): Promise<string> => {
  const decoder = new TextDecoder();
  let buffer = "";
  while (!buffer.includes("\n\n")) {
    const { value, done } = await reader.read();
    if (done) throw new Error("イベントが届く前にストリームが終了しました");
    buffer += decoder.decode(value, { stream: true });
  }
  return buffer.slice(0, buffer.indexOf("\n\n"));
};

const waitUntil = async (predicate: () => boolean, timeoutMs = 1_500): Promise<boolean> => {
  const deadline = Date.now() + timeoutMs;
  while (!predicate() && Date.now() < deadline) {
    await new Promise((resolve) => setTimeout(resolve, 15));
  }
  return predicate();
};

const withEnv = async <T>(overrides: Record<string, string | undefined>, run: () => Promise<T>): Promise<T> => {
  await closeBackendClient();
  const previous = new Map<string, string | undefined>();
  for (const [key, value] of Object.entries(overrides)) {
    previous.set(key, process.env[key]);
    if (value === undefined) delete process.env[key];
    else process.env[key] = value;
  }
  try {
    return await run();
  } finally {
    await closeBackendClient();
    for (const [key, value] of previous) {
      if (value === undefined) delete process.env[key];
      else process.env[key] = value;
    }
  }
};

const writeAuthority = (path: string, record: AuthorityRecord): Promise<void> =>
  writeFile(path, JSON.stringify(record), "utf8");

const countStoredRecords = (dbPath: string): number => {
  if (!existsSync(dbPath)) return 0;
  const db = new DatabaseSync(dbPath, { readOnly: true });
  try {
    const row = db.prepare("SELECT COUNT(*) AS count FROM records").get() as { count: number };
    return row.count;
  } finally {
    db.close();
  }
};

const parseDocument = (html: string, url: string) => {
  const dom = new JSDOM(html, { url });
  const doc = dom.window.document;
  const rows = doc.querySelectorAll("ul.events > li.ev").length;
  const candidateNames = [...doc.querySelectorAll('input[type="checkbox"][name="pid"]')]
    .map((input) => (input as HTMLInputElement).labels?.[0]?.textContent ?? "")
    .sort();
  const text = (doc.body.textContent ?? "").replace(/\s+/g, " ").trim();
  const links = [...doc.querySelectorAll("a[href]")].map((a) => a.getAttribute("href") ?? "");
  const scripts = [...doc.querySelectorAll("script")].map((script) => script.textContent ?? "");
  dom.window.close();
  return { rows, candidateNames, text, links, scripts };
};

const extractViewRef = (links: readonly string[]): string => {
  for (const href of links) {
    if (!href.startsWith("/activity/projects?")) continue;
    const view = new URL(href, "http://localhost").searchParams.get("view");
    if (view !== null && view !== "") return view;
  }
  throw new Error("候補画面への view 参照が見つかりません");
};

test("#79 共有経路接続：/api/state から /api/activity/changes/v1 への同一画面切替で旧 WatchState を閉じる", async () => {
  const fixture = activityFixture("normal");
  let cancelledCount = 0;
  const server = await startTaktDashServer({
    watch: [fixture.state],
    holdWatchOpen: true,
    onWatchCancelled: () => { cancelledCount += 1; },
  });
  const screen = createScreenId();
  const stateAbort = new AbortController();
  const activityAbort = new AbortController();
  try {
    await withEnv({ [BACKEND_ADDR_ENV]: server.address }, async () => {
      const stateRes = await getStateStream(
        new NextRequest(withStreamTicket("http://localhost/api/state", { screen, attempt: 1 }), { signal: stateAbort.signal }),
      );
      assert.equal(stateRes.status, 200);
      const stateReader = stateRes.body!.getReader();
      await readFirstEvent(stateReader);

      const activityRes = getActivityChanges(
        new NextRequest(withStreamTicket("http://localhost/api/activity/changes/v1", { screen, attempt: 2 }), { signal: activityAbort.signal }),
      );
      assert.equal(activityRes.status, 200);
      const activityReader = activityRes.body!.getReader();
      const frame = await readFirstEvent(activityReader);
      assert.equal(frame, ACTIVITY_FRAME);
      assert.ok(!frame.includes(QUESTION_TAIL), "専用通知は問い合わせ本文を送らない");

      assert.equal(
        await waitUntil(() => cancelledCount >= 1),
        true,
        "同一 screen の新しい attempt で /api/activity/changes/v1 を開くと旧 /api/state の WatchState が閉じられる",
      );
      activityAbort.abort();
      await activityReader.cancel();
      stateAbort.abort();
      await stateReader.cancel();
    });
  } finally {
    await server.shutdown();
  }
});

test("#79 共有経路接続：/api/activity/changes/v1 から /api/state への切替で旧購読を閉じ A1 公開射影を維持する", async () => {
  const { state, marks } = createMixedProjectionState();
  let cancelledCount = 0;
  const server = await startTaktDashServer({
    watch: [state],
    holdWatchOpen: true,
    onWatchCancelled: () => { cancelledCount += 1; },
  });
  const screen = createScreenId();
  const activityAbort = new AbortController();
  const stateAbort = new AbortController();
  try {
    await withEnv({ [BACKEND_ADDR_ENV]: server.address }, async () => {
      const activityRes = getActivityChanges(
        new NextRequest(withStreamTicket("http://localhost/api/activity/changes/v1", { screen, attempt: 1 }), { signal: activityAbort.signal }),
      );
      assert.equal(activityRes.status, 200);
      const activityReader = activityRes.body!.getReader();
      const notice = await readFirstEvent(activityReader);
      assert.equal(notice, ACTIVITY_FRAME);
      for (const mark of marks) assert.ok(!notice.includes(mark), "専用通知は run の詳細本文を送らない");

      const stateRes = await getStateStream(
        new NextRequest(withStreamTicket("http://localhost/api/state", { screen, attempt: 2 }), { signal: stateAbort.signal }),
      );
      assert.equal(stateRes.status, 200);
      const stateReader = stateRes.body!.getReader();
      const payload = await readFirstEvent(stateReader);
      assert.ok(payload.startsWith("data: "));
      const restored = DashboardState.fromJSON(JSON.parse(payload.slice(6)));
      assert.equal(restored.runs[2]?.summary, marks[2], "保証済み run の公開要約を保つ");
      assert.equal(payload.includes(marks[0]!), false, "未保証 run の生文字列を /api/state に出さない");

      assert.equal(
        await waitUntil(() => cancelledCount >= 1),
        true,
        "同一 screen の新しい attempt で /api/state を開くと旧 /api/activity/changes/v1 の WatchState が閉じられる",
      );
      stateAbort.abort();
      await stateReader.cancel();
      activityAbort.abort();
      await activityReader.cancel();
    });
  } finally {
    await server.shutdown();
  }
});

test("#79 共有経路接続：経路をまたいだ古い attempt は HTTP 204 で拒否し WatchState を開かない", async () => {
  const fixture = activityFixture("normal");
  const server = await startTaktDashServer({ watch: [fixture.state], holdWatchOpen: true });
  try {
    await withEnv({ [BACKEND_ADDR_ENV]: server.address }, async () => {
      const screenA = createScreenId();
      const abortA = new AbortController();
      const activeState = await getStateStream(
        new NextRequest(withStreamTicket("http://localhost/api/state", { screen: screenA, attempt: 2 }), { signal: abortA.signal }),
      );
      const readerA = activeState.body!.getReader();
      await readFirstEvent(readerA);
      const watchesBeforeA = server.watchRequests.length;
      const staleActivity = getActivityChanges(
        new NextRequest(withStreamTicket("http://localhost/api/activity/changes/v1", { screen: screenA, attempt: 1 })),
      );
      assert.equal(staleActivity.status, 204, "通常経路に新しい試行があれば古い専用通知を 204 で拒否する");
      assert.equal(server.watchRequests.length, watchesBeforeA, "拒否した古い試行で WatchState を開かない");
      abortA.abort();
      await readerA.cancel();

      const screenB = createScreenId();
      const abortB = new AbortController();
      const activeActivity = getActivityChanges(
        new NextRequest(withStreamTicket("http://localhost/api/activity/changes/v1", { screen: screenB, attempt: 2 }), { signal: abortB.signal }),
      );
      const readerB = activeActivity.body!.getReader();
      await readFirstEvent(readerB);
      const watchesBeforeB = server.watchRequests.length;
      const staleState = await getStateStream(
        new NextRequest(withStreamTicket("http://localhost/api/state", { screen: screenB, attempt: 1 })),
      );
      assert.equal(staleState.status, 204, "専用通知に新しい試行があれば古い通常経路を 204 で拒否する");
      assert.equal(server.watchRequests.length, watchesBeforeB, "拒否した古い試行で WatchState を開かない");
      abortB.abort();
      await readerB.cancel();
    });
  } finally {
    await server.shutdown();
  }
});

test("#79 共有経路接続：専用通知のクライアントスクリプトは ticket（screen・attempt）と離脱時解放を備える", async () => {
  const fixture = activityFixture("normal");
  const server = await startTaktDashServer({ overview: fixture.state, activity: fixture.activity });
  const dir = await mkdtemp(join(tmpdir(), "issue79-connect-script-"));
  const authorityPath = join(dir, "activity-authority.json");
  try {
    await writeAuthority(authorityPath, authority());
    await withEnv(
      {
        [BACKEND_ADDR_ENV]: server.address,
        [ACTIVITY_VIEWS_DB_ENV]: join(dir, "activity-views.sqlite"),
        [ACTIVITY_VIEWS_ID_ENV]: undefined,
        [AUTHORITY_PATH_ENV]: authorityPath,
      },
      async () => {
        const res = await getActivityDocument(new Request("http://localhost/activity"));
        const script = parseDocument(await res.text(), "http://localhost/activity").scripts.join("\n");
        assert.match(script, /screen=/, "専用通知スクリプトが screen チケットを付与する");
        assert.match(script, /attempt=/, "専用通知スクリプトが attempt チケットを付与する");
        assert.match(script, /pagehide/, "画面離脱時に EventSource を閉じて購読を解放する");
      },
    );
  } finally {
    await server.shutdown();
    await rm(dir, { recursive: true, force: true });
  }
});

test("#79 権威接続：権威欠落・applying・停止済み発行者でフェイルクローズし DB へ保存しない", async () => {
  const fixture = activityFixture("normal");
  const server = await startTaktDashServer({ overview: fixture.state, activity: fixture.activity });
  const dir = await mkdtemp(join(tmpdir(), "issue79-connect-failclosed-"));
  const dbPath = join(dir, "activity-views.sqlite");
  const missingPath = join(dir, "missing-authority.json");
  const applyingPath = join(dir, "applying-authority.json");
  const deadPidPath = join(dir, "dead-authority.json");
  try {
    await writeAuthority(applyingPath, authority({ status: "applying" }));
    await writeAuthority(deadPidPath, authority({ publisherId: "boot-dead", publisherPid: 99_999_999 }));
    const cases = [
      ["権威ファイル欠落", missingPath],
      ["反映中（applying）", applyingPath],
      ["停止済み発行者（dead PID）", deadPidPath],
    ] as const;
    for (const [label, authorityPath] of cases) {
      await withEnv(
        {
          [BACKEND_ADDR_ENV]: server.address,
          [ACTIVITY_VIEWS_DB_ENV]: dbPath,
          [ACTIVITY_VIEWS_ID_ENV]: undefined,
          [AUTHORITY_PATH_ENV]: authorityPath,
        },
        async () => {
          const res = await getActivityDocument(new Request("http://localhost/activity?kind=inquiry&server=s1"));
          assert.equal(res.headers.get("cache-control"), "private, no-store");
          const parsed = parseDocument(await res.text(), "http://localhost/activity?kind=inquiry&server=s1");
          assert.match(parsed.text, /閲覧範囲を確認できません/, `${label} で閲覧範囲未確認の案内を出す`);
          assert.equal(parsed.rows, 0, `${label} でアクティビティ行を開示しない`);
          assert.equal(parsed.candidateNames.length, 0, `${label} で候補名を開示しない`);
          assert.equal(countStoredRecords(dbPath), 0, `${label} で専用 DB へ新規保存しない`);
        },
      );
    }
  } finally {
    await server.shutdown();
    await rm(dir, { recursive: true, force: true });
  }
});

test("#79 権威接続：別ダッシュボード・世代更新（A→B→A 含む）・範囲変更で旧 view 参照を未知参照と同一応答で拒否する", async () => {
  const fixture = activityFixture("normal");
  const server = await startTaktDashServer({ overview: fixture.state, activity: fixture.activity });
  const dir = await mkdtemp(join(tmpdir(), "issue79-connect-scope-"));
  const dbPath = join(dir, "activity-views.sqlite");
  const authorityPath = join(dir, "activity-authority.json");
  try {
    await writeAuthority(authorityPath, authority());
    await withEnv(
      {
        [BACKEND_ADDR_ENV]: server.address,
        [ACTIVITY_VIEWS_DB_ENV]: dbPath,
        [ACTIVITY_VIEWS_ID_ENV]: undefined,
        [AUTHORITY_PATH_ENV]: authorityPath,
      },
      async () => {
        const listRes = await getActivityDocument(new Request("http://localhost/activity"));
        const viewRef = extractViewRef(parseDocument(await listRes.text(), "http://localhost/activity").links);
        const transitions: readonly [string, AuthorityRecord][] = [
          ["別ダッシュボード ID", authority({ dashboardId: "dash-beta", publisherId: "boot-2" })],
          ["閲覧範囲縮小・世代 2", authority({ generation: 2, scope: "scope-b" })],
          ["A→B→A による世代 3（同一範囲名でも旧世代を拒否）", authority({ generation: 3, scope: "scope-a" })],
        ];
        for (const [label, nextAuthority] of transitions) {
          await writeAuthority(authorityPath, nextAuthority);
          const staleRes = await getActivityProjects(
            new Request(`http://localhost/activity/projects?view=${encodeURIComponent(viewRef)}`),
          );
          const unknownRes = await getActivityProjects(
            new Request("http://localhost/activity/projects?view=unknown-reference-token"),
          );
          const staleDoc = parseDocument(await staleRes.text(), "http://localhost/activity/projects");
          const unknownDoc = parseDocument(await unknownRes.text(), "http://localhost/activity/projects");
          assert.deepEqual(staleDoc.candidateNames, [], `${label} で旧参照から候補名を返さない`);
          assert.deepEqual(
            { status: staleRes.status, text: staleDoc.text, cache: staleRes.headers.get("cache-control") },
            { status: unknownRes.status, text: unknownDoc.text, cache: unknownRes.headers.get("cache-control") },
            `${label} は未知参照と同一の公開応答を返す`,
          );
        }
      },
    );
  } finally {
    await server.shutdown();
    await rm(dir, { recursive: true, force: true });
  }
});

test("#79 権威接続：設定世代の切替後に障害が起きても旧世代の控え（activity-copy・overview-copy）を開示しない", async () => {
  const fixture = activityFixture("normal");
  const behavior: ServerBehavior = { overview: fixture.state, activity: fixture.activity };
  const server = await startTaktDashServer(behavior);
  const dir = await mkdtemp(join(tmpdir(), "issue79-connect-copies-"));
  const dbPath = join(dir, "activity-views.sqlite");
  const authorityPath = join(dir, "activity-authority.json");
  try {
    await writeAuthority(authorityPath, authority());
    await withEnv(
      {
        [BACKEND_ADDR_ENV]: server.address,
        [ACTIVITY_VIEWS_DB_ENV]: dbPath,
        [ACTIVITY_VIEWS_ID_ENV]: undefined,
        [AUTHORITY_PATH_ENV]: authorityPath,
      },
      async () => {
        const initialRes = await getActivityDocument(new Request("http://localhost/activity"));
        assert.ok(parseDocument(await initialRes.text(), "http://localhost/activity").rows > 0);

        await writeAuthority(authorityPath, authority({ generation: 2, scope: "scope-b" }));
        const unavailable = { code: status.UNAVAILABLE, details: "backend unavailable" };
        behavior.overview = unavailable;
        behavior.activity = unavailable;

        const nextRes = await getActivityDocument(new Request("http://localhost/activity"));
        assert.equal(
          parseDocument(await nextRes.text(), "http://localhost/activity").rows,
          0,
          "世代 2 の障害時に世代 1 の控え行を開示しない",
        );
      },
    );
  } finally {
    await server.shutdown();
    await rm(dir, { recursive: true, force: true });
  }
});
