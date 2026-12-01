// proto の JSON 表現から、run の進行図（issue #280）を復元する。
//
// 空オブジェクトの callPath は既知の最上位（segments = []）として保ち、プロパティの
// 欠落は未指定のままにする。列挙・件数・時刻だけを扱う restore-state から切り離し、
// 進行図の入れ子を1か所で検証する。

import type {
  WorkflowCallPath,
  WorkflowProgressPayload,
  WorkflowStepEvidence,
  WorkflowStepOutcome,
  WorkflowStepResult,
  WorkflowTransitionObservation,
  WorkflowTransitionResultKind,
} from "../proto/taktdash";

const recordOf = (value: unknown): Record<string, unknown> =>
  value !== null && typeof value === "object" ? (value as Record<string, unknown>) : {};

const asNumber = (value: unknown): number => (typeof value === "number" ? value : Number(value ?? 0));

// ts-proto の toJSON は enum を名称文字列で出す。SSE の復元で NaN にしないよう、
// 名称と数値の両方を受け、未知は UNRECOGNIZED(-1) にそろえる。
const STEP_OUTCOMES: Readonly<Record<string, number>> = {
  WORKFLOW_STEP_OUTCOME_UNSPECIFIED: 0,
  WORKFLOW_STEP_OUTCOME_COMPLETED: 1,
  WORKFLOW_STEP_OUTCOME_FAILED: 2,
  WORKFLOW_STEP_OUTCOME_ABORTED: 3,
  UNRECOGNIZED: -1,
};

const TRANSITION_RESULT_KINDS: Readonly<Record<string, number>> = {
  WORKFLOW_TRANSITION_RESULT_KIND_UNSPECIFIED: 0,
  WORKFLOW_TRANSITION_RESULT_KIND_TRAVERSED: 1,
  WORKFLOW_TRANSITION_RESULT_KIND_GATE_FAILED: 2,
  UNRECOGNIZED: -1,
};

const enumNumber = (value: unknown, names: Readonly<Record<string, number>>): number => {
  if (typeof value === "number") {
    return value;
  }
  if (typeof value === "string" && Object.hasOwn(names, value)) {
    return names[value]!;
  }
  return -1;
};

const optionalObject = (raw: unknown): Record<string, unknown> | undefined =>
  raw === undefined || raw === null ? undefined : recordOf(raw);

// 呼出箇所は、メッセージの存在（既知の最上位は空列）と欠落を区別する。
const toCallPath = (raw: unknown): WorkflowCallPath | undefined => {
  const value = optionalObject(raw);
  if (value === undefined) {
    return undefined;
  }
  return { segments: Array.isArray(value.segments) ? value.segments.map((segment) => String(segment)) : [] };
};

const toStepResult = (raw: unknown): WorkflowStepResult | undefined => {
  const value = optionalObject(raw);
  if (value === undefined) {
    return undefined;
  }
  return {
    execution: asNumber(value.execution),
    outcome: enumNumber(value.outcome, STEP_OUTCOMES) as WorkflowStepOutcome,
  };
};

const toStepEvidence = (raw: unknown): WorkflowStepEvidence => {
  const value = recordOf(raw);
  return {
    latestExecution: asNumber(value.latestExecution),
    result: toStepResult(value.result),
  };
};

const toStepEvidenceMap = (raw: unknown): Record<string, WorkflowStepEvidence> =>
  Object.fromEntries(
    Object.entries(recordOf(raw)).map(([stepId, evidence]) => [stepId, toStepEvidence(evidence)] as const),
  );

const toObservation = (raw: unknown): WorkflowTransitionObservation => {
  const value = recordOf(raw);
  const result = optionalObject(value.result);
  const scope = optionalObject(value.scope);
  return {
    from: String(value.from ?? ""),
    ruleIndex: asNumber(value.ruleIndex),
    fromExecution: asNumber(value.fromExecution),
    result:
      result === undefined
        ? undefined
        : {
            kind: enumNumber(result.kind, TRANSITION_RESULT_KINDS) as WorkflowTransitionResultKind,
            stepId: String(result.stepId ?? ""),
            execution: asNumber(result.execution),
          },
    scope:
      scope === undefined
        ? undefined
        : {
            executionGeneration:
              scope.executionGeneration === undefined ? undefined : String(scope.executionGeneration),
            callPath: toCallPath(scope.callPath),
          },
  };
};

