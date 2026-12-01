//! run の進行図へ公開する、検証済み bundle と実行記録の射影（issue #280）。
//!
//! 保存場所で整合性を検証した bundle の step 名だけを公開し、未確認の取得時の定義、
//! 条件文、manifest 全文、ファイルパス、リソース本文は運びません。実行記録は、
//! 同じ `workflow_start` 世代で開始・完了を照合できた範囲だけを遷移として渡します。
//! 先頭の欠落、ファイルの置き換え、世代の切り替え、観測の上限超過では
//! `history.complete = false` とし、未確認の辺を回数・線種とも未指定へ縮退させます。

use std::collections::{BTreeMap, BTreeSet, HashMap};

use prost::Message as _;

use crate::{
  run_log::VerifiedBundle,
  run_progress::RunLogView,
  takt_dash::v1::{self, WorkflowCurrentStep, WorkflowProgressPayload},
};

/// 1 スナップショットで運ぶ遷移観測の件数上限。
pub(crate) const MAX_WORKFLOW_OBSERVATIONS: usize = 256;
/// 観測部分の見積もりバイト上限（32 KiB）。
pub(crate) const MAX_WORKFLOW_OBSERVATIONS_BYTES: usize = 32 * 1024;
/// `WorkflowProgressPayload` 全体の符号化上限（64 KiB）。
pub(crate) const MAX_WORKFLOW_PROGRESS_BYTES: usize = 64 * 1024;

/// 1 回の step 実行の結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WorkflowStepResult {
  pub(crate) execution: u32,
  pub(crate) outcome:   i32,
}

/// step の直近の到達と結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WorkflowStepEvidence {
  pub(crate) latest_execution: u32,
  pub(crate) result:           Option<WorkflowStepResult>,
}

/// 確定した遷移の観測。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WorkflowTransitionObservation {
  pub(crate) from:           String,
  pub(crate) rule_index:     u32,
  pub(crate) from_execution: u32,
  pub(crate) to:             String,
  pub(crate) to_execution:   u32,
}

/// 同じ `workflow_start` 世代で照合した実行記録。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct WorkflowEvidence {
  pub(crate) generation:         Option<String>,
  pub(crate) incomplete:         bool,
  /// 供給側が同じ実行の規則・出発点・到着点を実際の遷移と照合できたか。
  /// 本体ログの前後の記録だけでは真にしない。
  pub(crate) transitions_proven: bool,
  pub(crate) counts:             BTreeMap<String, u32>,
  pub(crate) steps:              BTreeMap<String, WorkflowStepEvidence>,
  pub(crate) observations:       Vec<WorkflowTransitionObservation>,
}

/// 1 run の進行図の材料。Poller は読み取りのついでにこれを受け取り、run の所有者を
/// 付けて公開メッセージにします。一覧のたびに保存場所を読み直しません。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WorkflowProgressData {
  pub(crate) bundle:       VerifiedBundle,
  pub(crate) evidence:     WorkflowEvidence,
  pub(crate) current_step: Option<String>,
}

impl WorkflowEvidence {
  /// 世代が切り替わったら、その世代の集計と観測だけを捨てる。世代を跨いだこと自体の
  /// 印は残し、履歴を完全とは扱わない。
  pub(crate) fn clear_generation(&mut self) {
    self.transitions_proven = false;
    self.counts.clear();
    self.steps.clear();
    self.observations.clear();
  }

  /// 同じ世代の続きを読めないと分かったときに、履歴を不完全にする。
  pub(crate) fn mark_incomplete(&mut self) {
    self.incomplete = true;
  }
}

/// run の現在 step を、検証済みの開始回数と組にする。名前は meta.json の現在 step で、
/// 公開済み bundle の step 名と同じ場合だけ使う。
fn current_step(
  bundle: &VerifiedBundle,
  name: Option<&str>,
  counts: &BTreeMap<String, u32>,
) -> Option<WorkflowCurrentStep> {
  let name = name?;
  if !bundle.nodes.iter().any(|node| node.name == name) {
    return None;
  }
  let execution = counts.get(name).copied().filter(|count| *count > 0);
  Some(WorkflowCurrentStep { step_id: name.to_owned(), execution })
}

