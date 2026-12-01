// アクティビティ文書サーバー（data・selection・page）と関連ルートの単体テスト（#79）。
import assert from "node:assert/strict";
import { mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { status } from "@grpc/grpc-js";
import { NextRequest } from "next/server";
import { GET as getActivityDocument } from "../../app/activity-document/route.ts";
import { GET as getActivityProjects } from "../../app/activity/projects/route.ts";
import { GET as getActivityChanges, HEAD as headActivityChanges } from "../../app/api/activity/changes/v1/route.ts";
import { BACKEND_ADDR_ENV, closeBackendClient } from "../../src/grpc/client.ts";
import { ActivityKind, type GetActivityResponse } from "../../src/proto/taktdash.ts";
import { ACTIVITY_AUTHORITY_PATH_ENV, readActivityAuthority } from "../../src/server/activity-authority.ts";
import { buildSnapshot, loadActivityInputs, savePartialCopies } from "../../src/server/activity-document-data.ts";
import { renderActivityPage } from "../../src/server/activity-document-page.ts";
import {
  buildFilter,
  buildOpenParams,
  buildPickerOptions,
  buildPickerParams,
  foldLargeSelection,
  listingUrl,
  pickerHref,
  readActivityQuery,
  resolveSelection,
} from "../../src/server/activity-document-selection.ts";
import { projectPid } from "../../src/state/activity.ts";
import {
  ACTIVITY_VIEWS_DB_ENV,
  ACTIVITY_VIEWS_ID_ENV,
  readActivityCopy,
  readOverviewCopy,
  storeSelection,
} from "../../src/state/activity-views.ts";
import { createScreenId, withStreamTicket } from "../../src/state/stream-ticket.ts";
import { createActivityResponse, createDashboardState, NOW } from "../support/fixtures.ts";
import { startTaktDashServer, type ServerBehavior } from "../support/grpc-server.ts";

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

const writeValidAuthority = (path: string, generation = 1, scope = "scope-a") =>
  writeFile(
    path,
    JSON.stringify({
      version: 1,
      dashboardId: "dash-server-unit",
      publisherId: "boot-server-unit",
      publisherPid: process.pid,
      generation,
      status: "active",
      scope,
    }),
    "utf8",
  );

const multiProjectActivity = (count: number): GetActivityResponse => ({
  ...createActivityResponse(),
  events: Array.from({ length: count }, (_, index) => ({
    occurredAt: new Date(NOW.getTime() - index * 1000),
    kind: ActivityKind.ACTIVITY_KIND_INQUIRY,
    serverId: index === 0 ? "" : "s1",
    project: `proj-${index + 1}`,
    body: `出来事 ${index + 1}`,
  })),
});

test("activity-document-selection はクエリ解析・選択解決・大量選択の畳み込み・候補構築を行う", async () => {
  const dir = await mkdtemp(join(tmpdir(), "activity-selection-unit-"));
  const dbPath = join(dir, "activity-views.sqlite");
  try {
    await withEnv({ [ACTIVITY_VIEWS_DB_ENV]: dbPath, [ACTIVITY_VIEWS_ID_ENV]: undefined }, async () => {
      const params = new URLSearchParams([
        ["kind", "inquiry"],
        ["kind", "inquiry"],
        ["server", ""],
        ["server", "s1"],
        ["project", "proj-1"],
        ["pid", projectPid("proj-2")],
        ["ignored", "x"],
      ]);
      const query = readActivityQuery(params);
      assert.deepEqual(query.kind, ["inquiry"]);
      assert.deepEqual(query.server, ["", "s1"]);
      assert.equal(readActivityQuery(new URLSearchParams()).server, undefined);

      const snapshot = buildSnapshot(multiProjectActivity(8), new Map([["s1", "Mac mini"]]));
      assert.equal(snapshot.projects.length, 8);
      assert.equal(snapshot.servers[0]?.name, "taktDash");
      const candidateByPid = new Map(snapshot.projects.map((p) => [p.pid, p]));

      const scope = JSON.stringify([1, "dash", 1, "scope"]);
      const selRef = storeSelection(scope, {
        namesByPid: { [projectPid("proj-1")]: "proj-1" },
        extraNames: ["legacy-proj"],
      });
      const resolved = resolveSelection(
        scope,
        { ...query, selRef },
        candidateByPid,
        new URLSearchParams({ sel: selRef }),
      );
      assert.equal(resolved.lost, false);
      assert.equal(resolved.selectionRefForForm, selRef);
      assert.ok(resolved.selectedNames.has("proj-1"));
      assert.ok(resolved.selectedNames.has("legacy-proj"));
      assert.ok(resolved.selectedNames.has("proj-2"));

      const lost = resolveSelection(scope, { ...query, selRef: "missing" }, candidateByPid, new URLSearchParams());
      assert.equal(lost.lost, true);
      const selost = resolveSelection(scope, query, candidateByPid, new URLSearchParams({ selost: "1" }));
      assert.equal(selost.lost, true);

      const manyPids = snapshot.projects.slice(0, 7).map((p) => p.pid);
      const folded = foldLargeSelection(scope, { ...query, pidParams: manyPids }, candidateByPid);
      assert.equal(folded.failed, false);
      assert.match(folded.location ?? "", /^\/activity\?.*sel=/);
      assert.deepEqual(foldLargeSelection(scope, query, candidateByPid), { failed: false });

      const filter = buildFilter(query, resolved.selectedNames);
      assert.deepEqual(filter.kind, ["inquiry"]);
      assert.deepEqual(filter.server, ["", "s1"]);
      assert.ok((filter.project ?? []).includes("proj-2"));

      const options = buildPickerOptions(
        { ...query, pidParams: [projectPid("proj-2"), "unknown-pid"] },
        snapshot,
        candidateByPid,
        new Set(["proj-2"]),
        undefined,
      );
      assert.equal(options.length, 6);
      assert.equal(options[0]?.checked, true);
      assert.equal(options.some((o) => o.pid === "unknown-pid" && o.checked), true);
      assert.deepEqual(buildPickerOptions(query, snapshot, candidateByPid, new Set(["proj-2"]), selRef), []);

      assert.equal(listingUrl(new URLSearchParams()), "/activity");
      assert.equal(pickerHref(buildPickerParams(query, "snap-1", resolved.selectedPids, selRef)).startsWith("/activity/projects?view=snap-1"), true);
      assert.equal(buildOpenParams(params, undefined), "");
      assert.match(buildOpenParams(params, "snap-1"), /^view=snap-1&kind=inquiry/);
    });
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
});

test("activity-document-data は両成功・片側失敗・両方失敗の控え保存と復元を扱う", async () => {
  const behavior: ServerBehavior = {
    overview: createDashboardState(),
    activity: multiProjectActivity(2),
  };
  const server = await startTaktDashServer(behavior);
  const dir = await mkdtemp(join(tmpdir(), "activity-data-unit-"));
  const dbPath = join(dir, "activity-views.sqlite");
  const scope = JSON.stringify([1, "dash-data", 1, "scope-a"]);
  try {
    await withEnv(
      { [BACKEND_ADDR_ENV]: server.address, [ACTIVITY_VIEWS_DB_ENV]: dbPath, [ACTIVITY_VIEWS_ID_ENV]: undefined },
      async () => {
        const both = await loadActivityInputs(scope, NOW);
        assert.equal(both.bothFresh, true);
        assert.equal(both.situation, undefined);
        savePartialCopies(scope, both, NOW);

        const unavailable = { code: status.UNAVAILABLE, details: "down" };
        behavior.activity = unavailable;
        const onlyOverview = await loadActivityInputs(scope, NOW);
        assert.equal(onlyOverview.overviewOk, true);
        assert.equal(onlyOverview.activityOk, false);
        savePartialCopies(scope, onlyOverview, NOW);
        assert.ok(readOverviewCopy(scope) !== undefined);

        behavior.overview = unavailable;
        behavior.activity = multiProjectActivity(2);
        const onlyActivity = await loadActivityInputs(scope, NOW);
        assert.equal(onlyActivity.overviewOk, false);
        assert.equal(onlyActivity.activityOk, true);
        assert.equal(onlyActivity.snapshotLoaded, true);
        savePartialCopies(scope, onlyActivity, NOW);
        assert.ok(readActivityCopy(scope) !== undefined);

        behavior.activity = unavailable;
        const bothFailed = await loadActivityInputs(scope, new Date(NOW.getTime() + 60_000));
        assert.equal(bothFailed.bothFresh, false);
        assert.ok(bothFailed.response !== undefined);
        assert.equal(bothFailed.readAt.toISOString(), NOW.toISOString());
      },
    );
  } finally {
    await server.shutdown();
    await rm(dir, { recursive: true, force: true });
  }
});

test("renderActivityPage とルート群は正常描画・303畳み込み・選択喪失・不通・2点再照合不一致を処理する", async () => {
  const behavior: ServerBehavior = {
    overview: createDashboardState(),
    activity: multiProjectActivity(8),
    watch: [createDashboardState()],
    holdWatchOpen: true,
  };
  const server = await startTaktDashServer(behavior);
  const dir = await mkdtemp(join(tmpdir(), "activity-page-unit-"));
  const dbPath = join(dir, "activity-views.sqlite");
  const authorityPath = join(dir, "activity-authority.json");
  try {
    await writeValidAuthority(authorityPath, 1, "scope-a");
    await withEnv(
      {
        [BACKEND_ADDR_ENV]: server.address,
        [ACTIVITY_VIEWS_DB_ENV]: dbPath,
        [ACTIVITY_VIEWS_ID_ENV]: undefined,
        [ACTIVITY_AUTHORITY_PATH_ENV]: authorityPath,
      },
      async () => {
        const verified = readActivityAuthority()!;
        const okRes = await renderActivityPage(verified, new URLSearchParams(), NOW);
        assert.equal(okRes.status, 200);
        const okHtml = await okRes.text();
        assert.match(okHtml, /アクティビティ/);
        assert.match(okHtml, /\/api\/activity\/changes\/v1/);

        // 7件以上の pid は 303 で選択集合参照へ畳む
        const manyPids = new URLSearchParams();
        for (let i = 1; i <= 7; i += 1) manyPids.append("pid", projectPid(`proj-${i}`));
        const redirectRes = await renderActivityPage(verified, manyPids, NOW);
        assert.equal(redirectRes.status, 303);
        assert.match(redirectRes.headers.get("location") ?? "", /^\/activity\?sel=/);

        // 選択集合喪失時は選び直し案内を返す
        const lostRes = await renderActivityPage(verified, new URLSearchParams({ sel: "unknown-sel" }), NOW);
        assert.equal(lostRes.status, 200);
        const lostHtml = await lostRes.text();
        assert.match(lostHtml, /以前の選択を復元できません/);
        assert.match(lostHtml, /プロジェクトを選び直す/);

        // 取得後に権威世代が変わっていたら 2 点再照合でフェイルクローズする
        await writeValidAuthority(authorityPath, 2, "scope-b");
        const staleAuthRes = await renderActivityPage(verified, new URLSearchParams({ kind: "inquiry" }), NOW);
        const staleAuthHtml = await staleAuthRes.text();
        assert.match(staleAuthHtml, /閲覧範囲を確認できません/);

        // ルート経由の一覧・候補（有効/未知）・不通案内・専用通知 HEAD/GET
        await writeValidAuthority(authorityPath, 2, "scope-b");
        const docRes = await getActivityDocument(new Request("http://localhost/activity"));
        assert.equal(docRes.status, 200);
        const docHtml = await docRes.text();
        const viewMatch = docHtml.match(/\/activity\/projects\?view=([^"&]+)/);
        assert.ok(viewMatch?.[1]);
        const projRes = await getActivityProjects(
          new Request(`http://localhost/activity/projects?view=${viewMatch[1]}`),
        );
        assert.match(await projRes.text(), /proj-1/);
        const unknownProjRes = await getActivityProjects(
          new Request("http://localhost/activity/projects?view=unknown-view"),
        );
        assert.doesNotMatch(await unknownProjRes.text(), /proj-1/);

        // 控えの無い新世代で両方失敗すると不通案内になる
        await writeValidAuthority(authorityPath, 3, "scope-c");
        const unavailable = { code: status.UNAVAILABLE, details: "offline" };
        behavior.overview = unavailable;
        behavior.activity = unavailable;
        const offlineRes = await renderActivityPage(readActivityAuthority()!, new URLSearchParams(), NOW);
        assert.match(await offlineRes.text(), /接続できません/);

        // 専用通知の HEAD と GET
        const headRes = headActivityChanges();
        assert.equal(headRes.status, 200);
        const abort = new AbortController();
        const changesRes = getActivityChanges(
          new NextRequest(
            withStreamTicket("http://localhost/api/activity/changes/v1", { screen: createScreenId(), attempt: 1 }),
            { signal: abort.signal },
          ),
        );
        assert.equal(changesRes.status, 200);
        abort.abort();
        await changesRes.body?.cancel();
      },
    );
  } finally {
    await server.shutdown();
    await rm(dir, { recursive: true, force: true });
  }
});
