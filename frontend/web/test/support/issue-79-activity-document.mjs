import assert from "node:assert/strict";
import { GOAL_TAIL, QUESTION_TAIL } from "./issue-79-activity-fixtures.ts";

export const rowSelector = "ul.events > li.ev";

/** @param {Element[]} rows */
export function activityRows(rows) {
  return rows.map((row) => {
    const [time, kind, message] = row.children;
    const text = message?.textContent ?? "";
    const separator = text.indexOf("：");
    return {
      at: time?.getAttribute("datetime"),
      kind: kind?.textContent,
      project: separator < 0 ? "" : text.slice(0, separator),
      summary: separator < 0 ? text : text.slice(separator + 1),
      server: row.lastElementChild?.textContent ?? "",
      href: row.querySelector("a")?.getAttribute("href") ?? null,
    };
  });
}

/**
 * @param {ReturnType<typeof activityRows>} rows
 * @param {ReturnType<import("./issue-79-activity-fixtures.ts").activityFixture>["expected"]} expected
 */
export function assertActivityRows(rows, expected) {
  assert.deepEqual(rows.map(({ at, kind, summary, href }) => [at, kind, summary, href]),
    expected.map((row) => [row.at.toISOString(), row.kindLabel, row.summary, row.kindLabel === "問い合わせ" ? "/decisions" : null]));
}

/** @param {string} html */
export const activityDetailCounts = (html) => ({
  question: html.split(QUESTION_TAIL).length - 1,
  goal: html.split(GOAL_TAIL).length - 1,
});

/** @param {string} html */
export function assertNoActivityDetails(html) {
  assert.deepEqual(activityDetailCounts(html), { question: 0, goal: 0 });
}