const toVerifiedBundle = (raw: Record<string, unknown>): WorkflowProgressPayload["verifiedBundle"] => {
  const nodes = Array.isArray(raw.nodes) ? raw.nodes : [];
  return {
    serverId: String(raw.serverId ?? ""),
    project: String(raw.project ?? ""),
    runSlug: String(raw.runSlug ?? ""),
    manifestDigest: String(raw.manifestDigest ?? ""),
    manifestVerified: raw.manifestVerified === true,
    definitionsVerified: raw.definitionsVerified === true,
    formatVersion: asNumber(raw.formatVersion),
    rootDefinitionId: String(raw.rootDefinitionId ?? ""),
    startId: raw.startId === undefined ? undefined : String(raw.startId),
    singleLevel: raw.singleLevel === true,
    complete: raw.complete === true,
    nodes: nodes.map((node) => {
      const item = recordOf(node);
      const rules = Array.isArray(item.rules) ? item.rules : [];
      return {
        id: String(item.id ?? ""),
        name: String(item.name ?? ""),
        kind: String(item.kind ?? ""),
        rules: rules.map((rule) => {
          const entry = recordOf(rule);
          return {
            ruleIndex: asNumber(entry.ruleIndex),
            next: entry.next === undefined ? undefined : String(entry.next),
            returnValue: entry.returnValue === undefined ? undefined : String(entry.returnValue),
          };
        }),
      };
    }),
  };
};

const toRuntimeSnapshot = (raw: Record<string, unknown>): WorkflowProgressPayload["runtimeSnapshot"] => {
  const current = optionalObject(raw.current);
  const counts = optionalObject(raw.counts);
  const remote = optionalObject(raw.remoteCurrentCount);
  const history = optionalObject(raw.history);
  return {
    serverId: String(raw.serverId ?? ""),
    project: String(raw.project ?? ""),
    runSlug: String(raw.runSlug ?? ""),
    manifestDigest: raw.manifestDigest === undefined ? undefined : String(raw.manifestDigest),
    executionGeneration: raw.executionGeneration === undefined ? undefined : String(raw.executionGeneration),
    callPath: toCallPath(raw.callPath),
    current:
      current === undefined
        ? undefined
        : {
            stepId: String(current.stepId ?? ""),
            execution: current.execution === undefined ? undefined : asNumber(current.execution),
          },
    stopStepId: raw.stopStepId === undefined ? undefined : String(raw.stopStepId),
    counts:
      counts === undefined
        ? undefined
        : {
            complete: counts.complete === true,
            byStepId: Object.fromEntries(
              Object.entries(recordOf(counts.byStepId)).map(([stepId, count]) => [stepId, asNumber(count)] as const),
            ),
          },
    remoteCurrentCount:
      remote === undefined ? undefined : { stepId: String(remote.stepId ?? ""), count: asNumber(remote.count) },
    steps: toStepEvidenceMap(raw.steps),
    history:
      history === undefined
        ? undefined
        : {
            complete: history.complete === true,
            observations: Array.isArray(history.observations)
              ? history.observations.map(toObservation)
              : [],
          },
  };
};

export function toWorkflowProgress(raw: unknown): WorkflowProgressPayload | undefined {
  const value = optionalObject(raw);
  if (value === undefined) {
    return undefined;
  }
  const verified = optionalObject(value.verifiedBundle);
  const binding = optionalObject(value.runtimeBinding);
  const snapshot = optionalObject(value.runtimeSnapshot);
  const progress: WorkflowProgressPayload = {};
  if (verified !== undefined) {
    progress.verifiedBundle = toVerifiedBundle(verified);
  }
  if (binding !== undefined) {
    progress.runtimeBinding = {
      serverId: String(binding.serverId ?? ""),
      project: String(binding.project ?? ""),
      runSlug: String(binding.runSlug ?? ""),
      manifestDigest: String(binding.manifestDigest ?? ""),
    };
  }
  const targetCallPath = toCallPath(value.targetCallPath);
  if (targetCallPath !== undefined) {
    progress.targetCallPath = targetCallPath;
  }
  if (snapshot !== undefined) {
    progress.runtimeSnapshot = toRuntimeSnapshot(snapshot);
  }
  return progress;
}
