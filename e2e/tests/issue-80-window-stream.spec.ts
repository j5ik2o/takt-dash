// Only the updates response is scripted. LiveRunLog performs its real fetch,
// cursor negotiation, polling and rendering in the browser.
import type { Page, Route } from "@playwright/test";
import { RUN_SLUG } from "../support/fixture";
import { expect, test } from "../support/test";

const omittedText = "これより古い記録は省略しています";
const base = { runSlug: RUN_SLUG, publicProjectionVersion: 1 };

function record(sequence: number, step: string, source: "body" | "session" = "body") {
  const value = {
    sequence, source, filename: source === "body" ? "run.jsonl" : "session.jsonl",
    kind: source === "body" ? "step_complete" : "provider_event", step, redactedJson: "{}", wireSize: 0,
  };
  while (value.wireSize !== Buffer.byteLength(JSON.stringify(value)) + 1) {
    value.wireSize = Buffer.byteLength(JSON.stringify(value)) + 1;
  }
  return value;
}

async function reply(route: Route, data: object) {
  await route.fulfill({ json: { ...base, ...data } });
}

function position(route: Route) {
  const query = new URL(route.request().url()).searchParams;
  return [query.get("record_version") ?? "0", query.get("epoch"), query.get("after")];
}

async function openStream(page: Page, webUrl: string) {
  const pending: Route[] = [];
  await page.clock.install();
  await page.route(url => url.pathname === `/api/runs/${RUN_SLUG}/updates`, route => { pending.push(route); });
  const next = async () => {
    await expect.poll(() => pending.length, { message: "次の updates 要求" }).toBeGreaterThan(0);
    return pending.shift()!;
  };
  await page.goto(`${webUrl}/runs/${RUN_SLUG}`);
  const first = await next();
  expect(position(first)).toEqual(["1", null, null]);
  await reply(first, {
    recordVersion: 1, epoch: 7, reset: true, oldestSequence: 3, nextSequence: 4,
    historyOmitted: true, records: [record(3, "plan"), record(4, "implement")],
  });
  const log = page.getByRole("region", { name: /ログ/ });
  const rows = log.getByRole("list", { name: "ログの行" }).getByRole("listitem");
  const omitted = log.getByText(omittedText, { exact: false });
  const second = await next();
  expect(position(second)).toEqual(["1", "7", "4"]);
  await expect(rows).toHaveCount(2);
  await expect(rows.nth(0)).toContainText("plan");
  await expect(rows.nth(1)).toContainText("implement");
  await expect(omitted).toBeVisible();
  return { second, next, log, rows, omitted, pending };
}

const delta = { recordVersion: 1, epoch: 7, oldestSequence: 3, historyOmitted: true };
const invalidReplies = [
  ["差分の穴", { ...delta, nextSequence: 6, records: [record(6, "review")] }],
  ["空差分の位置飛び", { ...delta, nextSequence: 6, records: [] }],
  ["非空差分の next 欠落", { ...delta, records: [record(5, "review")] }],
  ["201 件の reset", {
    recordVersion: 1, epoch: 8, reset: true, oldestSequence: 1, nextSequence: 201,
    records: Array.from({ length: 201 }, (_, i) => record(i + 1, "review")),
  }],
] as const;

for (const [label, invalid] of invalidReplies) {
  test(`A1 ${label}では確定した窓を保ち、位置なし reset で行と位置と省略を揃える`, async ({ page, stack }) => {
    const { second, next, log, rows, omitted } = await openStream(page, stack.webUrl);
    // A subsequent fetch exposes its committed cursor. Observe DOM commits too,
    // so replacing rows before their omission notice cannot pass between polls.
    const view = await log.evaluateHandle((region, notice) => {
      const samples: { count: number; omitted: boolean }[] = [];
      const observe = () => samples.push({
        count: region.querySelectorAll('[aria-label="ログの行"] li').length,
        omitted: (region as HTMLElement).innerText.includes(notice),
      });
      const observer = new MutationObserver(observe);
      observer.observe(region, { subtree: true, childList: true, characterData: true, attributes: true });
      observe();
      return { samples, observer };
    }, omittedText);
    await reply(second, invalid);
    const retry = await next();
    expect.soft(position(retry)).toEqual(["1", null, null]);
    expect.soft(await rows.count()).toBe(2);
    expect.soft((await rows.allInnerTexts()).some(row => row.includes("review"))).toBe(false);
    expect.soft(await omitted.isVisible()).toBe(true);
    await reply(retry, { recordVersion: 1, epoch: 9, reset: true, oldestSequence: 1, nextSequence: 1, records: [record(1, "review")] });
    const confirmed = await next();
    expect(position(confirmed)).toEqual(["1", "9", "1"]);
    expect(await rows.count()).toBe(1);
    await expect(rows.first()).toContainText("review");
    expect.soft(await omitted.isVisible()).toBe(false);
    const samples = await view.evaluate(({ samples, observer }) => {
      observer.disconnect();
      return samples;
    });
    expect.soft(samples).toContainEqual({ count: 1, omitted: false });
    expect.soft(samples.every(s => (s.count === 2 && s.omitted) || (s.count === 1 && !s.omitted)), "行と省略注記を同時に確定").toBe(true);
  });
}

