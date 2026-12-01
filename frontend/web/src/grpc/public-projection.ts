import type { DashboardState, GetRunDetailResponse, GetRunUpdatesResponse, Run } from "../proto/taktdash";

/**
 * 公開射影の保証が無い詳細を、最小表示へ縮退させる（issue #80 A1）。
 *
 * 状態の列挙・件数・時刻だけを残し、自由文（タスク本文・要約・ログ末尾）、名前
 * （レポート名・ステップ名・現在ステップ）、ステップ本文は写さない。タスク名と
 * ワークフローは固定の表示にする。ステップの状態と指示書の状態も、未保証の値を
 * そのまま描かないよう空にする。レポートは件数と大きさだけを残し、名前は空に
 * する（画面は取得できない旨を出す）。
 */
export const toPublicDetail = (detail: GetRunDetailResponse): GetRunDetailResponse => ({
  ...detail,
  taskName: "タスク",
  taskText: "",
  summary: "",
  workflow: "ワークフロー",
  currentStep: undefined,
  logTail: "",
  // 公開射影の保証が無い詳細では、進行図も配信しない（issue #280）。
  workflowProgress: undefined,
  stepLogs: detail.stepLogs.map((log) => ({ ...log, stepName: "ステップ", persona: "", status: "", content: "" })),
  reports: detail.reports.map((report) => ({ ...report, filename: "" })),
  instructions: detail.instructions.map((instruction) => ({ ...instruction, state: "" })),
});

/**
 * 公開射影の保証が無い run を、最小表示へ縮退させる（issue #80 A1）。
 *
 * 状態・件数・時刻だけを残し、要約・ステップ名・モデル・現在ステップ・レポート名は
 * 写さない。タスク名は固定の表示にする。保証版 1 の run はそのまま残す。
 */
const toPublicRun = (run: Run): Run => ({
  ...run,
  taskName: "タスク",
  summary: "",
  currentStepName: undefined,
  // 公開射影の保証が無い run では、進行図も配信しない（issue #280）。
  workflowProgress: undefined,
  steps: run.steps.map((step) => ({ ...step, stepName: "ステップ", model: "" })),
  reports: run.reports.map((report) => ({ ...report, filename: "" })),
});

/** 状態 snapshot の run を、保証の有無で振り分ける。保証を捏造はしない。 */
export const toPublicState = (state: DashboardState): DashboardState => ({
  ...state,
  runs: state.runs.map((run) => (run.publicProjectionVersion === 1 ? run : toPublicRun(run))),
});

/**
 * 公開射影の保証が無い追記分を、最小表示へ縮退させる（issue #80 A1）。
 *
 * 行の存在と順番は保ち、行の本文と道具名は写さない。記録は保証が無いため
 * 採らず、v1 の窓も適用しない。版だけは交渉の値として残す。
 */
export const toPublicUpdates = (updates: GetRunUpdatesResponse): GetRunUpdatesResponse => ({
  ...updates,
  lines: updates.lines.map((line) => ({ ...line, text: "" })),
  records: [],
  // 記録の版は本文ではなく交渉の値なので、未知の版でも応答の値をそのまま残す。
  // 版を 0 へ落とすと、取得側が未知版として扱えなくなる（issue #80 A1）。
  activity: updates.activity === undefined ? undefined : { ...updates.activity, latestTool: undefined },
  // v1 の窓（世代・reset・範囲・取得成功時刻・末尾未確認）は、公開保証がある
  // 応答だけで適用する。未保証の応答では窓そのものを落とし、確定済みの表示と
  // 位置と鮮度を、検証していない世代や空の reset で上書きさせない（issue #80 A1）。
  ...(updates.recordVersion === 1
    ? {
        epoch: 0,
        reset: false,
        oldestSequence: 0,
        nextSequence: 0,
        historyOmitted: false,
        lastSuccessAt: undefined,
        tailUnconfirmed: false,
      }
    : {}),
});