/// 検証済み bundle と実行記録から公開メッセージを作る。Poller の読み取り結果からは
/// [`build_workflow_progress_from`] を使い、保存場所を読み直しません。
pub(crate) fn build_workflow_progress(
  server_id: &str,
  project: &str,
  run_slug: &str,
  view: &RunLogView,
) -> Option<WorkflowProgressPayload> {
  let data = WorkflowProgressData {
    bundle:       view.workflow_bundle.clone()?,
    evidence:     view.workflow_evidence.clone(),
    current_step: view.current_step.clone(),
  };
  build_workflow_progress_from(server_id, project, run_slug, &data)
}

/// 読み取り済みの進行図の材料から公開メッセージを作る。
pub(crate) fn build_workflow_progress_from(
  server_id: &str,
  project: &str,
  run_slug: &str,
  data: &WorkflowProgressData,
) -> Option<WorkflowProgressPayload> {
  let bundle = &data.bundle;
  let evidence = &data.evidence;
  // 公開してよい step 名は、保存場所で検証した bundle の定義にあるものだけです。
  // ログ由来の未確認の step 名を counts・steps・observations のどこにも載せません。
  let allowed: BTreeSet<&str> = bundle.nodes.iter().map(|node| node.name.as_str()).collect();
  let mut unverified_step = false;

  let nodes = bundle
    .nodes
    .iter()
    .map(|node| v1::WorkflowNode {
      id:    node.id.clone(),
      name:  node.name.clone(),
      kind:  node.kind.clone(),
      rules: node
        .rules
        .iter()
        .map(|rule| v1::WorkflowNodeRule {
          rule_index:   rule.rule_index,
          next:         rule.next.clone(),
          return_value: rule.return_value.clone(),
        })
        .collect(),
    })
    .collect();

  let mut observations = Vec::new();
  let mut observation_bytes = 0usize;
  let mut truncated = false;
  for observation in &evidence.observations {
    if !allowed.contains(observation.from.as_str()) || !allowed.contains(observation.to.as_str()) {
      unverified_step = true;
      continue;
    }
    let estimate = observation.from.len()
      + observation.to.len()
      + observation.rule_index.to_string().len()
      + observation.from_execution.to_string().len()
      + observation.to_execution.to_string().len()
      + 48;
    if observations.len() >= MAX_WORKFLOW_OBSERVATIONS || observation_bytes + estimate > MAX_WORKFLOW_OBSERVATIONS_BYTES
    {
      truncated = true;
      break;
    }
    observation_bytes += estimate;
    observations.push(v1::WorkflowTransitionObservation {
      from:           observation.from.clone(),
      rule_index:     observation.rule_index,
      from_execution: observation.from_execution,
      result:         Some(v1::WorkflowTransitionResult {
        kind:      v1::WorkflowTransitionResultKind::Traversed as i32,
        step_id:   observation.to.clone(),
        execution: observation.to_execution,
      }),
      scope:          evidence.generation.as_ref().map(|generation| v1::WorkflowTransitionScope {
        execution_generation: Some(generation.clone()),
        call_path:            Some(v1::WorkflowCallPath { segments: Vec::new() }),
      }),
    });
  }

  let steps = evidence
    .steps
    .iter()
    .filter(|(step_id, _)| {
      if allowed.contains(step_id.as_str()) {
        true
      } else {
        unverified_step = true;
        false
      }
    })
    .map(|(step_id, step)| {
      (step_id.clone(), v1::WorkflowStepEvidence {
        latest_execution: step.latest_execution,
        result:           step
          .result
          .as_ref()
          .map(|result| v1::WorkflowStepResult { execution: result.execution, outcome: result.outcome }),
      })
    })
    .collect();
  let by_step_id: HashMap<String, u32> = evidence
    .counts
    .iter()
    .filter(|(step_id, _)| {
      if allowed.contains(step_id.as_str()) {
        true
      } else {
        unverified_step = true;
        false
      }
    })
    .map(|(step_id, count)| (step_id.clone(), *count))
    .collect();
  let history_complete = !evidence.incomplete
    && !truncated
    && evidence.generation.is_some()
    && !unverified_step
    && evidence.transitions_proven;
  let counts_complete = !evidence.incomplete && evidence.generation.is_some() && !unverified_step;

  let snapshot = v1::WorkflowRuntimeSnapshot {
    server_id: server_id.to_owned(),
    project: project.to_owned(),
    run_slug: run_slug.to_owned(),
    manifest_digest: Some(bundle.manifest_digest.clone()),
    execution_generation: evidence.generation.clone(),
    call_path: Some(v1::WorkflowCallPath { segments: Vec::new() }),
    current: current_step(bundle, data.current_step.as_deref(), &evidence.counts),
    stop_step_id: None,
    counts: Some(v1::WorkflowStepCounts { complete: counts_complete, by_step_id }),
    remote_current_count: None,
    steps,
    history: Some(v1::WorkflowTransitionHistory { complete: history_complete, observations }),
  };

  let payload = WorkflowProgressPayload {
    verified_bundle:  Some(v1::WorkflowVerifiedBundle {
      server_id: server_id.to_owned(),
      project: project.to_owned(),
      run_slug: run_slug.to_owned(),
      manifest_digest: bundle.manifest_digest.clone(),
      manifest_verified: true,
      definitions_verified: true,
      format_version: bundle.format_version,
      root_definition_id: bundle.root_definition_id.clone(),
      start_id: bundle.start_id.clone(),
      single_level: bundle.single_level,
      complete: bundle.complete,
      nodes,
    }),
    // TAKT 側に run ごとの対応記録の永続化根拠が無い現段階では、実行版の対応を
    // 主張せず安全縮退します（設計の runtime_binding）。
    runtime_binding:  None,
    target_call_path: Some(v1::WorkflowCallPath { segments: Vec::new() }),
    runtime_snapshot: Some(snapshot),
  };
  trim_payload(payload)
}

