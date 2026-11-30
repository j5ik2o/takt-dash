import { mkdir, readFile, unlink, writeFile } from "node:fs/promises";
import path from "node:path";
import { RUN_SLUG } from "../support/fixture";
import { expect, test } from "../support/test";

test("A1 レポートは初回も旧詳細控えからも表示用の別名で明示取得する", async ({ browser, isolatedStack: stack }) => {
  const mark = ["Private", "Report", "Name", "578"].join("");
  const bodyMark = ["Explicit", "Report", "Payload"].join("");
  const body = `Bearer ${bodyMark}`;
  const root = path.join(stack.projectDir, ".takt");
  const reports = path.join(root, "runs", RUN_SLUG, "reports");
  const privateDir = path.join(reports, mark);
  await mkdir(privateDir, { recursive: true });
  await writeFile(path.join(privateDir, "plan.md"), body);
  await writeFile(path.join(reports, "plan.md"), "root control");
  const tasks = path.join(root, "tasks.yaml");
  const valid = await readFile(tasks);
  const detailUrl = `${stack.webUrl}/runs/${RUN_SLUG}`;
  const contentPath = `/api/runs/${RUN_SLUG}/content`;
  const findings: string[] = [];
  let lastReportUrl: string | undefined;
  const context = await browser.newContext();
  try {
    for (const view of ["初回", "控え"]) {
      // Only the detail read fails. Restore it after the cached view has mounted so its
      // explicit GetRunContent can use the original run and report.
      if (view === "控え") await writeFile(tasks, `tasks:\n  - run_slug: ${RUN_SLUG}\n    worktree_path: invalid-relative\n`);
      const page = await context.newPage();
      let contentRequests = 0;
      page.on("request", (req) => {
        if (new URL(req.url()).pathname === contentPath) contentRequests++;
      });
      const main = await page.goto(detailUrl);
      expect(main?.status()).toBe(200);
      const html = await main!.text();
      const region = page.getByRole("region", { name: "レポート", exact: true });
      const item = region.getByRole("listitem").filter({ hasText: `（${Buffer.byteLength(body)} バイト）` });
      const toggle = item.locator("summary");
      await toggle.waitFor();
      if (view === "控え") {
        expect(await page.getByRole("alert").count() > 0).toBe(true);
        await writeFile(tasks, valid);
      }
      if ([mark, bodyMark].some((s) => html.includes(s))) findings.push(`${view} HTML`);
      if (contentRequests !== 0) findings.push(`${view} 自動本文取得`);

      const result = page.waitForResponse((r) => new URL(r.url()).pathname === contentPath);
      await toggle.click();
      const response = await result;
      const alias = new URL(response.url()).searchParams.get("report");
      const label = await item.locator(".rname").textContent();
      if (!alias?.endsWith(".md") || !label?.includes(alias) || alias.includes(mark)) findings.push(`${view} 取得名`);
      lastReportUrl = response.url();
      expect(response.status()).toBe(200);
      expect((await response.json()).content === body).toBe(true);
      await item.locator("pre").waitFor();
      expect((await item.locator("pre").textContent()) === body).toBe(true);
      await toggle.click();
      expect(await item.locator("details").evaluate((d) => d.open)).toBe(false);
      if (contentRequests !== 1) findings.push(`${view} 明示取得回数`);
      await page.close();
    }
    await unlink(path.join(privateDir, "plan.md"));
    const missing = await fetch(lastReportUrl!);
    expect(missing.status).toBe(404);
    const error = await missing.text();
    if ([mark, bodyMark].some((s) => error.includes(s))) findings.push("本文取得の失敗応答");
    if (await stack.diagnosticsContainAny([mark, bodyMark])) findings.push("下層診断");
  } finally {
    await writeFile(tasks, valid);
    await context.close();
  }
  expect(findings, "公開境界を越えた箇所").toEqual([]);
});
