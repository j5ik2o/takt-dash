import type { Page } from "@playwright/test";
import type { Stack } from "../support/stack";
import { expect, test } from "../support/test";
import { GOAL_ID, QUESTION_BODY, QUESTION_ID } from "../support/fixture";

const ANSWER_TEXT = "IP でないホスト名の画面から送る回答本文";

// IP でない私設の名前。Chrome の名前解決の規則で 127.0.0.1 へ向け、DNS は使わない。
// .lan は許可ホストの設定なしで書き込める名前（_shared.ts の PRIVATE_NAME_SUFFIXES）。
const LAN_HOSTNAME = "taktdash-e2e.lan";

// 名前解決の規則と https への引き上げの停止は、このファイルの試験だけに効かせる。
// 起動の引数が違うので、Playwright はこのファイルを別のブラウザで流す。
test.use({
  launchOptions: {
    args: [`--host-resolver-rules=MAP ${LAN_HOSTNAME} 127.0.0.1`, "--disable-features=HttpsUpgrades"],
  },
});

// issue #177: Web は 0.0.0.0 で待ち受け、利用者は listen 名と違うホスト名で画面を開く。
// そのホスト名の画面からブラウザが送る書き込みが、Origin の境界を通ってモックまで届くことを確かめる（#174 の回帰）。
const answerFrom = async (page: Page, stack: Stack, baseUrl: string): Promise<void> => {
  await page.goto(`${baseUrl}/decisions`);

  const decisionItem = page
    .getByRole("region", { name: "判断待ちの一覧" })
    .getByRole("listitem")
    .filter({ hasText: QUESTION_BODY });
  await expect(decisionItem).toBeVisible();

  await decisionItem.getByRole("textbox").fill(ANSWER_TEXT);
  const writeRequest = page.waitForRequest((candidate) => candidate.url().endsWith("/api/decisions/answer"));
  await decisionItem.getByRole("button", { name: /回答する/ }).click();

  expect((await (await writeRequest).allHeaders())["origin"]).toBe(baseUrl);
  await expect(page.getByRole("status").filter({ hasText: "回答を送信しました。" })).toBeVisible();
  await expect
    .poll(
      async () => (await stack.readCalls()).filter((call) => call.name === "takt_answer_goal_question").length,
      { timeout: 15_000 },
    )
    .toBe(1);

  const calls = (await stack.readCalls()).filter((call) => call.name === "takt_answer_goal_question");
  expect(calls[0]?.arguments).toEqual({
    cwd: stack.projectDir,
    goalId: GOAL_ID,
    questionId: QUESTION_ID,
    answer: { text: ANSWER_TEXT },
  });
};

test("私設の名前（.lan）で開いた画面から回答できる", async ({ page, isolatedStack: stack }) => {
  await answerFrom(page, stack, `http://${LAN_HOSTNAME}:${new URL(stack.webUrl).port}`);
});

test("localhost で開いた画面から回答できる", async ({ page, isolatedStack: stack }) => {
  await answerFrom(page, stack, `http://localhost:${new URL(stack.webUrl).port}`);
});