/// 符号化後の大きさが上限を超えた場合、公開に不要な順に落として 64 KiB に収める。
/// 落とした応答は `complete = false` として、未確認の辺を回数・線種とも未指定にする。
/// 全 node を削っても上限を超える（`root.nodeId` が極端に大きいなど）場合は、
/// 上限を厳守するため `None` へ縮退する。
fn trim_payload(mut payload: WorkflowProgressPayload) -> Option<WorkflowProgressPayload> {
  if payload.encoded_len() <= MAX_WORKFLOW_PROGRESS_BYTES {
    return Some(payload);
  }
  if let Some(snapshot) = payload.runtime_snapshot.as_mut() {
    if let Some(history) = snapshot.history.as_mut() {
      history.complete = false;
      history.observations.clear();
    }
  }
  if payload.encoded_len() <= MAX_WORKFLOW_PROGRESS_BYTES {
    return Some(payload);
  }
  if let Some(snapshot) = payload.runtime_snapshot.as_mut() {
    snapshot.steps.clear();
    if let Some(counts) = snapshot.counts.as_mut() {
      counts.complete = false;
      counts.by_step_id.clear();
    }
    snapshot.remote_current_count = None;
  }
  if payload.encoded_len() <= MAX_WORKFLOW_PROGRESS_BYTES {
    return Some(payload);
  }
  if let Some(bundle) = payload.verified_bundle.as_mut() {
    bundle.complete = false;
  }
  while payload.encoded_len() > MAX_WORKFLOW_PROGRESS_BYTES {
    let removed = payload.verified_bundle.as_mut().and_then(|bundle| bundle.nodes.pop()).is_some();
    if !removed {
      break;
    }
  }
  (payload.encoded_len() <= MAX_WORKFLOW_PROGRESS_BYTES).then_some(payload)
}

/// `step_complete` の status を公開する結果の分類へ寄せる。
pub(crate) fn outcome_from_status(status: &str) -> Option<i32> {
  match status {
    | "done" => Some(v1::WorkflowStepOutcome::Completed as i32),
    | "error" | "failed" | "blocked" | "rate_limited" => Some(v1::WorkflowStepOutcome::Failed as i32),
    | "aborted" => Some(v1::WorkflowStepOutcome::Aborted as i32),
    | _ => None,
  }
}
