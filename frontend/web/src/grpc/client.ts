import * as grpc from "@grpc/grpc-js";
import type { ClientReadableStream } from "@grpc/grpc-js";
import {
  TaktDashServiceClient,
  type AnswerInquiryRequest,
  type AnswerInquiryResponse,
  type ApproveGoalMergeRequest,
  type ApproveGoalMergeResponse,
  type ApproveGoalRegistrationRequest,
  type ApproveGoalRegistrationResponse,
  type DashboardState,
  type GetActivityResponse,
  type GetConversationRequest,
  type GetConversationResponse,
  type GetGoalDetailResponse,
  type GetProjectsResponse,
  type GetRunContentRequest,
  type GetRunContentResponse,
  type GetRunDetailResponse,
  type GetRunUpdatesRequest,
  type GetRunUpdatesResponse,
  type GetTaskDetailRequest,
  type GetTaskDetailResponse,
  type RejectGoalRegistrationRequest,
  type RejectGoalRegistrationResponse,
  type Run,
  WatchStateRequest,
} from "../proto/taktdash";
import type { TimingSink } from "../telemetry/timing";
import type { InstructionId, ReportFilename, RunSlug } from "../state/domain-primitives";
import type { RunLogCursor } from "../state/run-log-stream";
import { expectFound, timedUnary, unary } from "./unary";

export const BACKEND_ADDR_ENV = "TAKTDASH_BACKEND_ADDR";

// backend の gRPC 既定ポート。backend 側の待受設定が確定するまで tonic の慣例値を置き、
// 実環境では TAKTDASH_BACKEND_ADDR で必ず上書きできるようにする。
export const DEFAULT_BACKEND_ADDR = "127.0.0.1:50051";

// 書き込みの要求に設定する既定の期限。backend が固まっても無期限に待たないようにする。
export const DEFAULT_WRITE_DEADLINE_MS = 30_000;

export type BackendEnv = Record<string, string | undefined>;

export function resolveBackendAddress(env: BackendEnv): string {
  const configured = env[BACKEND_ADDR_ENV];
  return configured !== undefined && configured !== "" ? configured : DEFAULT_BACKEND_ADDR;
}

export {
  type BackendFailure,
  type BackendUnavailableKind,
  type BackendUnavailableSituation,
  BackendUnavailableError,
  backendUnavailableSituation,
  hasBackendResponded,
  markBackendResponded,
  resetBackendResponded,
} from "./backend-availability";

/** 指定した runSlug の run が backend に存在しないことを表す。ページは 404 を返す。 */
export class RunNotFoundError extends Error {
  constructor(runSlug: string) {
    super(`run「${runSlug}」は見つかりません。`);
    this.name = "RunNotFoundError";
  }
}

/** run のレポートか指示書の本文が backend に存在しないことを表す。Route Handler は 404 を返す。 */
export class RunContentNotFoundError extends Error {
  constructor(runSlug: string) {
    super(`run「${runSlug}」の本文は見つかりません。`);
    this.name = "RunContentNotFoundError";
  }
}

/** GetRunContent で本文を取得する対象。レポートか指示書のどちらか一方。 */
export type RunContentTarget = { report: ReportFilename } | { instruction: InstructionId };

// 計測の有無は呼び出しごとに決める。共有クライアントでも要求をまたいで計測が混ざらない。

/** 指定した goalId のゴールが backend に存在しないことを表す。ページは 404 を返す。 */
export class GoalNotFoundError extends Error {
  constructor(goalId: string) {
    super(`ゴール「${goalId}」は見つかりません。`);
    this.name = "GoalNotFoundError";
  }
}

/** 指定したプロジェクトとタスク名のタスクが backend に存在しないことを表す。ページは 404 を返す。 */
export class TaskNotFoundError extends Error {
  constructor(project: string, taskName: string) {
    super(`プロジェクト「${project}」のタスク「${taskName}」は見つかりません。`);
    this.name = "TaskNotFoundError";
  }
}

