import type {
  AnomalyThresholds,
  DashboardState,
  ExecutionStatus,
  Goal,
  GoalStatus,
  PendingDecision,
  Server,
  TaskStatus,
} from "../proto/taktdash";
import { projectKey, toRunView, type RunInput, type RunView } from "./run-view";
import { goalSection } from "./goal-badge";
import { isHighHostLoad } from "./host-load";
import { summarizeRestoredCache, type RestoredCacheSummary } from "./restored-cache";
import { readCoverage, partialReadSummary, type ReadCoverage } from "./read-coverage";
import { summarizeOverviewProjects, type OverviewProjectInput, type OverviewProjectView } from "./overview-projects";
import type { ProjectLike } from "./project-like";
import {
  toRunCount,
  toSilentMinutes,
  toStaleMinutes,
  type RunCount,
  type RunLimit,
  type ValidatedAnomalyThresholds,
} from "./domain-primitives";
import {
  CONNECTION_STATE,
  EXECUTION_STATUS,
  GOAL_STATUS,
  PENDING_DECISION_TYPE,
  TASK_STATUS,
} from "./proto-values";

export { projectKey, toRunView, type RunInput } from "./run-view";

// 判断待ちの滞留とログの無音の既定値。要件定義 2.7 節の値で、backend が proto の
// AnomalyThresholds を返さないときだけ使う。値を決める場所はここ1か所に閉じる。
export const DEFAULT_ANOMALY_THRESHOLDS: ValidatedAnomalyThresholds = {
  pendingDecisionStaleMinutes: toStaleMinutes(240),
  runLogSilentMinutes: toSilentMinutes(10),
};

// proto の閾値があればそれを検証して使い、無い応答だけ既定値へ解決する。全画面がこの関数を
// 通すことで、既定値の食い違いと範囲外の値の混入を防ぐ。
export function resolveThresholds(
  thresholds: AnomalyThresholds | undefined,
): ValidatedAnomalyThresholds {
  if (thresholds === undefined) {
    return DEFAULT_ANOMALY_THRESHOLDS;
  }
  return {
    pendingDecisionStaleMinutes: toStaleMinutes(thresholds.pendingDecisionStaleMinutes),
    runLogSilentMinutes: toSilentMinutes(thresholds.runLogSilentMinutes),
  };
}

// 復元境界の内部状態では、問い合わせ以外の PendingDecision.inquiryId は未指定に
// なるため、表示用の変換は proto の必須形ではなく未指定を許す入力型で受ける。
export type PendingDecisionInput = Omit<PendingDecision, "inquiryId"> & {
  inquiryId: string | undefined;
};

export type PendingDecisionView = PendingDecision & {
  waitMinutes: number;
  stale: boolean;
};

type PendingCounts = {
  total: number;
  inquiries: number;
  awaitingMerge: number;
  goalRegistration: number;
};

type OverviewServerView = {
  server: Server;
  state: "live" | "idle" | "down" | "warn" | "writeOnly";
  stateLabel: string;
  // 配下で応答していないプロジェクト。サーバー単位の読み取り時刻（配下の最新）だけでは
  // 正常に見えてしまうため、サーバーの1行にプロジェクトごとの状態を併記する（issue #264）。
  notRespondingProjects: ProjectLike[];
};

export type OverviewView = {
  snapshotLoaded: boolean;
  coverage: ReadCoverage;
  inProgressGoalCount: number;
  // 最後に実際に読めた時刻。1件も読めていない場合は実在しない時刻を作らず undefined にする。
  readAt?: Date;
  servers: OverviewServerView[];
  projects: OverviewProjectView[];
  runs: RunView[];
  thresholds: ValidatedAnomalyThresholds;
  runningRuns: number;
  // 全プロジェクトの上限が既知のときだけ合計する。1 件でも不明なら undefined。
  runLimit: RunLimit | undefined;
  completedTasks24h: number;
  silentRunCount: number;
  unresponsiveServers: Server[];
  unresponsiveProjects: ProjectLike[];
  highLoadServers: Server[];
  partialReadSubject?: "サーバー" | "プロジェクト" | "サーバーとプロジェクト";
  partialReadAt?: Date;
  hasAnomalies: boolean;
  pendingCounts: PendingCounts;
  pendingDecisions: PendingDecisionView[];
  restoredCache: RestoredCacheSummary;
};

export type SortOptions = {
  staleThresholdMinutes?: number;
};