test("A1 セッション200件の確定差分は本体200行を押し出し、省略を表示する", async ({ page, stack }) => {
  const { second, next, rows, omitted } = await openStream(page, stack.webUrl);
  const body = Array.from({ length: 200 }, (_, i) => record(i + 1, "plan"));
  const sessions = Array.from({ length: 200 }, (_, i) => record(i + 201, "plan", "session"));
  expect([...body, ...sessions].reduce((sum, row) => sum + row.wireSize, 0)).toBeLessThan(508 * 1024);

  await reply(second, { recordVersion: 1, epoch: 8, reset: true, oldestSequence: 1, nextSequence: 200, records: body });
  const afterBody = await next();
  expect(position(afterBody)).toEqual(["1", "8", "200"]);
  await expect(rows).toHaveCount(200);
  await expect(omitted).toBeHidden();

  await reply(afterBody, {
    recordVersion: 1, epoch: 8, oldestSequence: 201, nextSequence: 400, historyOmitted: true, records: sessions,
  });
  expect(position(await next())).toEqual(["1", "8", "400"]);
  await expect(omitted).toBeVisible();
  expect(await rows.count()).toBe(0);
});

test("A1 空 reset と空差分では省略された next を 0 に戻して同じ空窓を保つ", async ({ page, stack }) => {
  const { second, next, rows, omitted } = await openStream(page, stack.webUrl);
  await reply(second, { recordVersion: 1, epoch: 8, reset: true, oldestSequence: 1 });
  const afterReset = await next();
  expect.soft(position(afterReset)).toEqual(["1", "8", "0"]);
  expect.soft(await rows.count()).toBe(0);
  expect.soft(await omitted.isVisible()).toBe(false);
  await reply(afterReset, { recordVersion: 1, epoch: 8, oldestSequence: 1 });
  expect.soft(position(await next())).toEqual(["1", "8", "0"]);
  expect.soft(await rows.count()).toBe(0);
  expect.soft(await omitted.isVisible()).toBe(false);
});

test("A1 v1 から v0 に戻るときは旧位置への応答を捨て、位置なしで読んだ行へ切り替える", async ({ page, stack }) => {
  const { second, next, rows, omitted } = await openStream(page, stack.webUrl);
  await reply(second, { epoch: 12, reset: true, lines: [{ sequence: 3, text: "discard this transition" }] });
  const retry = await next();
  // A v1-capable client can still advertise its capability to a v0-only backend.
  expect.soft(position(retry).slice(1)).toEqual([null, null]);
  expect.soft(await rows.count()).toBe(2);
  expect.soft((await rows.allInnerTexts()).join(" ")).toContain("implement");
  expect.soft((await rows.allInnerTexts()).join(" ")).not.toContain("discard this transition");
  expect.soft(await omitted.isVisible()).toBe(true);
  await reply(retry, { epoch: 12, reset: true, lines: [{ sequence: 5, text: "verified legacy row" }] });
  const confirmed = await next();
  expect(position(confirmed).slice(1)).toEqual(["12", "5"]);
  await expect(rows).toHaveCount(1);
  await expect(rows.first()).toHaveText("verified legacy row");
  expect.soft(await omitted.isVisible()).toBe(false);
});

test("A1 未知版は位置なし v0 で一度問い合わせ、再度未知なら確認済みの窓を残して停止する", async ({ page, stack }) => {
  const { second, next, rows, omitted, log, pending } = await openStream(page, stack.webUrl);
  await reply(second, { recordVersion: 77, epoch: 42, reset: true, nextSequence: 1, records: [record(1, "review")] });
  const retry = await next();
  expect.soft(position(retry)).toEqual(["0", null, null]);
  expect.soft(await rows.count()).toBe(2);
  expect.soft(await omitted.isVisible()).toBe(true);
  await reply(retry, { recordVersion: 77, epoch: 42, reset: true, nextSequence: 1, records: [record(1, "review")] });
  await expect.soft(log.getByText(/非対応|対応していません/)).toBeVisible({ timeout: 2000 });
  await page.clock.runFor(3000);
  expect.soft(pending.length, "版非対応の確定後の自動照会").toBe(0);
  expect.soft(await rows.count()).toBe(2);
  expect.soft((await rows.allInnerTexts()).join(" ")).toContain("implement");
  expect.soft(await omitted.isVisible()).toBe(true);
});

