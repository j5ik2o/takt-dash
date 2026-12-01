// #280 A1 合流後の接続契約を固定する赤テスト。
//
// 実 run 採取時の scope 欠落防止、共有 proto（Run field 20 / GetRunDetailResponse field 33）の
// wire・JSON・BFF 復元往復、A1 公開射影境界（publicProjectionVersion !== 1 での除去）、
// 概要画面（OverviewContent）と run 詳細画面（RunDetailContent）への進行図接続を検証する。
import assert from "node:assert/strict";
import test from "node:test";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { BinaryReader } from "@bufbuild/protobuf/wire";
import { OverviewContent } from "../../src/components/overview-content.tsx";
import { RunDetailContent } from "../../src/components/run-detail-content.tsx";
import { toPublicDetail, toPublicState } from "../../src/grpc/public-projection.ts";
import { GetRunDetailResponse, Run } from "../../src/proto/taktdash.ts";
import { buildOverviewView } from "../../src/state/dashboard.ts";
import { degradeUnguaranteedState, restoreDashboardState } from "../../src/state/restore-state.ts";
import { prepareWorkflowCardInput, type TransitionObservation } from "../../src/state/workflow-card-input.ts";
import { classifyWorkflow, projectCard, type WorkflowNode } from "../../src/state/workflow-progress.ts";
import { createDashboardState, createRunDetailResponse, NOW } from "../support/fixtures.ts";

const DIGEST = "sha256:verified-taktdash-change-v1";
const RUN_ID = { serverId: "mini", projectId: "corporate-site", runId: "run-aaa" } as const;

const CHANGE_NODES: readonly WorkflowNode[] = [
  { id: "mark_in_progress", name: "mark_in_progress", kind: "system", rules: [{ ruleIndex: 0, next: "develop" }] },
  {
    id: "develop",
    name: "develop",
    kind: "workflow_call",
    rules: [{ ruleIndex: 0, next: "machine_gate" }, { ruleIndex: 1, next: "ABORT" }],
  },
  {
    id: "machine_gate",
    name: "machine_gate",
    kind: "system",
    rules: [
      { ruleIndex: 0, next: "fix_machine_gate_fmt" },
      { ruleIndex: 1, next: "aislop_gate" },
      { ruleIndex: 2, next: "ABORT" },
    ],
  },
  {
    id: "aislop_gate",
    name: "aislop_gate",
    kind: "system",
    rules: [{ ruleIndex: 0, next: "COMPLETE" }, { ruleIndex: 1, next: "ABORT" }],
  },
  {
    id: "fix_machine_gate_fmt",
    name: "fix_machine_gate_fmt",
    kind: "agent",
    rules: [{ ruleIndex: 0, next: "machine_gate" }, { ruleIndex: 1, next: "ABORT" }],
  },
];

const ABC_NODES: readonly WorkflowNode[] = [
  { id: "A", name: "A", kind: "agent", rules: [{ ruleIndex: 0, next: "B" }] },
  { id: "B", name: "B", kind: "agent", rules: [{ ruleIndex: 0, next: "C" }] },
  { id: "C", name: "C", kind: "agent", rules: [{ ruleIndex: 0, next: "COMPLETE" }, { ruleIndex: 1, next: "B" }] },
];

function createVerifiedPayload(options?: { omitTargetCallPath?: boolean; omitSnapshotCallPath?: boolean }) {
  return {
    verifiedBundle: {
      serverId: RUN_ID.serverId,
      project: RUN_ID.projectId,
      runSlug: RUN_ID.runId,
      manifestDigest: DIGEST,
      manifestVerified: true,
      definitionsVerified: true,
      formatVersion: 1,
      rootDefinitionId: "taktdash-change",
      startId: "mark_in_progress",
      singleLevel: true,
      complete: true,
      nodes: CHANGE_NODES,
    },
    runtimeBinding: {
      serverId: RUN_ID.serverId,
      project: RUN_ID.projectId,
      runSlug: RUN_ID.runId,
      manifestDigest: DIGEST,
    },
    ...(options?.omitTargetCallPath ? {} : { targetCallPath: { segments: [] } }),
    runtimeSnapshot: {
      serverId: RUN_ID.serverId,
      project: RUN_ID.projectId,
      runSlug: RUN_ID.runId,
      manifestDigest: DIGEST,
      executionGeneration: "gen-1",
      ...(options?.omitSnapshotCallPath ? {} : { callPath: { segments: [] } }),
      current: { stepId: "fix_machine_gate_fmt", execution: 1 },
      counts: {
        complete: true,
        byStepId: { mark_in_progress: 1, develop: 1, machine_gate: 1, fix_machine_gate_fmt: 1 },
      },
      history: {
        complete: true,
        observations: [
          {
            from: "mark_in_progress",
            ruleIndex: 0,
            fromExecution: 1,
            result: { kind: "traversed", stepId: "develop", execution: 1 },
            scope: { executionGeneration: "gen-1", callPath: { segments: [] } },
          },
          {
            from: "develop",
            ruleIndex: 0,
            fromExecution: 1,
            result: { kind: "traversed", stepId: "machine_gate", execution: 1 },
            scope: { executionGeneration: "gen-1", callPath: { segments: [] } },
          },
        ],
      },
    },
  };
}