// 概要と判断待ちの表示は、SSE の JSON 復元結果・RSC の proto 初期状態・proto の応答の
// いずれも同じ関数へ渡せるようにする。未指定を許す runs / pendingDecisions だけを入力型で表す。
export type OverviewStateInput = Omit<DashboardState, "runs" | "pendingDecisions" | "projects"> & {
  projects: readonly OverviewProjectInput[];
  runs: readonly RunInput[];
  pendingDecisions: readonly PendingDecisionInput[];
};

export type DecisionsStateInput = {
  thresholds: AnomalyThresholds | undefined;
  pendingDecisions: readonly PendingDecisionInput[];
  servers: readonly Server[];
  projects: readonly ProjectLike[];
};

const minutesSince = (from: Date, now: Date): number => Math.max(0, (now.getTime() - from.getTime()) / 60_000);

const staleThreshold = (options: SortOptions): number =>
  options.staleThresholdMinutes ?? DEFAULT_ANOMALY_THRESHOLDS.pendingDecisionStaleMinutes;
export function sortPendingDecisions(
  decisions: readonly PendingDecisionInput[],
  now: Date,
  options: SortOptions = {},
): PendingDecisionView[] {
  const threshold = staleThreshold(options);
  return decisions
    .map((decision) => {
      const waitMinutes = decision.createdAt ? minutesSince(decision.createdAt, now) : 0;
      // 未指定の inquiryId は、proto の文字列境界で空文字へ射影する。識別子生成・
      // 真偽判定・表示は従来どおり空文字を受け取る。
      return { ...decision, inquiryId: decision.inquiryId ?? "", waitMinutes, stale: waitMinutes >= threshold };
    })
    .sort((a, b) => b.waitMinutes - a.waitMinutes);
}

export function summarizePendingDecisions(decisions: readonly PendingDecisionView[]): PendingCounts {
  const inquiries = decisions.filter(
    (decision) => decision.type === PENDING_DECISION_TYPE.INQUIRY,
  ).length;
  const awaitingMerge = decisions.filter(
    (decision) => decision.type === PENDING_DECISION_TYPE.AWAITING_MERGE,
  ).length;
  const goalRegistration = decisions.filter(
    (decision) => decision.type === PENDING_DECISION_TYPE.GOAL_REGISTRATION,
  ).length;
  return { total: decisions.length, inquiries, awaitingMerge, goalRegistration };
}

// サーバーの状態は接続の有無と run の件数だけで決め、概要のサーバーカードと
// サイドバーで同じ関数と同じ文言を使う。別々の基準で決めると、同じサーバーが
// 「動作中」と「待機中」のように食い違って見える（issue #188）。run の件数は
// 検証済みの専用型 RunCount で受け取り、生の数値を流通させない。
export const serverStateFrom = (
  connected: boolean,
  runCount: RunCount,
): OverviewServerView["state"] => {
  if (!connected) {
    return "down";
  }
  return runCount > 0 ? "live" : "idle";
};

// サーバーの表示状態。基本状態（serverStateFrom）に、配下プロジェクトの応答状態を
// 重ねる。サーバー自体が応答なし（down）のときは down を優先し、それ以外では
// 応答していないプロジェクトが1件でもあれば warn にする。サーバーは応答していても
// 配下のプロジェクトが応答していないと、サーバー単位の表示が全体が正常であるかの
// ように見えてしまう（issue #264）。概要のサーバーカードとサイドバーはこの関数で
// 同じ状態を使い、表示を食い違わせない（issue #188）。
// 書き込み専用のサーバーは、読み取りの応答を期待されていない。HTTP 化の適用後は、
// 全プロジェクトの読み取り先が読み取り専用のサーバーへ分かれ、書き込み先だけが
// 残ったサーバーがこの形になる。そのサーバーへ「応答なし」と表示すると、読み取りが
// 止まっているかのように見えるため、状態を分ける。書き込み先であるかどうかは
// 設定を知っている backend が Server.writeOnly で示し、frontend はその印だけで
// 判定する。読み取りプロジェクトが無いことだけでは判定しない。読み取りも書き込みも
// 担わない登録は、従来どおり応答なしとして扱うためである。接続が確立している
// サーバーは、印があっても従来どおり接続状態で表示する。
export function isWriteOnlyServer(server: Server): boolean {
  return server.writeOnly && !server.connected;
}