export type BackendClient = {
  getOverview(timing?: TimingSink): Promise<DashboardState>;
  getProjects(timing?: TimingSink): Promise<GetProjectsResponse>;
  // 判断待ちページは一覧だけを使うため、応答の state をそのまま返す。
  getPendingDecisions(timing?: TimingSink): Promise<DashboardState>;
  getActivity(timing?: TimingSink): Promise<GetActivityResponse>;
  getRunDetail(runSlug: string, timing?: TimingSink): Promise<GetRunDetailResponse>;
  getRunContent(runSlug: RunSlug, target: RunContentTarget): Promise<GetRunContentResponse>;
  // 位置を省くと、backend は全体を置き換える行を返す。recordVersion に 1 を渡すと記録の窓（v1）を要求する。
  // signal を渡すと、その中断を backend の呼び出しへ転送する。
  getRunUpdates(
    runSlug: RunSlug,
    cursor: RunLogCursor | undefined,
    recordVersion?: number,
    signal?: AbortSignal,
  ): Promise<GetRunUpdatesResponse>;
  getConversation(request: GetConversationRequest, timing?: TimingSink): Promise<GetConversationResponse>;
  getGoalDetail(goalId: string, timing?: TimingSink): Promise<GetGoalDetailResponse>;
  getTaskDetail(project: string, taskName: string, goalId?: string, timing?: TimingSink): Promise<GetTaskDetailResponse>;
  watchState(request?: Partial<WatchStateRequest>): ClientReadableStream<DashboardState>;
  answerInquiry(request: AnswerInquiryRequest): Promise<AnswerInquiryResponse>;
  approveGoalMerge(request: ApproveGoalMergeRequest): Promise<ApproveGoalMergeResponse>;
  approveGoalRegistration(request: ApproveGoalRegistrationRequest): Promise<ApproveGoalRegistrationResponse>;
  rejectGoalRegistration(request: RejectGoalRegistrationRequest): Promise<RejectGoalRegistrationResponse>;
  close(): Promise<void>;
};

export type CreateBackendClientOptions = {
  env?: BackendEnv;
  // 書き込みの要求に設定する期限（ミリ秒）。読み取りには適用しない。
  writeDeadlineMs?: number;
  /**
   * 読み取りの unary RPC の deadline（ミリ秒）。省略時は既定の有限値を用いる。GetRunDetail には
   * 効かない（GetRunDetail は runDetailDeadlineMs を使う）。
   * 応答を返さない backend で無期限に待たないため、テストからは短い値を注入する。
   */
  deadlineMs?: number;
  /**
   * GetRunDetail の deadline（ミリ秒）。省略時は RUN_DETAIL_DEADLINE_MS。テストからは短い値を注入する。
   */
  runDetailDeadlineMs?: number;
};

type CallOptionsFactory = () => grpc.CallOptions;

type ReadOperations = Pick<
  BackendClient,
  "getOverview" | "getProjects" | "getPendingDecisions" | "getActivity" | "getConversation"
>;

type RunOperations = Pick<BackendClient, "getRunDetail" | "getRunContent" | "getRunUpdates">;

type DetailOperations = Pick<BackendClient, "getGoalDetail" | "getTaskDetail">;

type WriteOperations = Pick<
  BackendClient,
  "answerInquiry" | "approveGoalMerge" | "approveGoalRegistration" | "rejectGoalRegistration"
>;

// unary RPC に付ける既定の deadline。backend 側の取得上限より長く、かつ有限にする。
const DEFAULT_UNARY_DEADLINE_MS = 30_000;