test("A1 旧 BFF の未保証 v0 応答を受けたブラウザーは行数・位置・活動件数を保って固定表示する", async ({ page, stack }) => {
  const marks = ["First", "Second", "Tool"].map(part => ["OldBff", part, "Sample"].join(""));
  const calls: Route[] = [];
  await page.route(url => url.pathname === `/api/runs/${RUN_SLUG}/updates`, async route => {
    calls.push(route);
    if (calls.length === 1) {
      await route.fulfill({ json: {
        runSlug: RUN_SLUG, reset: true, epoch: 9,
        lines: [{ sequence: 11, text: marks[0] }, { sequence: 12, text: marks[1] }],
        activity: { latestTool: marks[2], toolUseCount: 17, updatedAt: "2026-11-13T09:12:00Z" },
      } });
    }
  });
  await page.goto(`${stack.webUrl}/runs/${RUN_SLUG}`);
  await expect.poll(() => calls.length).toBeGreaterThanOrEqual(2);
  expect(position(calls[1]!).slice(1)).toEqual(["9", "12"]);
  const log = page.getByRole("region", { name: /ログ/ });
  await expect(log.getByRole("list", { name: "ログの行" }).getByRole("listitem")).toHaveCount(2);
  await expect(log).toContainText("17 件");
  const rendered = await log.textContent() ?? "";
  expect(marks.map(mark => rendered.includes(mark)), "未保証の行と道具名の表示").toEqual([false, false, false]);
});

const legacyActivity = {
  latestTool: "Read", toolUseCount: 20, updatedAt: "2026-11-13T09:12:00Z",
};
const legacyPosition = ["0", "11", "20"];
const positionlessV1 = ["1", null, null];
const legacyReset = { reset: true, lines: [{ sequence: 20, text: "confirmed legacy row" }] };

async function openLegacyStream(page: Page, webUrl: string, initialWindow: Partial<typeof legacyReset> = legacyReset) {
  const pending: Route[] = [];
  await page.clock.install();
  await page.clock.pauseAt(await page.evaluate(() => Date.now() + 1000));
  await page.route(url => url.pathname === `/api/runs/${RUN_SLUG}/updates`, route => { pending.push(route); });

  const next = async () => {
    await expect.poll(async () => {
      if (pending.length === 0) await page.clock.runFor(1000);
      return pending.length;
    }, { message: "次の updates 要求" }).toBeGreaterThan(0);
    return pending.shift()!;
  };
  await page.goto(`${webUrl}/runs/${RUN_SLUG}`);
  const first = await next();
  expect(position(first)).toEqual(positionlessV1);
  await reply(first, { epoch: 11, activity: legacyActivity, ...initialWindow });
  const log = page.getByRole("region", { name: /ログ/ });
  const rows = log.getByRole("list", { name: "ログの行" }).getByRole("listitem");
  if (initialWindow.lines !== undefined) {
    await expect(rows).toHaveText(initialWindow.lines.map(line => line.text));
  }
  await expect(log.getByText(/道具の呼び出しは 20 件/)).toBeVisible();
  return { next, log, rows };
}

async function waitForV1Probe(next: () => Promise<Route>, ordinaryPosition: (string | null)[] = legacyPosition) {
  let request = await next();
  expect(position(request)).toEqual(ordinaryPosition);
  // v1 を探る周期は契約に含まれないため、旧版の通常取得に応答しながら探りを待つ。
  while (position(request)[0] === "0") {
    expect(position(request)).toEqual(ordinaryPosition);
    await reply(request, { epoch: 11, activity: legacyActivity });
    request = await next();
  }
  expect(position(request)).toEqual(positionlessV1);
  return request;
}

async function waitForV1ResetRequest(next: () => Promise<Route>) {
  const probe = await waitForV1Probe(next);
  await reply(probe, { recordVersion: 1, epoch: 17, tailUnconfirmed: true });
  const request = await next();
  expect(position(request)).toEqual(positionlessV1);
  return request;
}

