import { GOAL_ID } from "../support/fixture";
import { expect, test } from "../support/test";

test("#79 条件を2回適用し、判断待ちから2回戻ると URL・選択・表示行が復元される", async ({ page, isolatedStack: stack }) => {
  const question = "履歴の条件を確認できますか。";
  await stack.updateState((state) => {
    const questions = (state.goalQuestions as Record<string, unknown[]>) ?? {};
    return {
      ...state,
      goalQuestions: {
        ...questions,
        [GOAL_ID]: [
          ...(questions[GOAL_ID] ?? []),
          {
            id: "issue-79-history-question",
            status: "pending",
            kind: "question",
            body: question,
            options: [],
            createdAt: "2026-11-14T00:00:00.000Z",
          },
        ],
      },
    };
  });

  const activityUrl = `${stack.webUrl}/activity`;
  await page.goto(activityUrl);
  const rows = page.locator(".shell ul.events > li.ev");
  const questionRow = rows.filter({ hasText: question });
  const startedRow = rows.filter({ hasText: "backend の起動" });
  await expect(questionRow).toBeVisible();
  await expect(startedRow).toBeVisible();

  const apply = page.getByRole("button", { name: "適用", exact: true });
  const system = page.getByRole("checkbox", { name: /taktDash/ });
  const inquiry = page.getByRole("checkbox", { name: /問い合わせ/ });
  const expectEmptyServerSelection = async () => {
    await expect(page).toHaveURL(`${activityUrl}?server=`);
    await expect(system).toBeChecked();
    await expect(inquiry).not.toBeChecked();
    await expect(rows).toHaveCount(1);
    await expect(startedRow).toBeVisible();
  };
  const expectInquirySelection = async () => {
    await expect(page).toHaveURL(`${activityUrl}?kind=inquiry`);
    await expect(inquiry).toBeChecked();
    await expect(system).not.toBeChecked();
    await expect(rows).toHaveCount(1);
    await expect(questionRow).toBeVisible();
  };

  await expect(system).toBeVisible();
  await system.check();
  await apply.click();
  await expectEmptyServerSelection();

  await system.uncheck();
  await inquiry.check();
  await apply.click();
  await expectInquirySelection();

  await questionRow.getByRole("link", { name: "判断待ち一覧を見る" }).click();
  await expect(page).toHaveURL(`${stack.webUrl}/decisions`);
  await page.goBack();
  await expectInquirySelection();
  await page.goBack();
  await expectEmptyServerSelection();

  await page.getByText("すべて解除", { exact: true }).click();
  await expect(page).toHaveURL(activityUrl);
  await expect(system).not.toBeChecked();
  await expect(inquiry).not.toBeChecked();
  await expect(startedRow).toBeVisible();
  await expect(questionRow).toBeVisible();
});