export function serverDisplayState(
  server: Server,
  runCount: RunCount,
  projects: readonly ProjectLike[],
): OverviewServerView["state"] {
  if (isWriteOnlyServer(server)) {
    return "writeOnly";
  }
  const base = serverStateFrom(server.connected, runCount);
  if (base === "down") {
    return base;
  }
  const own = projects.filter((project) => project.serverId === server.serverId);
  return notRespondingProjects(own).length > 0 ? "warn" : base;
}

// idle は「接続できているが run が無い」状態であり、接続そのものができていない
// down（応答なし）と区別できる文言にする。文言は「接続中」と短くし、run が無いことは
// サイドバーの「run 0件」とカードの件数表示で別途分かるため文言には含めない。
// 長い文言は幅の狭いサイドバーの行にはみ出すおそれがある（issue #188）。
export const serverStateLabel = (state: OverviewServerView["state"]): string => {
  switch (state) {
    case "down":
      return "応答なし";
    case "live":
      return "動作中";
    case "idle":
      return "接続中";
    case "warn":
      return "一部応答なし";
    case "writeOnly":
      return "書き込み専用";
  }
};

// 失敗系の合計の表示名。ここで言う「失敗」は、失敗・上限超過・PR 失敗の
// 3状態の合計である。ゴールページの状態別の欄と同じ文言（taskStatusLabel の「失敗」、
// 「上限超過」、「PR 失敗」）で内訳を示し、プロジェクトのページの表示をゴールページの欄と
// 照合できるようにする（issue #260）。
export const FAILED_TASK_KINDS_LABEL = "失敗・上限超過・PR 失敗";

const isUnresponsiveProject = (project: ProjectLike): boolean =>
  project.connectionState === CONNECTION_STATE.UNRESPONSIVE;

// 応答していないプロジェクト。読み取りが失敗し続けている（応答なし）プロジェクトと、
// まだ一度も読めていないプロジェクトは、どちらも正常とは言えない。サーバー単位の
// 表示（サーバーカードとサイドバー）が全体が正常であるかのように見える問題
// （issue #264）を避けるため、この両方を応答していないものとして扱う。
// 概要バナーの unresponsiveProjects は応答なしだけを数えるため、名前を分ける。
export function notRespondingProjects(projects: readonly ProjectLike[]): ProjectLike[] {
  return projects.filter(
    (project) => isUnresponsiveProject(project) || project.lastReadAt === undefined,
  );
}

// 応答していないプロジェクトの文言。応答なしと未読では言い方を分ける。
// サーバーカードとサイドバーで同じ文言を使う。
export function notRespondingProjectText(project: ProjectLike): string {
  if (isUnresponsiveProject(project)) {
    return `${project.name} から応答がありません。`;
  }
  return `${project.name} はまだ一度も読めていません。`;
}

export function buildOverviewView(state: OverviewStateInput, now: Date, snapshotLoaded: boolean): OverviewView {
  const thresholds = resolveThresholds(state.thresholds);
  const serverById = new Map(state.servers.map((server) => [server.serverId, server]));
  const goalsById = new Map(state.goals.map((goal) => [goal.goalId, goal]));
  const projectByKey = new Map(
    state.projects.map((project) => [projectKey(project.serverId, project.name), project]),
  );
  const pendingDecisions = sortPendingDecisions(state.pendingDecisions, now, {
    staleThresholdMinutes: thresholds.pendingDecisionStaleMinutes,
  });
  const runs = state.runs.map((run) =>
    toRunView(run, serverById, thresholds, now, goalsById, projectByKey),
  );
  // 書き込み専用のサーバーは読み取りの応答を期待されていないため、応答なしに数えない。
  const unresponsiveServers = state.servers.filter((server) => !server.connected && !server.writeOnly);
  const unresponsiveProjects = state.projects.filter(isUnresponsiveProject);
  const highLoadServers = state.servers.filter((server) => isHighHostLoad(server.hostLoad));
  const servers = state.servers.map((server) => {
    const serverRuns = state.runs.filter((run) => run.serverId === server.serverId);
    const status = serverDisplayState(server, toRunCount(serverRuns.length), state.projects);
    return {
      server,
      state: status,
      stateLabel: serverStateLabel(status),
      notRespondingProjects: notRespondingProjects(
        state.projects.filter((project) => project.serverId === server.serverId),
      ),
    };
  });
  const projectSummary = summarizeOverviewProjects(state.projects, runs);
  const silentRunCount = runs.filter((run) => run.state === "warn").length;
  const pendingCounts = summarizePendingDecisions(pendingDecisions);
  const readAt = state.readAt;
  return {
    snapshotLoaded,
    coverage: readCoverage(state.projects, snapshotLoaded),
    inProgressGoalCount: state.goals.filter((goal) => goalSection(goal) === "inProgress").length,
    readAt,
    servers,
    ...projectSummary,
    runs,
    thresholds,
    silentRunCount,
    unresponsiveServers,
    unresponsiveProjects,
    highLoadServers,
    ...partialReadSummary(state.projects, unresponsiveServers, unresponsiveProjects),
    hasAnomalies:
      pendingCounts.total > 0 ||
      unresponsiveServers.length > 0 ||
      unresponsiveProjects.length > 0 ||
      highLoadServers.length > 0 ||
      silentRunCount > 0,
    pendingCounts,
    pendingDecisions,
    restoredCache: summarizeRestoredCache(state.projects),
  };
}

