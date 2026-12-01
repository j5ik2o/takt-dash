// アクティビティ表示コンポーネントの契約（issue #268、#151）。
//
// タスクと run の失敗は、種類ごとの名前で、異常の行として出す。backend の起動は、
// サーバーの欄を空にせず taktDash と出す。
//
// 通知の本文は、エスケープされた改行も実際の改行も区切りとし、先頭行を要約する。
import test from "node:test";
import assert from "node:assert/strict";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { JSDOM } from "jsdom";
import { ActivityKind, type GetActivityResponse } from "../../src/proto/taktdash.ts";
import { createActivityResponse, createDashboardState, NOW } from "../support/fixtures.ts";
import { ActivityContent } from "../../src/components/activity-content.tsx";

const renderWithBody = (body: string): string => {
  const response: GetActivityResponse = {
    ...createActivityResponse(),
    events: [
      {
        occurredAt: NOW,
        serverId: "mini",
        project: "takt",
        kind: ActivityKind.ACTIVITY_KIND_BLOCKED,
        body,
      },
    ],
  };
  return renderToStaticMarkup(createElement(ActivityContent, { state: createDashboardState(), response, now: NOW }));
};

const activityRow = (html: string): Element => {
  const row = JSDOM.fragment(html).querySelector("ul.events > li.ev");
  assert.ok(row, "出来事の行がある");
  return row;
};

const summaryOf = (html: string): string =>
  (activityRow(html).children.item(2)?.textContent ?? "").replace(/^takt：/, "");

test("blocked 通知はエスケープされた改行で区切り、先頭の非空行を省略記号込み32書記素に収める", () => {
  const html = renderWithBody("\\nゴールブランチは無変更です。\\n\\n窓口で対応してください。");
  assert.equal(summaryOf(html), "ゴールブランチは無変更です。…");
  assert.doesNotMatch(html, /\\n|窓口で対応してください。/);

  const prefix = "a".repeat(31);
  assert.equal(summaryOf(renderWithBody(prefix + "XYZ\\n続きの行。")), prefix + "…");
});

test("blocked 通知は実際の改行で区切り、最初の一文を省略記号込み96バイトに書記素単位で収める", () => {
  const html = renderWithBody("\n先頭行の一文目です。先頭行の二文目です。\n次の行です。");
  assert.equal(summaryOf(html), "先頭行の一文目です。…");
  assert.doesNotMatch(html, /先頭行の二文目です。|次の行です。/);

  // 11バイトの絵文字8個と ASCII 5バイトで93バイト。次の絵文字は丸ごと省く。
  const emoji = "👩‍💻";
  const prefix = emoji.repeat(8) + "abcde";
  const summary = summaryOf(renderWithBody(prefix + emoji + "。\n続きの行。"));
  assert.equal(summary, prefix + "…");
  assert.equal(Buffer.byteLength(summary, "utf8"), 96);
});

test("改行の無い本文はそのまま描画する", () => {
  const html = renderWithBody("問い合わせが届きました。");

  assert.match(html, /問い合わせが届きました。/);
});

const renderEvent = (kind: ActivityKind, serverId: string, project: string | undefined, body: string): string => {
  const response: GetActivityResponse = {
    ...createActivityResponse(),
    events: [{ occurredAt: NOW, serverId, project, kind, body }],
  };
  return renderToStaticMarkup(createElement(ActivityContent, { state: createDashboardState(), response, now: NOW }));
};

const inquiry = ActivityKind.ACTIVITY_KIND_INQUIRY;
const goalCreated = ActivityKind.ACTIVITY_KIND_GOAL_CREATED;
const renderSummary = (kind: ActivityKind, body: string): string =>
  summaryOf(renderEvent(kind, "mini", "takt", body));

test("#79 実改行を含む問い合わせの外枠を外し、質問の最初の一文を表示する", () => {
  const body = "問い合わせ「見出しを直せますか？別件もあります。\n補足の質問。」を受け付けました。";
  assert.equal(renderSummary(inquiry, body), "見出しを直せますか？…");
});

test("#79 エスケープ改行を含むゴール登録の外枠を外し、目的の先頭行を表示する", () => {
  const body = "ゴール「古い通知を読みやすくする。\\n補足の目的。」が登録されました。";
  assert.equal(renderSummary(goalCreated, body), "古い通知を読みやすくする。…");
});

test("#79 単一行の定型通知も質問と目的だけを表示する", () => {
  assert.equal(renderSummary(inquiry, "問い合わせ「見出しを直せますか？」を受け付けました。"), "見出しを直せますか？");
  assert.equal(renderSummary(goalCreated, "ゴール「古い通知を読みやすくする」が登録されました。"), "古い通知を読みやすくする");
});

test("#79 閉じていない引用と終わり方が違う通知には通常の要約を適用する", () => {
  const openInquiry = "問い合わせ「見出しを直せますか？\n補足の質問。";
  assert.equal(renderSummary(inquiry, openInquiry), "問い合わせ「見出しを直せますか？…");
  const otherGoal = "ゴール「通知を見直す」が候補です。";
  assert.equal(renderSummary(goalCreated, otherGoal), otherGoal);
});

test("#79 無関係な種類では定型文と同じ形でも本文を保持する", () => {
  const body = "問い合わせ「資料を確認する」を受け付けました。";
  assert.equal(renderSummary(ActivityKind.ACTIVITY_KIND_BLOCKED, body), body);
});

const failureKinds: [ActivityKind, string][] = [
  [ActivityKind.ACTIVITY_KIND_TASK_FAILED, "タスクの失敗"],
  [ActivityKind.ACTIVITY_KIND_TASK_EXCEEDED, "タスクの上限超過"],
  [ActivityKind.ACTIVITY_KIND_TASK_PR_FAILED, "PR 失敗"],
  [ActivityKind.ACTIVITY_KIND_RUN_FAILED, "run の失敗"],
  [ActivityKind.ACTIVITY_KIND_RUN_ABORTED, "run の中断"],
];

for (const [kind, label] of failureKinds) {
  test(`${label}を、種類の名前と異常の行で出す`, () => {
    const html = renderEvent(kind, "mini", "takt", "タスク「build」が失敗しました。");

    const row = activityRow(html);
    assert.equal(row.children.item(1)?.textContent, label, "種類の名前で異常を伝える");
    assert.ok(row.classList.contains("warn"), "注意の行として表示する");
  });
}

test("backend の起動を、種類の名前と taktDash のサーバー欄で出す", () => {
  const html = renderEvent(ActivityKind.ACTIVITY_KIND_BACKEND_STARTED, "", undefined, "taktDash の backend が起動しました。");

  const row = activityRow(html);
  assert.equal(row.children.item(1)?.textContent, "backend の起動");
  assert.equal(row.lastElementChild?.textContent, "taktDash", "サーバーの欄を空にしない");
  assert.ok(!row.classList.contains("warn"), "注意の行にしない");
});