async function expectNoMoreUpdates(page: Page) {
  const another = page.waitForRequest(
    request => new URL(request.url()).pathname === `/api/runs/${RUN_SLUG}/updates`,
    { timeout: 1000 },
  ).then(() => true, () => false);
  await page.clock.runFor(3000);
  expect.soft(await another, "確定後は自動取得を停止する").toBe(false);
}

for (const duringProbe of [false, true]) {
  test(`A1 ${duringProbe ? "v1 探索中" : "v0 通常取得中"}の版なし logsRemoved で行を消して取得を止める`, async ({ page, stack }) => {
    const { next, log, rows } = await openLegacyStream(page, stack.webUrl);
    const request = duringProbe ? await waitForV1Probe(next) : await next();
    const expectedPosition = duringProbe ? positionlessV1 : legacyPosition;
    expect(position(request)).toEqual(expectedPosition);
    await reply(request, { logsRemoved: true });
    await expect.soft(log.getByText(/ログは残っていません/)).toBeVisible({ timeout: 2000 });
    expect.soft(await rows.count(), "削除後に残る行").toBe(0);
    await expectNoMoreUpdates(page);
  });
}

test("A1 v0 の位置が未確定のときも差分行より版なし logsRemoved を優先して表示と取得を止める", async ({ page, stack }) => {
  // 空の v0 応答で旧版を確定する。初期表示の行は残るが、続きの位置は得られない。
  const { next, log, rows } = await openLegacyStream(page, stack.webUrl, {});
  const probe = await waitForV1Probe(next, ["0", null, null]);
  await expect(rows.first()).toBeVisible();
  await reply(probe, {
    epoch: 11, logsRemoved: true, lines: [{ sequence: 21, text: "unapplied legacy delta" }],
  });
  await expect.soft(log.getByText(/ログは残っていません/)).toBeVisible({ timeout: 2000 });
  expect.soft(await rows.count(), "削除後に残る行").toBe(0);
  await expectNoMoreUpdates(page);
});

test("A1 v1 切替待ちで未知版を受けたら位置なし v0 を一度だけ試し、再度未知なら確定表示を保って止まる", async ({ page, stack }) => {
  const { next, log, rows } = await openLegacyStream(page, stack.webUrl);
  const request = await waitForV1ResetRequest(next);
  const unknown = { recordVersion: 9, epoch: 17, activity: { latestTool: "Write", toolUseCount: 99 } };
  await reply(request, unknown);

  const fallback = await next();
  expect.soft(position(fallback), "未知版の次は位置なし v0").toEqual(["0", null, null]);
  await expect(rows).toHaveText(["confirmed legacy row"]);
  await expect(log.getByText(/道具の呼び出しは 20 件/)).toBeVisible();

  await reply(fallback, unknown);
  await expect(log.getByText(/対応していません/)).toBeVisible();
  await expect(rows).toHaveText(["confirmed legacy row"]);
  await expect(log.getByText(/道具の呼び出しは 20 件/)).toBeVisible();
  await expectNoMoreUpdates(page);
});

test("A1 v1 切替待ちの不正な空 reset は確定表示を変えず、正規 reset だけを採用する", async ({ page, stack }) => {
  const { next, log, rows } = await openLegacyStream(page, stack.webUrl);
  const request = await waitForV1ResetRequest(next);
  const confirmedText = await log.innerText();
  const lastSuccessAt = "2026-11-13T09:14:00Z";
  await reply(request, {
    recordVersion: 1, epoch: 17, reset: true, oldestSequence: 1, nextSequence: 9,
    activity: { latestTool: "Write", toolUseCount: 99 }, historyOmitted: true, lastSuccessAt,
  });

  const retry = await next();
  expect(position(retry)).toEqual(positionlessV1);
  expect.soft(await log.innerText(), "不正な空 reset 後の行・活動・鮮度・省略表示").toBe(confirmedText);

  await reply(retry, {
    recordVersion: 1, epoch: 17, reset: true, oldestSequence: 1, nextSequence: 1,
    records: [record(1, "confirmed-new-record")],
    activity: { latestTool: "Write", toolUseCount: 8 }, lastSuccessAt,
  });
  expect(position(await next())).toEqual(["1", "17", "1"]);
  await expect(rows).toHaveCount(1);
  await expect(rows.first()).toContainText("confirmed-new-record");
  await expect(log.getByText(/道具の呼び出しは 8 件/)).toBeVisible();
  await expect(log.getByText(/最後に取得できたのは/)).toBeVisible();
});
