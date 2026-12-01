// wire の WorkflowProgressPayload を、概要と run 詳細で共通の投影へ変換する（issue #280）。
//
// 公開射影の保証版が 1 でない応答、進行データが未添付の旧応答、検証済み bundle が
// 無い応答では投影を返さない。照合できない記録は prepareWorkflowCardInput が
// 文字だけの縮退へ落とす。概要と詳細はこの関数を同じように通す。

import type {
  RunStatus,
  WorkflowProgressPayload,
  WorkflowStepEvidence,
  WorkflowTransitionObservation,
} from "../proto/taktdash";
import { RUN_STATUS } from "./proto-values";
import {
  prepareWorkflowCardInput,
  type RuntimeRecordsInput,
  type TransitionObservation,
  type WorkflowBundleInput,
} from "./workflow-card-input";
import { classifyWorkflow, projectCard, type CardProjection, type CardRunStatus, type CardStepEvidence } from "./workflow-progress";

export type WorkflowProgressSource = Readonly<{
  serverId: string;
  project: string;
  runSlug: string;
  publicProjectionVersion: number;
  currentName?: string;
  status: number;
  iteration?: number;
  workflowProgress?: WorkflowProgressPayload;
}>;

export type WorkflowProgressRun = Readonly<{
  serverId: string;
  project: string;
  runSlug: string;
  publicProjectionVersion: number;
  currentStepName?: string;
  status: number;
  currentIteration?: number;
  workflowProgress?: WorkflowProgressPayload;
}>;

export const workflowProgressSource = (run: WorkflowProgressRun): WorkflowProgressSource => ({
  serverId: run.serverId,
  project: run.project,
  runSlug: run.runSlug,
  publicProjectionVersion: run.publicProjectionVersion,
  currentName: run.currentStepName,
  status: run.status,
  iteration: run.currentIteration,
  workflowProgress: run.workflowProgress,
});

const cardRunStatus = (status: number): CardRunStatus => {
  switch (status) {
    case RUN_STATUS.COMPLETED:
      return "completed";
    case RUN_STATUS.ABORTED:
      return "aborted";
    case RUN_STATUS.FAILED:
      return "failed";
    default:
      return "running";
  }
};

const cardOutcome = (outcome: number): "completed" | "failed" | "aborted" | undefined => {
  switch (outcome) {
    case 1:
      return "completed";
    case 2:
      return "failed";
    case 3:
      return "aborted";
    default:
      return undefined;
  }
};

const toCardSteps = (
  steps: Readonly<Record<string, WorkflowStepEvidence>> | undefined,
): Readonly<Record<string, CardStepEvidence>> =>
  Object.fromEntries(
    Object.entries(steps ?? {}).map(([stepId, evidence]) => {
      const outcome = evidence.result === undefined ? undefined : cardOutcome(evidence.result.outcome);
      return [
        stepId,
        {
          latestExecution: evidence.latestExecution,
          result:
            evidence.result === undefined || outcome === undefined
              ? undefined
              : { execution: evidence.result.execution, outcome },
        },
      ] as const;
    }),
  );

const toObservation = (observation: WorkflowTransitionObservation): TransitionObservation => ({  from: observation.from,
  ruleIndex: observation.ruleIndex,
  fromExecution: observation.fromExecution,
  result:
    observation.result === undefined
      ? undefined
      : observation.result.kind === 1
        ? { kind: "traversed", stepId: observation.result.stepId, execution: observation.result.execution }
        : observation.result.kind === 2
          ? { kind: "gate-failed", stepId: observation.result.stepId, execution: observation.result.execution }
          : undefined,
  scope:
    observation.scope === undefined
      ? undefined
      : {
          executionGeneration: observation.scope.executionGeneration,
          callPath: observation.scope.callPath?.segments,
        },
});

export function projectWorkflowProgress(source: WorkflowProgressSource): CardProjection | undefined {
  if (source.publicProjectionVersion !== 1) {
    return undefined;
  }
  const progress = source.workflowProgress;
  const verified = progress?.verifiedBundle;
  if (progress === undefined || verified === undefined) {
    return undefined;
  }
  const run = { serverId: source.serverId, projectId: source.project, runId: source.runSlug };
  const bundleOwner = {
    serverId: verified.serverId,
    projectId: verified.project,
    runId: verified.runSlug,
  };
  const bundle: WorkflowBundleInput = {
    owner: bundleOwner,
    manifestDigest: verified.manifestDigest,
    manifestVerified: verified.manifestVerified,
    definitionsVerified: verified.definitionsVerified,
    formatVersion: verified.formatVersion,
    rootDefinitionId: verified.rootDefinitionId,
    definition: {
      startId: verified.startId ?? null,
      singleLevel: verified.singleLevel,
      complete: verified.complete,
      nodes: verified.nodes.map((node) => ({
        id: node.id,
        name: node.name,
        kind: node.kind,
        rules: node.rules.map((rule) => ({
          ruleIndex: rule.ruleIndex,
          next: rule.next,
          returnValue: rule.returnValue,
        })),
      })),
    },
  };
  const binding = progress.runtimeBinding;
  const snapshot = progress.runtimeSnapshot;
  const records: RuntimeRecordsInput | undefined =
    snapshot === undefined
      ? undefined
      : {
          run: { serverId: snapshot.serverId, projectId: snapshot.project, runId: snapshot.runSlug },
          manifestDigest: snapshot.manifestDigest,
          executionGeneration: snapshot.executionGeneration,
          callPath: snapshot.callPath?.segments,
          current:
            snapshot.current === undefined
              ? undefined
              : { stepId: snapshot.current.stepId, execution: snapshot.current.execution },
          stopStepId: snapshot.stopStepId,
          counts: snapshot.counts,
          remoteCurrentCount: snapshot.remoteCurrentCount,
          steps: toCardSteps(snapshot.steps),
          history:
            snapshot.history === undefined
              ? undefined
              : {
                  complete: snapshot.history.complete,
                  observations: snapshot.history.observations.map(toObservation),
                },
        };
  const supply = prepareWorkflowCardInput({
    card: {
      run,
      callPath: progress.targetCallPath?.segments,
      currentName: source.currentName,
      runStatus: cardRunStatus(source.status),
      iteration: source.iteration,
    },
    bundle,
    runtimeBinding:
      binding === undefined
        ? undefined
        : {
            run: { serverId: binding.serverId, projectId: binding.project, runId: binding.runSlug },
            manifestDigest: binding.manifestDigest,
          },
    records,
  });
  if (supply.graph === null) {
    return undefined;
  }
  return projectCard(classifyWorkflow(supply.graph), supply.evidence);
}

export const detailWorkflowProgressSource = (
  detail: {
    serverId: string;
    project: string;
    runSlug: string;
    publicProjectionVersion: number;
    currentStep?: string;
    status: RunStatus | number;
    currentIteration?: number;
    workflowProgress?: WorkflowProgressPayload;
  },
): WorkflowProgressSource => ({
  serverId: detail.serverId,
  project: detail.project,
  runSlug: detail.runSlug,
  publicProjectionVersion: detail.publicProjectionVersion,
  currentName: detail.currentStep,
  status: detail.status,
  iteration: detail.currentIteration,
  workflowProgress: detail.workflowProgress,
});
