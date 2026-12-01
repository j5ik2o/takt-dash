// issue #498：PullRequest.state の寛容デコード（M1）と 3 画面一貫表示のテスト。
import test from "node:test";
import assert from "node:assert/strict";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { GoalsContent } from "../../src/components/goals-content.tsx";
import { ProjectsContent } from "../../src/components/projects-content.tsx";
import { DecisionsContent } from "../../src/components/decisions-content.tsx";
import { PULL_REQUEST_STATE } from "../../src/state/proto-values.ts";
import { pullRequestStateFromWire, pullRequestStateLabel } from "../../src/state/pull-request.ts";
import { restoreDashboardState } from "../../src/state/restore-state.ts";
import {
  ExecutionStatus,
  GoalStatus,
  InquiryKind,
  PendingDecisionType,
  PullRequestState,
} from "../../src/proto/taktdash.ts";

test("pullRequestStateFromWire は既知の数値・名称を復号し、欠落・未知値を UNSPECIFIED へ畳み込む", () => {
  assert.equal(pullRequestStateFromWire(PullRequestState.PULL_REQUEST_STATE_OPEN), PULL_REQUEST_STATE.OPEN);
  assert.equal(pullRequestStateFromWire(PullRequestState.PULL_REQUEST_STATE_CLOSED), PULL_REQUEST_STATE.CLOSED);
  assert.equal(pullRequestStateFromWire(PullRequestState.PULL_REQUEST_STATE_MERGED), PULL_REQUEST_STATE.MERGED);
  assert.equal(pullRequestStateFromWire("PULL_REQUEST_STATE_OPEN"), PULL_REQUEST_STATE.OPEN);
  assert.equal(pullRequestStateFromWire("PULL_REQUEST_STATE_CLOSED"), PULL_REQUEST_STATE.CLOSED);
  assert.equal(pullRequestStateFromWire("PULL_REQUEST_STATE_MERGED"), PULL_REQUEST_STATE.MERGED);
  assert.equal(pullRequestStateFromWire("PULL_REQUEST_STATE_UNSPECIFIED"), PULL_REQUEST_STATE.UNSPECIFIED);

  // 欠落・null・UNSPECIFIED・未知数値・未知文字列・継承プロパティ・不正型でも throw せず 0 にする
  for (const unknownValue of [undefined, null, 0, -1, 99, "", "UNRECOGNIZED", "DRAFT", "toString", {}, true]) {
    assert.equal(
      pullRequestStateFromWire(unknownValue),
      PULL_REQUEST_STATE.UNSPECIFIED,
      `unknown=${String(unknownValue)}`,
    );
  }
});

test("restoreDashboardState は旧 backend 応答や未知の pullRequest.state でも落ちずに復元する", () => {
  const restored = restoreDashboardState({
    goals: [
      {
        goalId: "g-legacy",
        serverId: "mini",
        project: "takt-dash",
        name: "旧応答",
        status: "GOAL_STATUS_AWAITING_MERGE",
        executionStatus: "EXECUTION_STATUS_ACTIVE",
        pullRequest: { number: 10, url: "https://example.test/pr/10" },
      },
      {
        goalId: "g-unknown",
        serverId: "mini",
        project: "takt-dash",
        name: "未知状態",
        status: "GOAL_STATUS_AWAITING_MERGE",
        executionStatus: "EXECUTION_STATUS_ACTIVE",
        pullRequest: { number: 11, url: "https://example.test/pr/11", state: "PULL_REQUEST_STATE_DRAFT_FUTURE" },
      },
      {
        goalId: "g-merged",
        serverId: "mini",
        project: "takt-dash",
        name: "マージ済み",
        status: "GOAL_STATUS_COMPLETED",
        executionStatus: "EXECUTION_STATUS_ACTIVE",
        pullRequest: { number: 12, url: "https://example.test/pr/12", state: "PULL_REQUEST_STATE_MERGED" },
      },
    ],
    pendingDecisions: [
      {
        type: "PENDING_DECISION_TYPE_AWAITING_MERGE",
        serverId: "mini",
        project: "takt-dash",
        goalId: "g-unknown",
        body: "確認",
        pullRequest: { number: 11, url: "https://example.test/pr/11", state: 99 },
      },
    ],
  });

  assert.equal(restored.goals[0]?.pullRequest?.state, PULL_REQUEST_STATE.UNSPECIFIED);
  assert.equal(restored.goals[1]?.pullRequest?.state, PULL_REQUEST_STATE.UNSPECIFIED);
  assert.equal(restored.goals[2]?.pullRequest?.state, PULL_REQUEST_STATE.MERGED);
  assert.equal(restored.pendingDecisions[0]?.pullRequest?.state, PULL_REQUEST_STATE.UNSPECIFIED);
});

