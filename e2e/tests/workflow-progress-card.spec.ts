import { execFileSync } from "node:child_process";
import { resolve } from "node:path";
import { expect, test, type Locator } from "@playwright/test";
import type { RenderedCard } from "../../frontend/web/test/support/render-workflow-progress-card";

// 実概要行とは独立し、サーバー描画した製品部品とそのインライン CSS だけを測る。
const webDir = resolve(__dirname, "../../frontend/web");
let cards: Record<"normal" | "fallback", RenderedCard>;

test.beforeAll(() => {
  cards = JSON.parse(execFileSync(process.execPath, [
    "--disable-warning=ExperimentalWarning",
    "--disable-warning=MODULE_TYPELESS_PACKAGE_JSON",
    "--experimental-transform-types",
    "--import",
    "./test/support/register.mjs",
    "./test/support/render-workflow-progress-card.ts",
  ], { cwd: webDir, encoding: "utf8" }));
});

async function measureText(locator: Locator) {
  return locator.evaluate((element) => {
    const range = document.createRange();
    range.selectNodeContents(element);
    const box = element.getBoundingClientRect();
    const lines = [...range.getClientRects()].filter(({ width, height }) => width > 0 && height > 0);
    return {
      rowCount: new Set(lines.map(({ top }) => Math.round(top))).size,
      contained: lines.length > 0 && lines.every(({ left, right, top, bottom }) =>
        left >= Math.max(box.left, 0) - 1 &&
        right <= Math.min(box.right, document.documentElement.clientWidth) + 1 &&
        top >= box.top - 1 &&
        bottom <= box.bottom + 1),
    };
  });
}

for (const width of [1100, 1920]) {
  for (const scenario of ["normal", "fallback"] as const) {
    test(`${width}pxの独立した進行表示（${scenario === "normal" ? "18段階" : "線なし縮退"}）`, async ({ page }) => {
      const card = cards[scenario];
      await page.setViewportSize({ width, height: 1000 });
      await page.setContent(`<!doctype html><html lang="ja"><head><meta charset="utf-8"></head><body><main>${card.html}</main></body></html>`);
      const main = page.getByRole("main");
      const summary = main.getByText(card.description, { exact: true });
      const sections = main.getByRole("list").getByRole("listitem");
      const detail = main.getByRole("link", { name: "run の詳細を見る", exact: true });

      await expect(summary).toBeVisible();
      await expect(summary).toContainText(card.longName);
      const summaryMetrics = await measureText(summary);
      expect(summaryMetrics.rowCount, "長い現在名が折り返す").toBeGreaterThan(1);
      expect(summaryMetrics.contained, "折り返した現在名と説明が見切れない").toBe(true);

      const scroll = await main.evaluate((element) =>
        [document.documentElement, element, element.firstElementChild!, element.querySelector("ol")!].map((node) => ({
          scrollWidth: node.scrollWidth,
          clientWidth: node.clientWidth,
        })));
      for (const { scrollWidth, clientWidth } of scroll) {
        expect(scrollWidth, "ページ・表示領域・部品・区画一覧に横はみ出しがない").toBeLessThanOrEqual(clientWidth);
      }

      await expect(sections).toHaveText(card.sections);
      const positions = await sections.evaluateAll((items) => items.map((item, index) => {
        const box = item.getBoundingClientRect();
        return { index, row: Math.round(box.top), left: box.left };
      }));
      const visualOrder = [...positions].sort((a, b) => a.row - b.row || a.left - b.left);
      expect(visualOrder.map(({ index }) => index), "折り返し後もDOM順と表示順が一致する")
        .toEqual(positions.map(({ index }) => index));
      if (scenario === "normal") {
        expect(card.sections).toHaveLength(18);
        expect(new Set(positions.map(({ row }) => row)).size).toBeGreaterThan(1);
      } else {
        await expect(summary).toContainText("経路不明");
        await expect(main.locator("[data-workflow-edge]")).toHaveCount(0);
      }
      const longSection = sections.filter({ hasText: card.longName });
      await expect(longSection).toBeVisible();
      expect((await measureText(longSection)).contained, "区画の正式名と状態が見切れない").toBe(true);

      await expect(detail).toBeVisible();
      await expect(detail).toHaveAttribute("href", card.detailHref);
      expect((await measureText(detail)).contained, "詳細リンクが見切れない").toBe(true);
      await page.keyboard.press("Tab");
      await expect(detail).toBeFocused();
    });
  }
}
