import assert from "node:assert/strict";
import { ActivityKind } from "../../src/proto/taktdash.ts";
import { createActivityResponse, createDashboardState, NOW } from "./fixtures.ts";

export const QUESTION_TAIL = "ISSUE79_SYNTHETIC_QUESTION_TAIL";
export const GOAL_TAIL = "ISSUE79_SYNTHETIC_GOAL_TAIL";
export const ROW_COUNT = 100;
export const LAST_ROW = "合成行099。";
export const profiles = ["normal", "repeated-96", "distinct-96", "escaped", "long-projects"] as const;
type Profile = typeof profiles[number];

const seededSummaries = (): string[] => {
  let seed = 79;
  return Array.from({ length: ROW_COUNT }, () => Array.from({ length: 32 }, () => {
    seed = (Math.imul(seed, 1_664_525) + 1_013_904_223) >>> 0;
    return String.fromCharCode(0x4e00 + (seed >>> 8) % 0x5200);
  }).join(""));
};

const kinds = [ActivityKind.ACTIVITY_KIND_INQUIRY, ActivityKind.ACTIVITY_KIND_GOAL_CREATED,
  ActivityKind.ACTIVITY_KIND_RUN_STARTED, ActivityKind.ACTIVITY_KIND_TASK_COMPLETED];
const labels = ["問い合わせ", "ゴール登録", "run の開始", "タスク完了"];

export const stateCases = [
  [ActivityKind.ACTIVITY_KIND_RUN_STARTED, "run の開始", "live"],
  [ActivityKind.ACTIVITY_KIND_CONNECTION_RESTORED, "接続の復帰", "live"],
  [ActivityKind.ACTIVITY_KIND_INQUIRY, "問い合わせ", "warn"],
  [ActivityKind.ACTIVITY_KIND_CONNECTION_LOST, "接続の切断", "warn"],
  [ActivityKind.ACTIVITY_KIND_TASK_FAILED, "タスクの失敗", "warn"],
  [ActivityKind.ACTIVITY_KIND_TASK_EXCEEDED, "タスクの上限超過", "warn"],
  [ActivityKind.ACTIVITY_KIND_TASK_PR_FAILED, "PR 失敗", "warn"],
  [ActivityKind.ACTIVITY_KIND_RUN_FAILED, "run の失敗", "warn"],
  [ActivityKind.ACTIVITY_KIND_RUN_ABORTED, "run の中断", "warn"],
  [ActivityKind.ACTIVITY_KIND_PAUSED, "一時停止", "idle"],
  [ActivityKind.ACTIVITY_KIND_BACKEND_STARTED, "backend の起動", "idle"],
] as const;

export const activityStateCases = () => ({
  ...createActivityResponse(),
  events: stateCases.map(([kind], index) => ({
    occurredAt: new Date(NOW.getTime() - index * 60_000),
    project: "esa", serverId: "mini", kind, body: "状態の合成通知です。",
  })),
});

export function activityFixture(profile: Profile) {
  const state = createDashboardState();
  if (profile === "escaped") {
    state.servers[0]!.name = `合成サーバー <主> & "甲" '一'`;
    state.servers[1]!.name = `合成サーバー <副> & "乙" '二'`;
  }
  const isBoundary = profile === "repeated-96" || profile === "distinct-96";
  const seeded = profile === "distinct-96" ? seededSummaries() : [];
  const summaries = Array.from({ length: ROW_COUNT }, (_, index) => {
    const serial = String(index).padStart(3, "0");
    if (profile === "distinct-96") return seeded[index]!;
    if (profile === "repeated-96") {
      return index < 2 ? "幅".repeat(32) : "幅".repeat(23) + "か\u3099".repeat(2) + "合成行" + serial + "。";
    }
    if (profile === "escaped") return `合成 <${serial}> & "甲" '乙'`;
    if (index === 0) return "公開試験の合成質問ですか？";
    if (index === 1) return "公開試験の合成ゴールです。";
    return "合成行" + serial + "。";
  });
  const sentence = (index: number) => profile === "repeated-96" ? summaries[index] + "。" : summaries[index]!;
  const question = sentence(0) + "\n" + "質問の続き。".repeat(190) + QUESTION_TAIL;
  const goal = sentence(1) + "\n" + "目的の続き。".repeat(190) + GOAL_TAIL;
  const inquiry = { ...state.pendingDecisions[0]!, body: question };
  state.pendingDecisions = [inquiry];
  const expected = summaries.map((summary, index) => {
    const server = state.servers[index % 2]!;
    const project = profile === "long-projects" ? "架".repeat(147) + [100, 10, 1].map((place) =>
      "零一二三四五六七八九"[Math.floor(index / place) % 10]).join("")
      : profile === "escaped" ? (index % 2 === 0 ? `合成 <甲> & "一" '主'` : `合成 <乙> & "二" '副'`)
        : (index % 2 === 0 ? "esa" : "synthetic-project");
    const kindIndex = index < 2 ? index : 2 + index % 2;
    return {
      at: new Date(NOW.getTime() - index * 3_600_000),
      kind: kinds[kindIndex]!, kindLabel: labels[kindIndex]!, project, server,
      summary: index < 2 ? (isBoundary ? summary.slice(0, 31) : summary) + "…" : summary,
    };
  });
  if (isBoundary) {
    const segmenter = new Intl.Segmenter("ja", { granularity: "grapheme" });
    for (const row of expected) {
      assert.equal(Buffer.byteLength(row.summary), 96);
      assert.equal([...segmenter.segment(row.summary)].length, 32);
    }
    if (profile === "distinct-96") {
      assert.equal(new Set(expected.map((row) => row.summary)).size, ROW_COUNT);
    }
  }
  if (profile === "long-projects") {
    assert.equal(new Set(expected.map((row) => row.project)).size, ROW_COUNT);
    assert.ok(expected.every((row) => Buffer.byteLength(row.project) === 450));
  }
  const activity = {
    ...createActivityResponse(),
    events: expected.map(({ at, kind, project, server }, index) => ({
      occurredAt: at, serverId: server.serverId, project, kind,
      body: index === 0 ? "問い合わせ「" + question + "」を受け付けました。"
        : index === 1 ? "ゴール「" + goal + "」が登録されました。" : summaries[index]!,
    })),
  };
  return { state, activity, inquiry, expected };
}
