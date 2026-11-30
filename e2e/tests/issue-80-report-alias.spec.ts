import { mkdir, readFile, unlink, writeFile } from "node:fs/promises";
import path from "node:path";
import { buildMockState, buildRunFiles, RUN_SLUG } from "../support/fixture";
import { startStack } from "../support/stack";
import { expect, test } from "../support/test";

const publishedAlias = /^td-report-([0-9a-f]{32})-[0-9a-f]{32}\.md$/;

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
      if (!alias || !publishedAlias.test(alias) || !label?.includes(alias) || alias.includes(mark)) findings.push(`${view} 取得名`);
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
    const raw = await fetch(`${stack.webUrl}${contentPath}?${new URLSearchParams({ report: `${mark}/plan.md` })}`);
    if (raw.status !== 404 || (await raw.json()).error !== "本文が見つかりません。") findings.push("非公開の元名");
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

test("A1 同じ runSlug の別プロジェクトには旧一覧のレポート名を持ち越せない", async ({ page }) => {
  const source = "alias-source";
  const target = "alias-target";
  const at = new Date();
  const files = buildRunFiles(at);
  const tasks = buildMockState(at).tasks;
  // Both real files have the same reserved spelling. Even the unmodified backend thus returns
  // a value the old BFF accepts as a valid alias. Their different bodies identify the reader.
  const diskName = `td-report-${"ab".repeat(16)}-${"cd".repeat(16)}.md`;
  const control = "ordinary plan";
  const privateBody = (project: string) => `report for ${project}`;
  const stack = await startStack({
    // When both projects advertise the slug, the first configured project resolves it.
    projects: [target, source].map((name) => ({ name, about: "alias fixture", subdirectory: name })),
    mockState: () => ({ tasks: [] }),
    seedHome: async (_, root) => {
      for (const name of [target, source]) {
        const run = path.join(root, name, ".takt", "runs", RUN_SLUG);
        await mkdir(path.join(run, "reports"), { recursive: true });
        await writeFile(path.join(run, "meta.json"), JSON.stringify(files.meta));
        await writeFile(path.join(run, "reports", diskName), privateBody(name));
        await writeFile(path.join(run, "reports", "plan.md"), control);
      }
    },
  });
  try {
    const cwd = (project: string) => path.join(stack.projectDir, project);
    // Register the source before changing its tasks.yaml, so a poll cannot cache an empty task
    // list under the new file signature. Its files remain untouched throughout the switch.
    await stack.updateState(() => ({ tasksByCwd: { [cwd(source)]: tasks } }));
    await writeFile(path.join(cwd(source), ".takt/tasks.yaml"), files.tasksYaml);
    const showTarget = async (includeTarget: boolean) => {
      await stack.updateState(() => ({ tasksByCwd: { [cwd(source)]: tasks, [cwd(target)]: includeTarget ? tasks : [] } }));
      // The backend's task-list cache notices the tasks.yaml change on the next poll.
      await writeFile(path.join(cwd(target), ".takt/tasks.yaml"), includeTarget ? files.tasksYaml : "tasks: []\n");
      const expected = includeTarget ? target : source;
      await expect.poll(async () => {
        await page.goto(`${stack.webUrl}/runs/${RUN_SLUG}`);
        const headers = await page.locator("main .page-head p").allTextContents();
        return headers.some((h) => h.includes(`${expected} の run`));
      }, { timeout: 30_000, message: `同じ slug の取得先が ${expected} になる` }).toBe(true);
    };
    const fetchReport = (name: string) =>
      fetch(`${stack.webUrl}/api/runs/${RUN_SLUG}/content?${new URLSearchParams({ report: name })}`);
    const ownList = async (project: string) => {
      const labels = await page.locator(".reports .rname").allTextContents();
      expect(labels.includes(`plan.md（${Buffer.byteLength(control)} バイト）`)).toBe(true);
      const suffix = `（${Buffer.byteLength(privateBody(project))} バイト）`;
      const row = labels.filter((text) => text.endsWith(suffix));
      expect(row.length).toBe(1);
      const name = row[0].slice(0, -suffix.length);
      for (const [id, body] of [["plan.md", control], [name, privateBody(project)]]) {
        const response = await fetchReport(id);
        expect(response.status, "当該一覧からの明示取得").toBe(200);
        expect((await response.json()).content === body, "取得先の本文").toBe(true);
      }
      return name;
    };
    await showTarget(false);
    const oldName = await ownList(source);
    await showTarget(true);
    const targetName = await ownList(target);
    const foreign = await fetchReport(oldName);
    const foreignBody = await foreign.json();
    // A well-formed unregistered alias reaches the backend and defines the fixed 404 control.
    const unknownName = `td-report-${"ef".repeat(16)}-${"01".repeat(16)}.md`;
    expect(unknownName !== oldName && unknownName !== targetName).toBe(true);
    const unknown = await fetchReport(unknownName);
    expect(unknown.status).toBe(404);
    const absent = await unknown.json();
    expect(absent.error === "本文が見つかりません。" && Object.keys(absent).length === 1).toBe(true);
    // The source's original list stayed live while the target handled the request.
    await showTarget(false);
    const original = await fetchReport(oldName);
    expect(original.status).toBe(200);
    expect((await original.json()).content === privateBody(source)).toBe(true);
    const failures: string[] = [];
    if (foreign.status === 200 && foreignBody.content === privateBody(target)) failures.push("別プロジェクトの本文を返した");
    else if (foreign.status !== 404 || JSON.stringify(foreignBody) !== JSON.stringify(absent)) failures.push("別プロジェクトの固定不在");
    if (oldName === targetName) failures.push("プロジェクト別の識別子");
    if ([oldName, targetName].some((n) => !publishedAlias.test(n) || n === diskName)) failures.push("予約名の再発行");
    if (publishedAlias.exec(oldName)?.[1] !== publishedAlias.exec(targetName)?.[1]) failures.push("起動識別子の一致");
    expect(failures).toEqual([]);
  } finally {
    await stack.stop();
  }
});
