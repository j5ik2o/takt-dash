import { buildMockState, RUN_SLUG } from "../support/fixture";
import { startStack } from "../support/stack";
import { expect, test } from "../support/test";

test("A1 遠隔末尾未確認の間はログに直前の成功時刻を表示する", async ({ page }) => {
  const start = Date.now();
  const historical = "2025-01-01T00:00:00Z";
  const row = (index: number) => ({
    index, iteration: index + 1, step: "plan", status: "done",
    timestamp: index === 0 ? historical : "2025-01-01T00:01:00Z",
  });
  const run = {
    runSlug: RUN_SLUG, status: "running", workflow: "e2e", currentStep: "plan", stepLogs: [row(0)],
  };
  const stack = await startStack({
    mockState: () => ({
      ...buildMockState(new Date(historical)),
      boundedStepLogs: {},
      runs: { [RUN_SLUG]: run },
    }),
  });
  try {
    const updates = `/api/runs/${RUN_SLUG}/updates`;
    const probe = await fetch(`${stack.webUrl}${updates}?record_version=1`);
    expect(probe.status).toBe(200);
    expect((await probe.json()).recordVersion, "成功時刻を調べる前に遠隔 v1 を確認する").toBe(1);

    // The log clock has minute precision. Place distinct acquisition instants in
    // distinct display minutes without waiting for a minute boundary. Preserve the
    // identity of server timestamps across replies; never advance a cached timestamp.
    const success = "2035-04-01T01:10:00.000Z";
    const failure = "2035-04-01T02:20:00.000Z";
    const recovery = "2035-04-01T03:30:00.000Z";
    let faultAt = Infinity;
    let restoredAt = Infinity;
    const cacheClock = (_key: string, value: unknown) => {
      if (typeof value !== "string" || !/^\d{4}-\d\d-\d\dT/.test(value)) return value;
      const at = Date.parse(value);
      if (!Number.isFinite(at) || at < start || at > Date.now() + 1_000) return value;
      if (at >= restoredAt) return recovery;
      return at >= faultAt ? failure : success;
    };
    await page.clock.setFixedTime(new Date(success));
    await page.route((url) => url.pathname === updates, async (route) => {
      const reply = await route.fetch();
      const headers = { ...reply.headers() };
      delete headers["content-length"];
      delete headers["content-encoding"];
      await route.fulfill({ status: reply.status(), headers, body: JSON.stringify(await reply.json(), cacheClock) });
    });
    await page.goto(`${stack.webUrl}/runs/${RUN_SLUG}`);
    const log = page.getByRole("region", { name: /ログ/ });
    await expect(log).toContainText("10:10");
    await expect(log).toContainText("09:00");
    faultAt = Date.now();
    await page.clock.setFixedTime(new Date(failure));
    await stack.updateState((state) => ({
      ...state,
      // The only array entry has index zero; its declared offset is invalid
      // for both the overlap read and the one-item confirmation at zero.
      boundedStepLogs: { atOffset: { 0: { page: { offset: 7 } } } },
    }));
    await expect(log).toContainText("末尾未確認", { timeout: 45_000 });
    await expect(log).toContainText("10:10");
    await expect(log).toContainText("09:00");
    restoredAt = Date.now();
    await page.clock.setFixedTime(new Date(recovery));
    await stack.updateState((state) => ({
      ...state, boundedStepLogs: {}, runs: { [RUN_SLUG]: { ...run, stepLogs: [row(0), row(1)] } },
    }));
    await expect(log).toContainText("09:01", { timeout: 45_000 });
    await expect(log).toContainText("12:30");
    await expect(log).not.toContainText("末尾未確認");
  } finally {
    await page.unrouteAll({ behavior: "wait" });
    await stack.stop();
  }
});