test("pullRequestStateLabel は OPEN/CLOSED/MERGED のみ日本語ラベルを返し未確認は省略する", () => {
  assert.equal(pullRequestStateLabel(PULL_REQUEST_STATE.OPEN), "オープン");
  assert.equal(pullRequestStateLabel(PULL_REQUEST_STATE.CLOSED), "クローズ");
  assert.equal(pullRequestStateLabel(PULL_REQUEST_STATE.MERGED), "マージ済み");
  assert.equal(pullRequestStateLabel(PULL_REQUEST_STATE.UNSPECIFIED), undefined);
  assert.equal(pullRequestStateLabel(undefined), undefined);
  assert.equal(pullRequestStateLabel(99), undefined);
});

test("Goals / Projects / Decisions の 3 画面が PullRequest.state を一貫表示し UNSPECIFIED は省略する", () => {
  const now = new Date("2026-12-02T00:00:00Z");
  const state = restoreDashboardState({
    readAt: now.toISOString(),
    servers: [{ serverId: "mini", name: "Mac mini", kind: "remote", connected: true, writeOnly: false }],
    projects: [
      {
        name: "takt-dash",
        about: "test",
        serverId: "mini",
        completedTasks24h: 0,
        concurrency: 0,
        concurrencyUnknown: true,
        connected: true,
        connectionState: 1,
      },
    ],
    goals: [
      {
        goalId: "g-open",
        serverId: "mini",
        project: "takt-dash",
        name: "オープン PR ゴール",
        status: GoalStatus.GOAL_STATUS_AWAITING_MERGE,
        executionStatus: ExecutionStatus.EXECUTION_STATUS_ACTIVE,
        taskCounts: { pending: 0, running: 0, completed: 1, failed: 0, exceeded: 0, prFailed: 0 },
        pullRequest: {
          number: 42,
          url: "https://example.test/pr/42",
          state: PullRequestState.PULL_REQUEST_STATE_OPEN,
        },
      },
      {
        goalId: "g-unspec",
        serverId: "mini",
        project: "takt-dash",
        name: "未確認 PR ゴール",
        status: GoalStatus.GOAL_STATUS_AWAITING_MERGE,
        executionStatus: ExecutionStatus.EXECUTION_STATUS_ACTIVE,
        taskCounts: { pending: 0, running: 0, completed: 1, failed: 0, exceeded: 0, prFailed: 0 },
        pullRequest: {
          number: 43,
          url: "https://example.test/pr/43",
          state: PullRequestState.PULL_REQUEST_STATE_UNSPECIFIED,
        },
      },
    ],
    runs: [],
    pendingDecisions: [
      {
        type: PendingDecisionType.PENDING_DECISION_TYPE_AWAITING_MERGE,
        serverId: "mini",
        project: "takt-dash",
        goalId: "g-open",
        inquiryKind: InquiryKind.INQUIRY_KIND_UNSPECIFIED,
        createdAt: now.toISOString(),
        body: "マージ確認",
        pullRequest: {
          number: 42,
          url: "https://example.test/pr/42",
          state: PullRequestState.PULL_REQUEST_STATE_OPEN,
        },
      },
    ],
  });

  const goalsHtml = renderToStaticMarkup(
    createElement(GoalsContent, { state, snapshotLoaded: true, disconnected: false }),
  );
  assert.match(goalsHtml, /#42<\/a>（オープン）/);
  assert.doesNotMatch(goalsHtml, /#43<\/a>（/);

  const projectsHtml = renderToStaticMarkup(
    createElement(ProjectsContent, {
      state: {
        ...state,
        projects: state.projects.map((p) => ({ ...p, concurrency: 0 })),
        runs: [],
        pendingDecisions: [],
      },
      now,
    }),
  );
  assert.match(projectsHtml, /プルリクエスト #42 を開く<\/a>（オープン）/);
  assert.doesNotMatch(projectsHtml, /プルリクエスト #43 を開く<\/a>（/);

  const decisionsHtml = renderToStaticMarkup(
    createElement(DecisionsContent, { state, snapshotLoaded: true, now, disconnected: false }),
  );
  assert.match(decisionsHtml, /プルリクエスト #42（オープン）/);
});