function wireFieldNumbers(bytes: Uint8Array): number[] {
  const reader = new BinaryReader(bytes);
  const fields: number[] = [];
  while (reader.pos < reader.len) {
    const tag = reader.uint32();
    fields.push(tag >>> 3);
    reader.skip(tag & 7);
  }
  return fields;
}

test("実 run 採取: scope 自体が欠落した遷移観測は確定通過にも今回の戻りにもしない", () => {
  const verifiedForward: TransitionObservation = {
    from: "A",
    ruleIndex: 0,
    fromExecution: 1,
    result: { kind: "traversed", stepId: "B", execution: 1 },
    scope: { executionGeneration: "gen-1", callPath: [] },
  };
  const verifiedToC: TransitionObservation = {
    from: "B",
    ruleIndex: 0,
    fromExecution: 1,
    result: { kind: "traversed", stepId: "C", execution: 1 },
    scope: { executionGeneration: "gen-1", callPath: [] },
  };
  const unscopedReturn: TransitionObservation = {
    from: "C",
    ruleIndex: 1,
    fromExecution: 1,
    result: { kind: "traversed", stepId: "B", execution: 2 },
  };
  const supply = prepareWorkflowCardInput({
    card: { run: RUN_ID, callPath: [], currentName: "B", runStatus: "running" },
    bundle: {
      owner: RUN_ID,
      manifestDigest: DIGEST,
      manifestVerified: true,
      definitionsVerified: true,
      formatVersion: 1,
      rootDefinitionId: "abc",
      definition: { startId: "A", singleLevel: true, complete: true, nodes: ABC_NODES },
    },
    runtimeBinding: { run: RUN_ID, manifestDigest: DIGEST },
    records: {
      run: RUN_ID,
      manifestDigest: DIGEST,
      executionGeneration: "gen-1",
      callPath: [],
      current: { stepId: "B", execution: 2 },
      history: { complete: true, observations: [verifiedForward, verifiedToC, unscopedReturn] },
    },
  });
  assert.ok(supply.graph !== null);
  const layout = classifyWorkflow(supply.graph);
  const card = projectCard(layout, supply.evidence);
  const transitions = supply.evidence.snapshot?.transitions;
  assert.equal(transitions?.complete, false, "scope 欠落の観測があれば履歴は不完全にする");
  assert.equal(
    transitions?.passages.some((p) => p.from === "C" && p.to === "B"),
    false,
    "scope 欠落の辺を通過回数に数えない",
  );
  assert.equal(supply.evidence.snapshot?.arrivalTransition, undefined, "scope 欠落の観測から差し戻しを確定しない");
  assert.doesNotMatch(card.description, /戻った/);
});

test("proto/BFF/復元: Run の workflowProgress は field 20 で往復し、空の callPath と欠落を区別する", () => {
  const state = createDashboardState();
  const baseRun = Run.toJSON(state.runs[0]!) as Record<string, unknown>;
  const withTopLevel = Run.fromJSON({ ...baseRun, publicProjectionVersion: 1, workflowProgress: createVerifiedPayload() });
  const encoded = Run.encode(withTopLevel).finish();
  assert.ok(wireFieldNumbers(encoded).includes(20), "Run.workflow_progress は field 20 で符号化する");

  const roundTripped = Run.toJSON(Run.decode(encoded)) as Record<string, unknown>;
  const restored = restoreDashboardState({
    ...((state as unknown) as Record<string, unknown>),
    runs: [roundTripped],
  });
  const restoredProgress = (restored.runs[0] as unknown as Record<string, unknown>).workflowProgress as
    | Record<string, unknown>
    | undefined;
  assert.ok(restoredProgress !== undefined, "復元後も Run.workflowProgress を保持する");
  assert.deepEqual((restoredProgress.targetCallPath as Record<string, unknown> | undefined)?.segments, []);
  const snap = restoredProgress.runtimeSnapshot as Record<string, unknown> | undefined;
  assert.deepEqual((snap?.callPath as Record<string, unknown> | undefined)?.segments, []);

  const withoutCallPath = Run.fromJSON({
    ...baseRun,
    publicProjectionVersion: 1,
    workflowProgress: createVerifiedPayload({ omitTargetCallPath: true, omitSnapshotCallPath: true }),
  });
  const missingJson = Run.toJSON(Run.decode(Run.encode(withoutCallPath).finish())) as Record<string, unknown>;
  const missingRestored = restoreDashboardState({
    ...((state as unknown) as Record<string, unknown>),
    runs: [missingJson],
  });
  const missingProgress = (missingRestored.runs[0] as unknown as Record<string, unknown>).workflowProgress as
    | Record<string, unknown>
    | undefined;
  assert.ok(missingProgress !== undefined, "callPath 欠落でも payload 自体は保持する");
  assert.equal(missingProgress.targetCallPath, undefined, "欠落した targetCallPath を空列にしない");
  assert.equal(
    (missingProgress.runtimeSnapshot as Record<string, unknown> | undefined)?.callPath,
    undefined,
    "欠落した snapshot.callPath を空列にしない",
  );
});

