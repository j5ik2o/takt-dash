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
import { projectWorkflowProgress, workflowProgressSource } from "../../src/state/workflow-progress-view.ts";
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
            result: { kind: 1, stepId: "develop", execution: 1 },
            scope: { executionGeneration: "gen-1", callPath: { segments: [] } },
          },
          {
            from: "develop",
            ruleIndex: 0,
            fromExecution: 1,
            result: { kind: 1, stepId: "machine_gate", execution: 1 },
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

test("サイズ上限（案 A）: observations が 256 件または 32 KiB を超えると history.complete=false に縮退する", () => {
  const scope = { executionGeneration: "gen-1", callPath: [] as const };
  const overCount: TransitionObservation[] = Array.from({ length: 257 }, (_, i) => ({
    from: "A",
    ruleIndex: 0,
    fromExecution: i + 1,
    result: { kind: "traversed", stepId: "B", execution: i + 1 },
    scope,
  }));
  const longGen = `gen-${"x".repeat(4096)}`;
  const overBytes: TransitionObservation[] = Array.from({ length: 10 }, (_, i) => ({
    from: "A",
    ruleIndex: 0,
    fromExecution: i + 1,
    result: { kind: "traversed", stepId: "B", execution: i + 1 },
    scope: { executionGeneration: longGen, callPath: [] },
  }));
  const bundle = {
    owner: RUN_ID,
    manifestDigest: DIGEST,
    manifestVerified: true,
    definitionsVerified: true,
    formatVersion: 1,
    rootDefinitionId: "abc",
    definition: { startId: "A", singleLevel: true, complete: true, nodes: ABC_NODES },
  };
  for (const [label, executionGeneration, observations] of [
    ["件数上限(256件)超過", "gen-1", overCount],
    ["バイト上限(32KiB)超過", longGen, overBytes],
  ] as const) {
    const supply = prepareWorkflowCardInput({
      card: { run: RUN_ID, callPath: [], currentName: "B", runStatus: "running" },
      bundle,
      runtimeBinding: { run: RUN_ID, manifestDigest: DIGEST },
      records: {
        run: RUN_ID,
        manifestDigest: DIGEST,
        executionGeneration,
        callPath: [],
        current: { stepId: "B", execution: 1 },
        history: { complete: true, observations },
      },
    });
    assert.equal(supply.evidence.snapshot?.transitions?.complete, false, `${label}は complete=false に縮退する`);
  }
});

test("proto/BFF/復元: Run の workflowProgress は field 20 で往復し、空の callPath と欠落を区別する", () => {
  const state = createDashboardState();
  const baseRun = Run.toJSON(state.runs[0]!) as Record<string, unknown>;
  const unverifiedFetched = { initialStep: "unverified_mcp_step", complete: true, steps: [] };
  const withTopLevel = Run.fromJSON({
    ...baseRun,
    publicProjectionVersion: 1,
    workflowProgress: { ...createVerifiedPayload(), fetchedDefinition: unverifiedFetched },
  });
  const encoded = Run.encode(withTopLevel).finish();
  assert.ok(wireFieldNumbers(encoded).includes(20), "Run.workflow_progress は field 20 で符号化する");

  const decoded = Run.decode(encoded);
  const decodedProgress = (decoded as unknown as Record<string, unknown>).workflowProgress as
    | Record<string, unknown>
    | undefined;
  assert.ok(decodedProgress !== undefined, "decode 後に Run.workflowProgress を保持する");
  assert.equal(decodedProgress.fetchedDefinition, undefined, "案 A: 未検証 fetchedDefinition を wire に載せない");
  assert.deepEqual((decodedProgress.targetCallPath as Record<string, unknown> | undefined)?.segments, []);
  const decodedSnap = decodedProgress.runtimeSnapshot as Record<string, unknown> | undefined;
  assert.deepEqual((decodedSnap?.callPath as Record<string, unknown> | undefined)?.segments, []);

  // ts-proto 2.20.0 の toJSON は空 repeated を省略するため、生 JSON では空オブジェクト {} の有無で区別する。
  const roundTripped = Run.toJSON(decoded) as Record<string, unknown>;
  const jsonProgress = roundTripped.workflowProgress as Record<string, unknown> | undefined;
  assert.deepEqual(jsonProgress?.targetCallPath, {}, "生 JSON では最上位 callPath を空オブジェクトで保持する");
  assert.deepEqual((jsonProgress?.runtimeSnapshot as Record<string, unknown> | undefined)?.callPath, {});

  const restored = restoreDashboardState({ ...((state as unknown) as Record<string, unknown>), runs: [roundTripped] });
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
  const missingJsonProgress = missingJson.workflowProgress as Record<string, unknown> | undefined;
  assert.equal(missingJsonProgress?.targetCallPath, undefined, "生 JSON でも欠落した targetCallPath は undefined");
  assert.equal((missingJsonProgress?.runtimeSnapshot as Record<string, unknown> | undefined)?.callPath, undefined);
  const missingRestored = restoreDashboardState({ ...((state as unknown) as Record<string, unknown>), runs: [missingJson] });
  const missingProgress = (missingRestored.runs[0] as unknown as Record<string, unknown>).workflowProgress as
    | Record<string, unknown>
    | undefined;
  assert.ok(missingProgress !== undefined, "callPath 欠落でも payload 自体は保持する");
  assert.equal(missingProgress.targetCallPath, undefined, "欠落した targetCallPath を空列にしない");
  assert.equal((missingProgress.runtimeSnapshot as Record<string, unknown> | undefined)?.callPath, undefined);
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

  const decoded = GetRunDetailResponse.decode(encoded);
  const decodedProgress = (decoded as unknown as Record<string, unknown>).workflowProgress as
    | Record<string, unknown>
    | undefined;
  assert.ok(decodedProgress !== undefined, "decode 後に GetRunDetailResponse.workflowProgress を保持する");
  assert.deepEqual((decodedProgress.targetCallPath as Record<string, unknown> | undefined)?.segments, []);
  assert.deepEqual(
    ((decodedProgress.runtimeSnapshot as Record<string, unknown> | undefined)?.callPath as Record<string, unknown> | undefined)
      ?.segments,
    [],
  );

  // ts-proto 2.20.0 の toJSON は空 repeated を省略するため、生 JSON では {} の有無を検証し、fromJSON で segments=[] を復元する。
  const json = GetRunDetailResponse.toJSON(decoded) as Record<string, unknown>;
  const jsonProgress = json.workflowProgress as Record<string, unknown> | undefined;
  assert.deepEqual(jsonProgress?.targetCallPath, {}, "生 JSON では最上位 callPath を空オブジェクトで保持する");
  assert.deepEqual((jsonProgress?.runtimeSnapshot as Record<string, unknown> | undefined)?.callPath, {});
  const rehydrated = GetRunDetailResponse.fromJSON(json) as unknown as Record<string, unknown>;
  const rehydratedProgress = rehydrated.workflowProgress as Record<string, unknown> | undefined;
  assert.deepEqual((rehydratedProgress?.targetCallPath as Record<string, unknown> | undefined)?.segments, []);
  assert.deepEqual(
    ((rehydratedProgress?.runtimeSnapshot as Record<string, unknown> | undefined)?.callPath as Record<string, unknown> | undefined)
      ?.segments,
    [],
  );

  const withoutCallPath = GetRunDetailResponse.fromJSON({
    ...baseDetail,
    publicProjectionVersion: 1,
    workflowProgress: createVerifiedPayload({ omitTargetCallPath: true, omitSnapshotCallPath: true }),
  });
  const missingDecoded = GetRunDetailResponse.decode(GetRunDetailResponse.encode(withoutCallPath).finish());
  const missingJson = GetRunDetailResponse.toJSON(missingDecoded) as Record<string, unknown>;
  const missingJsonProgress = missingJson.workflowProgress as Record<string, unknown> | undefined;
  assert.ok(missingJsonProgress !== undefined, "callPath 欠落でも payload 自体は保持する");
  assert.equal(missingJsonProgress.targetCallPath, undefined, "生 JSON で欠落した targetCallPath を空オブジェクトにしない");
  assert.equal((missingJsonProgress.runtimeSnapshot as Record<string, unknown> | undefined)?.callPath, undefined);
  const missingRehydrated = (GetRunDetailResponse.fromJSON(missingJson) as unknown as Record<string, unknown>)
    .workflowProgress as Record<string, unknown> | undefined;
  assert.equal(missingRehydrated?.targetCallPath, undefined, "fromJSON 後も欠落した targetCallPath を空列にしない");
  assert.equal((missingRehydrated?.runtimeSnapshot as Record<string, unknown> | undefined)?.callPath, undefined);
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

test("概要画面: 検証済み workflowProgress は進行図と単一の詳細リンクを描画し、未添付・未保証では区画と線を出さない", () => {
  const state = createDashboardState();
  const baseRun = state.runs[0]!;
  for (const [label, run] of [
    ["未添付の旧応答", { ...baseRun, publicProjectionVersion: 1 }],
    ["未保証応答", { ...baseRun, publicProjectionVersion: 0, workflowProgress: createVerifiedPayload() } as unknown as Run],
  ] as const) {
    const html = renderToStaticMarkup(
      createElement(OverviewContent, { view: buildOverviewView({ ...state, runs: [run] }, NOW, true), disconnected: false }),
    );
    assert.doesNotMatch(html, /data-workflow-edge=/, `${label}では接続線を描画しない`);
    assert.doesNotMatch(html, /4 段階中/, `${label}では段階を描画しない`);
    assert.doesNotMatch(html, /<ol\b/, `${label}では区画リストを描画しない`);
  }

  const verifiedRun = {
    ...baseRun,
    publicProjectionVersion: 1,
    workflowProgress: createVerifiedPayload(),
  } as unknown as Run;
  const view = buildOverviewView({ ...state, runs: [verifiedRun] }, NOW, true);
  const html = renderToStaticMarkup(createElement(OverviewContent, { view, disconnected: false }));
  assert.match(html, /4 段階中 3 つ目/, "輪の実行中は分かれ元の段階を保つ");
  assert.match(html, /fix_machine_gate_fmt/, "現在実行中の正式 step 名を表示する");
  assert.match(html, /<ol\b/, "主経路の区画リストを描画する");
  assert.match(html, /data-workflow-edge=/, "主経路の接続線を描画する");
  assert.equal((html.match(/href="\/runs\/run-aaa"/g) ?? []).length, 1, "td.run-project の既存詳細リンクと重複させない");
  assert.equal((html.match(/run の詳細を見る/g) ?? []).length, 1, "詳細リンク文言を重複させない");
});

test("run 詳細画面: 検証済み workflowProgress はリンクなしで進行図を描画し、未添付・未保証では区画と線を出さない", () => {
  const baseDetail = createRunDetailResponse("run-aaa");
  for (const [label, detail] of [
    ["未添付の旧詳細", { ...baseDetail, publicProjectionVersion: 1 }],
    ["未保証詳細", { ...baseDetail, publicProjectionVersion: 0, workflowProgress: createVerifiedPayload() } as unknown as GetRunDetailResponse],
  ] as const) {
    const html = renderToStaticMarkup(createElement(RunDetailContent, { detail, now: NOW }));
    assert.doesNotMatch(html, /ワークフローの進行/, `${label}では進行図セクションを描画しない`);
    assert.doesNotMatch(html, /data-workflow-edge=/, `${label}では接続線を描画しない`);
    assert.doesNotMatch(html, /4 段階中/, `${label}では段階を描画しない`);
  }

  const verifiedDetail = {
    ...baseDetail,
    publicProjectionVersion: 1,
    workflowProgress: createVerifiedPayload(),
  } as unknown as GetRunDetailResponse;
  const html = renderToStaticMarkup(createElement(RunDetailContent, { detail: verifiedDetail, now: NOW }));
  assert.match(html, /ワークフローの進行/, "進行図セクションの見出しを描画する");
  assert.match(html, /4 段階中 3 つ目/, "概要と同じ段階を表示する");
  assert.match(html, /fix_machine_gate_fmt/, "現在実行中の正式 step 名を表示する");
  assert.match(html, /<ol\b/, "主経路の区画リストを描画する");
  assert.match(html, /data-workflow-edge=/, "主経路の接続線を描画する");
  assert.doesNotMatch(html, /run の詳細を見る/, "run 詳細画面では自分自身への詳細リンクを出さない");
  assert.doesNotMatch(html, /href="\/runs\/run-aaa"/, "run 詳細画面では自己リンクを重複させない");
});

test("重2: payload の verifiedBundle/runtimeBinding/runtimeSnapshot が別 run を指す場合は拒否する", () => {
  const baseRun = createDashboardState().runs[0]!;
  const base = createVerifiedPayload();
  for (const [label, payload] of [
    ["verifiedBundle.runSlug 不一致", { ...base, verifiedBundle: { ...base.verifiedBundle, runSlug: "other-run" } }],
    ["runtimeBinding.project 不一致", { ...base, runtimeBinding: { ...base.runtimeBinding, project: "other-project" } }],
    ["runtimeSnapshot.serverId 不一致", { ...base, runtimeSnapshot: { ...base.runtimeSnapshot, serverId: "other-server" } }],
  ] as const) {
    const spoofed = Run.fromJSON({
      ...(Run.toJSON(baseRun) as Record<string, unknown>),
      publicProjectionVersion: 1,
      workflowProgress: payload,
    });
    const projection = projectWorkflowProgress(workflowProgressSource(spoofed));
    assert.equal(projection?.sections.length ?? 0, 0, `${label}は進行図の区画を表示しない`);
    assert.equal(projection?.stage, undefined, `${label}は段階を表示しない`);
  }
});

test("重3: Run.toJSON の文字列 enum を restoreDashboardState しても NaN にならず遷移観測を保持する", () => {
  const state = createDashboardState();
  const baseRun = Run.toJSON(state.runs[0]!) as Record<string, unknown>;
  const payload = {
    ...createVerifiedPayload(),
    runtimeSnapshot: {
      ...createVerifiedPayload().runtimeSnapshot,
      steps: { mark_in_progress: { latestExecution: 1, result: { execution: 1, outcome: 1 } } },
    },
  };
  const run = Run.fromJSON({ ...baseRun, publicProjectionVersion: 1, workflowProgress: payload });
  const restored = restoreDashboardState({
    ...((state as unknown) as Record<string, unknown>),
    runs: [Run.toJSON(run)],
  });
  const snap = restored.runs[0]?.workflowProgress?.runtimeSnapshot;
  const restoredKind = snap?.history?.observations[0]?.result?.kind;
  assert.equal(Number.isNaN(restoredKind), false, "遷移結果 kind が NaN にならない");
  assert.equal(restoredKind, 1, "WORKFLOW_TRANSITION_RESULT_KIND_TRAVERSED が数値 1 に復元される");
  assert.equal(snap?.steps.mark_in_progress?.result?.outcome, 1, "step outcome も数値 1 に復元される");
  const projection = projectWorkflowProgress(workflowProgressSource(restored.runs[0]!));
  const edge = projection?.edges.find((e) => e.from === "mark_in_progress" && e.to === "develop");
  assert.equal(edge?.lineStyle, "solid", "SSE 復元後も確定通過の辺が実線として投影される");
  assert.equal(edge?.passageCount, 1, "SSE 復元後も通過回数 1 を保持する");
});

test("中1: verified snapshot の counts / stopStepId / steps を進行図投影へ正しく転送する", () => {
  const baseRun = Run.toJSON(createDashboardState().runs[0]!) as Record<string, unknown>;
  const payload = {
    ...createVerifiedPayload(),
    runtimeSnapshot: {
      ...createVerifiedPayload().runtimeSnapshot,
      counts: { complete: true, byStepId: { mark_in_progress: 1, develop: 2, machine_gate: 3, fix_machine_gate_fmt: 1 } },
      steps: { mark_in_progress: { latestExecution: 1, result: { execution: 1, outcome: 1 } } },
    },
  };
  const running = Run.fromJSON({ ...baseRun, publicProjectionVersion: 1, workflowProgress: payload });
  const runningProj = projectWorkflowProgress(workflowProgressSource(running));
  assert.ok(runningProj !== undefined);
  assert.equal(runningProj.sections.find((s) => s.stepId === "mark_in_progress")?.state, "completed", "steps の完了結果を反映する");
  assert.equal(runningProj.sections.find((s) => s.stepId === "machine_gate")?.count, 3, "counts の回数を区画へ反映する");
  assert.equal(runningProj.branches[0]?.totalCount, 1, "counts から枝の合計回数を算出する");

  const failed = Run.fromJSON({
    ...baseRun,
    status: 4,
    publicProjectionVersion: 1,
    workflowProgress: {
      ...payload,
      runtimeSnapshot: { ...payload.runtimeSnapshot, stopStepId: "develop" },
    },
  });
  const failedProj = projectWorkflowProgress(workflowProgressSource(failed));
  assert.equal(failedProj?.sections.find((s) => s.stepId === "develop")?.state, "failed", "stopStepId を失敗区画へ反映する");
});