// GetRunDetail の deadline（issue #59・#180）。保存場所から読めない run の回り道は takt-mcp を
// 順に何回も呼ぶので、backend はこの RPC だけ総上限（backend/src/grpc/mod.rs の RUN_DETAIL_BUDGET、
// 45 秒）を持つ。それより 5 秒長くし、backend の DEADLINE_EXCEEDED（説明つき）が先に届くようにする。
export const RUN_DETAIL_DEADLINE_MS = 50_000;

/**
 * 公開射影の保証が無い詳細を、最小表示へ縮退させる（issue #80 A1）。
 *
 * 状態の列挙・件数・時刻だけを残し、自由文（タスク本文・要約・ログ末尾）、名前
 * （レポート名・ステップ名・現在ステップ）、ステップ本文は写さない。タスク名は
 * 固定の表示にする。レポートは件数と大きさだけを残し、名前は空にする
 * （画面は取得できない旨を出す）。
 */
export const toPublicDetail = (detail: GetRunDetailResponse): GetRunDetailResponse => ({
  ...detail,
  taskName: "タスク",
  taskText: "",
  summary: "",
  currentStep: undefined,
  logTail: "",
  stepLogs: detail.stepLogs.map((log) => ({ ...log, stepName: "ステップ", persona: "", content: "" })),
  reports: detail.reports.map((report) => ({ ...report, filename: "" })),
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
 * 行の存在と順番と位置は保ち、行の本文と道具名は写さない。記録は保証が無いため
 * 採らず、版は 0 として扱う。
 */
const toPublicUpdates = (updates: GetRunUpdatesResponse): GetRunUpdatesResponse => ({
  ...updates,
  lines: updates.lines.map((line) => ({ ...line, text: "" })),
  records: [],
  recordVersion: 0,
  activity: updates.activity === undefined ? undefined : { ...updates.activity, latestTool: undefined },
});

// run を対象にする RPC の結果から「run が見つからない」を作る。
const expectRun = <Response extends { runSlug: string }>(
  runSlug: string,
  call: () => Promise<Response>,
): Promise<Response> =>
  expectFound(call, () => new RunNotFoundError(runSlug), (response) => response.runSlug === runSlug);


function createReadOperations(client: TaktDashServiceClient, readOptions: CallOptionsFactory): ReadOperations {
  return {
    getOverview: async (timing) =>
      toPublicState(
        await timedUnary(timing, "GetOverview", () =>
          unary<object, DashboardState>(
            (request, metadata, callOptions, callback) =>
              client.getOverview(request, metadata, callOptions, callback),
            {},
            readOptions(),
          ),
        ),
      ),
    getProjects: async (timing) => {
      const response = await timedUnary(timing, "GetProjects", () =>
        unary<object, GetProjectsResponse>(
          (request, metadata, callOptions, callback) => client.getProjects(request, metadata, callOptions, callback),
          {},
          readOptions(),
        ),
      );
      return response.state === undefined ? response : { ...response, state: toPublicState(response.state) };
    },
    getPendingDecisions: async (timing) => {
      const response = await timedUnary(timing, "GetPendingDecisions", () =>
        unary<object, { state: DashboardState | undefined }>(
          (request, metadata, callOptions, callback) =>
            client.getPendingDecisions(request, metadata, callOptions, callback),
          {},
          readOptions(),
        ),
      );
      if (response.state === undefined) {
        throw new Error("GetPendingDecisions の応答に state がありません。");
      }
      return toPublicState(response.state);
    },
    getActivity: (timing) =>
      timedUnary(timing, "GetActivity", () =>
        unary<object, GetActivityResponse>(
          (request, metadata, callOptions, callback) => client.getActivity(request, metadata, callOptions, callback),
          {},
          readOptions(),
        ),
      ),
    getConversation: (request, timing) =>
      timedUnary(timing, "GetConversation", () =>
        unary<GetConversationRequest, GetConversationResponse>(
          (value, metadata, callOptions, callback) =>
            client.getConversation(value, metadata, callOptions, callback),
          {
            project: request.project,
            sessionId: request.sessionId,
            afterSeq: request.afterSeq,
            limit: request.limit,
          },
          readOptions(),
        ),
      ),
  };
}

// runSlug で1件の run を引く読み取り。NOT_FOUND と runSlug の不一致を、run か本文の「見つからない」エラーへ写す。
function createRunOperations(
  client: TaktDashServiceClient,
  readOptions: CallOptionsFactory,
  runDetailOptions: CallOptionsFactory,
): RunOperations {
  return {
    getRunDetail: async (runSlug, timing) => {
      const detail = await expectRun(runSlug, () =>
        timedUnary(timing, "GetRunDetail", () =>
          unary<{ runSlug: string }, GetRunDetailResponse>(
            (request, metadata, callOptions, callback) =>
              client.getRunDetail(request, metadata, callOptions, callback),
            { runSlug },
            runDetailOptions(),
          ),
        ),
      );
      // 公開射影の保証が無い（旧 backend の）詳細は、自由文・名前・本文を写さない最小表示へ
      // 縮退してから返す（issue #80 A1）。保証版 1 の詳細はそのまま返す。
      return detail.publicProjectionVersion === 1 ? detail : toPublicDetail(detail);
    },
    getRunContent: (runSlug, target) => {
      const request: GetRunContentRequest =
        "report" in target ? { runSlug, reportFilename: target.report } : { runSlug, instructionId: target.instruction };
      return expectFound(
        () =>
          unary<GetRunContentRequest, GetRunContentResponse>(
            (unaryRequest, metadata, callOptions, callback) =>
              client.getRunContent(unaryRequest, metadata, callOptions, callback),
            request,
            readOptions(),
          ),
        () => new RunContentNotFoundError(runSlug),
        (content) => content.runSlug === runSlug,
      );
    },
    getRunUpdates: async (runSlug, cursor, recordVersion = 0, signal?: AbortSignal) => {
      const request: GetRunUpdatesRequest = {
        runSlug,
        recordVersion,
        ...(cursor === undefined ? {} : { epoch: cursor.epoch, afterSequence: cursor.sequence }),
      };
      const updates = await expectRun(runSlug, () =>
        unary<GetRunUpdatesRequest, GetRunUpdatesResponse>(
          (unaryRequest, metadata, callOptions, callback) =>
            client.getRunUpdates(unaryRequest, metadata, callOptions, callback),
          request,
          // 追記分も backend の総上限（45 秒）に合わせ、Web は 50 秒まで待つ（issue #80 A1）。
          runDetailOptions(),
          signal,
        ),
      );
      // 公開射影の保証が無い（旧 backend の）追記分は、行の本文を写さない最小表示へ
      // 縮退してから返す（issue #80 A1）。保証版 1 の追記分はそのまま返す。
      return updates.publicProjectionVersion === 1 ? updates : toPublicUpdates(updates);
    },
  };
}

// 1件を識別子で引く読み取り。NOT_FOUND と識別子の不一致を、対象ごとの「見つからない」エラーへ写す。
function createDetailOperations(client: TaktDashServiceClient, readOptions: CallOptionsFactory): DetailOperations {
  return {
    getGoalDetail: (goalId, timing) =>
      expectFound(
        () =>
          timedUnary(timing, "GetGoalDetail", () =>
            unary<{ goalId: string }, GetGoalDetailResponse>(
              (request, metadata, callOptions, callback) =>
                client.getGoalDetail(request, metadata, callOptions, callback),
              { goalId },
              readOptions(),
            ),
          ),
        () => new GoalNotFoundError(goalId),
        (detail) => detail.goalId === goalId,
      ),
    getTaskDetail: (project, taskName, goalId, timing) => {
      const request: GetTaskDetailRequest =
        goalId === undefined ? { project, taskName } : { project, taskName, goalId };
      return expectFound(
        () =>
          timedUnary(timing, "GetTaskDetail", () =>
            unary<GetTaskDetailRequest, GetTaskDetailResponse>(
              (unaryRequest, metadata, callOptions, callback) =>
                client.getTaskDetail(unaryRequest, metadata, callOptions, callback),
              request,
              readOptions(),
            ),
          ),
        () => new TaskNotFoundError(project, taskName),
        (detail) =>
          detail.project === project &&
          detail.taskName === taskName &&
          (goalId === undefined || detail.goalId === goalId),
      );
    },
  };
}

function createWriteOperations(client: TaktDashServiceClient, writeOptions: CallOptionsFactory): WriteOperations {
  return {
    answerInquiry: (request) =>
      unary<AnswerInquiryRequest, AnswerInquiryResponse>(
        (req, metadata, callOptions, callback) => client.answerInquiry(req, metadata, callOptions, callback),
        request,
        writeOptions(),
      ),
    approveGoalMerge: (request) =>
      unary<ApproveGoalMergeRequest, ApproveGoalMergeResponse>(
        (req, metadata, callOptions, callback) => client.approveGoalMerge(req, metadata, callOptions, callback),
        request,
        writeOptions(),
      ),
    approveGoalRegistration: (request) =>
      unary<ApproveGoalRegistrationRequest, ApproveGoalRegistrationResponse>(
        (req, metadata, callOptions, callback) =>
          client.approveGoalRegistration(req, metadata, callOptions, callback),
        request,
        writeOptions(),
      ),
    rejectGoalRegistration: (request) =>
      unary<RejectGoalRegistrationRequest, RejectGoalRegistrationResponse>(
        (req, metadata, callOptions, callback) =>
          client.rejectGoalRegistration(req, metadata, callOptions, callback),
        request,
        writeOptions(),
      ),
  };
}

export function createBackendClient(options: CreateBackendClientOptions = {}): BackendClient {
  const env = options.env ?? process.env;
  const address = resolveBackendAddress(env);
  const deadlineMs = options.deadlineMs ?? DEFAULT_UNARY_DEADLINE_MS;
  const readOptions = (): grpc.CallOptions => ({ deadline: Date.now() + deadlineMs });
  const runDetailDeadlineMs = options.runDetailDeadlineMs ?? RUN_DETAIL_DEADLINE_MS;
  const runDetailOptions = (): grpc.CallOptions => ({ deadline: Date.now() + runDetailDeadlineMs });
  const client = new TaktDashServiceClient(address, grpc.credentials.createInsecure());
  const writeDeadlineMs = options.writeDeadlineMs ?? DEFAULT_WRITE_DEADLINE_MS;
  const writeOptions = (): grpc.CallOptions => ({ deadline: Date.now() + writeDeadlineMs });

  return {
    ...createReadOperations(client, readOptions),
    ...createRunOperations(client, readOptions, runDetailOptions),
    ...createDetailOperations(client, readOptions),
    watchState: (request: Partial<WatchStateRequest> = {}) =>
      client.watchState(WatchStateRequest.fromPartial(request)),
    ...createWriteOperations(client, writeOptions),
    close: () =>
      new Promise<void>((resolve) => {
        client.close();
        resolve();
      }),
  };
}

// プロセスで1つのクライアントを使い回す。RSC と Route Handler は同じプロセスで動くため、
// 要求ごとに接続を作り直さず、gRPC の接続を再利用する。
let sharedClient: BackendClient | undefined;

/** プロセス共有のバックエンドクライアントを返す。無ければ生成する。 */
export function getBackendClient(): BackendClient {
  if (sharedClient === undefined) {
    sharedClient = createBackendClient();
  }
  return sharedClient;
}

/** プロセス共有のクライアントを破棄する。テストのリセットとプロセス終了だけが呼ぶ。 */
export async function closeBackendClient(): Promise<void> {
  const client = sharedClient;
  sharedClient = undefined;
  if (client !== undefined) {
    await client.close();
  }
}