test("proto: GetRunDetailResponse の workflowProgress は field 33 で往復し、空の callPath と欠落を区別する", () => {
  const baseDetail = GetRunDetailResponse.toJSON(createRunDetailResponse("run-aaa")) as Record<string, unknown>;
  const withTopLevel = GetRunDetailResponse.fromJSON({
    ...baseDetail,
    publicProjectionVersion: 1,
    workflowProgress: createVerifiedPayload(),
  });
  const encoded = GetRunDetailResponse.encode(withTopLevel).finish();
  assert.ok(wireFieldNumbers(encoded).includes(33), "GetRunDetailResponse.workflow_progress は field 33 で符号化する");
  const json = GetRunDetailResponse.toJSON(GetRunDetailResponse.decode(encoded)) as Record<string, unknown>;
  const progress = json.workflowProgress as Record<string, unknown> | undefined;
  assert.ok(progress !== undefined, "GetRunDetailResponse.workflowProgress を往復保持する");
  assert.deepEqual((progress.targetCallPath as Record<string, unknown> | undefined)?.segments, []);
});

test("A1 公開射影: 未保証応答（publicProjectionVersion !== 1）の workflowProgress は BFF と復元で除去する", () => {
  const state = createDashboardState();
  const unguaranteedRun = {
    ...state.runs[0]!,
    publicProjectionVersion: 0,
    workflowProgress: createVerifiedPayload(),
  } as unknown as Run;
  const pubState = toPublicState({ ...state, runs: [unguaranteedRun] });
  assert.equal(
    (pubState.runs[0] as unknown as Record<string, unknown>).workflowProgress,
    undefined,
    "toPublicState は未保証 run の workflowProgress を除去する",
  );

  const restored = restoreDashboardState({
    runs: [{ ...(Run.toJSON(state.runs[0]!) as Record<string, unknown>), publicProjectionVersion: 0 }],
  });
  (restored.runs[0] as unknown as Record<string, unknown>).workflowProgress = createVerifiedPayload();
  const degraded = degradeUnguaranteedState(restored);
  assert.equal(
    (degraded.runs[0] as unknown as Record<string, unknown>).workflowProgress,
    undefined,
    "degradeUnguaranteedState は未保証 run の workflowProgress を除去する",
  );

  const unguaranteedDetail = {
    ...createRunDetailResponse("run-aaa"),
    publicProjectionVersion: 0,
    workflowProgress: createVerifiedPayload(),
  } as unknown as GetRunDetailResponse;
  const pubDetail = toPublicDetail(unguaranteedDetail);
  assert.equal(
    (pubDetail as unknown as Record<string, unknown>).workflowProgress,
    undefined,
    "toPublicDetail は未保証詳細の workflowProgress を除去する",
  );
});

test("概要画面: 検証済み workflowProgress を持つ run は進行図と既存詳細リンクを描画する", () => {
  const state = createDashboardState();
  const verifiedRun = {
    ...state.runs[0]!,
    publicProjectionVersion: 1,
    workflowProgress: createVerifiedPayload(),
  } as unknown as Run;
  const view = buildOverviewView({ ...state, runs: [verifiedRun] }, NOW, true);
  const html = renderToStaticMarkup(createElement(OverviewContent, { view, disconnected: false }));
  assert.match(html, /4 段階中 3 つ目/, "輪の実行中は分かれ元の段階を保つ");
  assert.match(html, /fix_machine_gate_fmt/, "現在実行中の正式 step 名を表示する");
  assert.match(html, /<ol\b/, "主経路の区画リストを描画する");
  assert.match(html, /data-workflow-edge=/, "主経路の接続線を描画する");
  assert.match(html, /href="\/runs\/run-aaa"/, "既存の詳細リンクを保つ");
});

test("run 詳細画面: 検証済み workflowProgress を持つ詳細は概要と同じ進行図を描画する", () => {
  const verifiedDetail = {
    ...createRunDetailResponse("run-aaa"),
    publicProjectionVersion: 1,
    workflowProgress: createVerifiedPayload(),
  } as unknown as GetRunDetailResponse;
  const html = renderToStaticMarkup(createElement(RunDetailContent, { detail: verifiedDetail, now: NOW }));
  assert.match(html, /ワークフローの進行/, "進行図セクションの見出しを描画する");
  assert.match(html, /4 段階中 3 つ目/, "概要と同じ段階を表示する");
  assert.match(html, /fix_machine_gate_fmt/, "現在実行中の正式 step 名を表示する");
  assert.match(html, /<ol\b/, "主経路の区画リストを描画する");
  assert.match(html, /data-workflow-edge=/, "主経路の接続線を描画する");
});
