import { readFile, writeFile } from "node:fs/promises";
import path from "node:path";
import { RUN_SLUG } from "../support/fixture";
import { expect, test } from "../support/test";

// Fetch the initial HTML (including React's serialized props) and the actual BFF response.
// Never pass a raw response or a marker to the test reporter.
test("A1 旧詳細の初回応答と updates JSON にログの印を送らない", async ({ isolatedStack: stack }) => {
  const step = ["Synthetic", "Step", "80"].join("");
  const body = ["Synthetic", "Local", "Body", "80"].join("");
  await stack.appendRunLog([
    {
      type: "step_complete", step: `--token ${step}`, persona: "architect", status: "done",
      iteration: 1, content: body, timestamp: "2026-11-13T09:20:00Z",
    },
    {
      type: "step_complete", step: "a1-control", persona: "architect", status: "done",
      iteration: 1, timestamp: "2026-11-13T09:21:00Z",
    },
  ]);

  for (const route of [`/runs/${RUN_SLUG}`, `/api/runs/${RUN_SLUG}/updates`]) {
    const response = await fetch(stack.webUrl + route);
    expect(response.status).toBe(200);
    const data = await response.text();
    if (route.startsWith("/api/")) {
      const json = JSON.parse(data);
      expect(json.reset === true && Array.isArray(json.lines)).toBe(true);
    }
    expect(data.includes("a1-control"), "正常な完了ステップを返す").toBe(true);
    expect.soft(data.includes(step), `${route} に含まれるステップ名の印`).toBe(false);
    expect.soft(data.includes(body), "旧ローカル詳細の完了本文").toBe(false);
  }
  const rejected = ["Synthetic", "Rejected", "Location"].join("");
  const tasksFile = path.join(stack.projectDir, ".takt/tasks.yaml");
  const originalTasks = await readFile(tasksFile);
  await writeFile(
    tasksFile,
    `tasks:\n  - run_slug: ${RUN_SLUG}\n    worktree_path: ${rejected}\n`,
  );
  const failure = await fetch(`${stack.webUrl}/api/runs/${RUN_SLUG}/updates`);
  expect(failure.status).toBe(503);
  const message = await failure.text();
  expect(typeof JSON.parse(message).error).toBe("string");
  const markers = [step, body, rejected];
  expect(markers.some((marker) => message.includes(marker)), "拒否の BFF 応答").toBe(false);
  const whileUnavailable = await fetch(`${stack.webUrl}/runs/${RUN_SLUG}`);
  const fallback = await whileUnavailable.text();
  expect.soft(markers.some((marker) => fallback.includes(marker)), "再取得に失敗した旧詳細").toBe(false);
  await writeFile(tasksFile, originalTasks);
  const restored = await fetch(`${stack.webUrl}/api/runs/${RUN_SLUG}/updates`);
  expect(restored.status).toBe(200);
  const restoredJson = await restored.text();
  expect(restoredJson.includes("a1-control")).toBe(true);
  expect.soft(markers.some((marker) => restoredJson.includes(marker)), "再取得に成功した旧 updates").toBe(false);
  expect(await stack.diagnosticsContainAny(markers), "テスト用 backend と Web の診断").toBe(false);
});
