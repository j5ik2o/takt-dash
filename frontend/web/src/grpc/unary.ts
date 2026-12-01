// backend の unary RPC を呼ぶ共通処理。接続できない失敗の分類、応答の記録、計測、
// 1件を引く RPC の「見つからない」の判定を受け持ち、操作ごとの組み立ては client.ts が持つ。
import * as grpc from "@grpc/grpc-js";
import type { TimingSink } from "../telemetry/timing";
import { BackendUnavailableError, markBackendResponded } from "./backend-availability";

const isConnectionFailure = (error: grpc.ServiceError): boolean =>
  error.code === grpc.status.UNAVAILABLE ||
  error.code === grpc.status.DEADLINE_EXCEEDED ||
  isUnsupportedFailure(error);

// Remote / Unknown の所属で直接読みが未対応のとき、backend は UNIMPLEMENTED と固定の
// 分類名（x-takt-dash-failure）を返します。通常の未実装と区別できる分類名がある場合だけ、
// 接続できない失敗と同じく画面で扱える失敗にします（issue #281 設計書 §5.1）。
const isUnsupportedFailure = (error: grpc.ServiceError): boolean => {
  if (error.code !== grpc.status.UNIMPLEMENTED) {
    return false;
  }
  const classified = error.metadata?.get("x-takt-dash-failure")?.[0];
  return typeof classified === "string" && classified.startsWith("run-files-unsupported-");
};

// server が応答として UNAVAILABLE を返した場合は応答ヘッダが metadata に載る。
// 接続自体が成立しない transport 失敗では metadata が空になる。この差で分類する。
const hasResponseMetadata = (error: grpc.ServiceError): boolean => {
  const metadata = error.metadata;
  if (metadata === undefined || metadata === null) {
    return false;
  }
  return Object.keys(metadata.getMap()).length > 0;
};

const toBackendUnavailable = (error: grpc.ServiceError): BackendUnavailableError => {
  // backend が付けた失敗の分類（issue #80 A1）だけを取り出す。元の文面は取り込まない。
  const classified = error.metadata?.get("x-takt-dash-failure")?.[0];
  // 分類のメタデータが無い期限切れは、この BFF 自身の deadline に達したもの（共有の
  // セッション再確立を待つ後続の要求など）であり、上流の遅れとは断定しない。
  // 分類は、backend が明示したものだけを使う（issue #80 A1）。
  const failureClass = typeof classified === "string" ? classified : undefined;
  return new BackendUnavailableError(
    error,
    hasResponseMetadata(error) ? "server" : "transport",
    typeof error.details === "string" ? error.details : "",
    error.code === grpc.status.DEADLINE_EXCEEDED ? "no-response" : "unreachable",
    failureClass,
  );
};

export const unary = <Request, Response>(
  invoke: (
    request: Request,
    metadata: grpc.Metadata,
    options: grpc.CallOptions,
    callback: (error: grpc.ServiceError | null, response: Response) => void,
  ) => unknown,
  request: Request,
  options: grpc.CallOptions,
  signal?: AbortSignal,
): Promise<Response> =>
  new Promise<Response>((resolve, reject) => {
    if (signal?.aborted === true) {
      reject(new Error("要求が取り消されました。"));
      return;
    }
    const call = invoke(request, new grpc.Metadata(), options, (error, response) => {
      signal?.removeEventListener("abort", onAbort);
      if (error) {
        reject(isConnectionFailure(error) ? toBackendUnavailable(error) : error);
        return;
      }
      markBackendResponded();
      resolve(response);
    }) as { cancel?: () => void } | undefined;
    // 呼び出し側の中断（ブラウザーの切断など）を backend の呼び出しへ転送する。
    const onAbort = () => {
      try {
        call?.cancel?.();
      } catch {
        // 取り消し自体の失敗は、応答側の結果で判断する。
      }
    };
    signal?.addEventListener("abort", onAbort, { once: true });
  });

export const timedUnary = async <Response>(
  timing: TimingSink | undefined,
  rpc: string,
  run: () => Promise<Response>,
): Promise<Response> => {
  if (timing === undefined) {
    return run();
  }
  const startedAt = performance.now();
  try {
    return await run();
  } finally {
    timing.recordRpc({ rpc, durationMs: performance.now() - startedAt });
  }
};

// 1件を識別子で引く RPC の結果から「見つからない」を作る。backend の NOT_FOUND と、要求と違う
// 対象の応答を notFound のエラーにし、backend を利用できない失敗はそのまま投げる。
export const expectFound = async <Response>(
  call: () => Promise<Response>,
  notFound: () => Error,
  isRequested: (response: Response) => boolean,
): Promise<Response> => {
  const response = await call().catch((error: unknown) => {
    if (!(error instanceof BackendUnavailableError) && (error as grpc.ServiceError).code === grpc.status.NOT_FOUND) {
      throw notFound();
    }
    throw error;
  });
  if (!isRequested(response)) {
    throw notFound();
  }
  return response;
};