export const goalStatusLabel = (status: GoalStatus): string => {
  switch (status) {
    case GOAL_STATUS.CREATED:
      return "作成済み";
    case GOAL_STATUS.AWAITING_MERGE:
      return "人のマージ待ち";
    case GOAL_STATUS.COMPLETED:
      return "完了";
    default:
      return "不明";
  }
};

export const executionStatusLabel = (status: ExecutionStatus): string => {
  switch (status) {
    case EXECUTION_STATUS.ACTIVE:
      return "稼働中";
    case EXECUTION_STATUS.PAUSED:
      return "一時停止中";
    case EXECUTION_STATUS.ABORTED:
      return "中止";
    default:
      return "不明";
  }
};

export const taskStatusLabel = (status: TaskStatus): string => {
  switch (status) {
    case TASK_STATUS.PENDING:
      return "未着手";
    case TASK_STATUS.RUNNING:
      return "実行中";
    case TASK_STATUS.COMPLETED:
      return "完了";
    case TASK_STATUS.FAILED:
      return "失敗";
    case TASK_STATUS.EXCEEDED:
      return "上限超過";
    case TASK_STATUS.PR_FAILED:
      return "PR 失敗";
    default:
      return "不明";
  }
};

// 仕上げタスクの末尾状態だけで人のマージ待ちかどうかを判定する。通常タスクの pending/running は
// 判定に影響しない。awaiting_merge で、末尾が未着手・実行中でなければ人のマージ待ちになる。
// 失敗・上限超過・PR 作成失敗は、仕上げが止まって人の判断が要る状態として含める（issue #231）。
export function isHumanMergeWaiting(goal: Goal): boolean {
  if (goal.status !== GOAL_STATUS.AWAITING_MERGE) {
    return false;
  }
  return goal.mergeTaskLast !== TASK_STATUS.PENDING && goal.mergeTaskLast !== TASK_STATUS.RUNNING;
}

// 仕上げタスクの末尾状態が失敗系のときに、仕上げが止まった理由を示す文面を返す。
// ゴール一覧のカードと判断待ちのカードで同じ文面を使うため、末尾状態だけから決める。
const mergeTaskFailureNoteForLast = (mergeTaskLast: TaskStatus | undefined): string | undefined => {
  switch (mergeTaskLast) {
    case TASK_STATUS.FAILED:
      return "仕上げタスクが失敗しました。";
    case TASK_STATUS.EXCEEDED:
      return "仕上げタスクが上限超過で止まりました。";
    case TASK_STATUS.PR_FAILED:
      return "仕上げタスクのプルリクエスト作成が失敗しました。";
    default:
      return undefined;
  }
};

// 仕上げタスクが失敗系の状態で終わったことを示す文面（issue #231）。人のマージ待ちとして
// 出すときに、仕上げが止まった理由が分かるようにする。awaiting_merge でないゴールと、
// 失敗系でない末尾状態では undefined を返す。
export function mergeTaskFailureNote(goal: Goal): string | undefined {
  if (goal.status !== GOAL_STATUS.AWAITING_MERGE) {
    return undefined;
  }
  return mergeTaskFailureNoteForLast(goal.mergeTaskLast);
}

// 判断待ちのカードに出す、仕上げタスクの失敗を示す文面（issue #231）。マージ待ちの項目で、
// 仕上げタスクが失敗系の状態で終わったときだけ返す。それ以外の種別と末尾状態では
// undefined を返す。
export function pendingDecisionMergeFailureNote(decision: PendingDecision): string | undefined {
  if (decision.type !== PENDING_DECISION_TYPE.AWAITING_MERGE) {
    return undefined;
  }
  return mergeTaskFailureNoteForLast(decision.mergeTaskLast);
}
