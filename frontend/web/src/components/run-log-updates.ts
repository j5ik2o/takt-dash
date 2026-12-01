// run 詳細のログの追記分を取りに行くポーリングの制御。
//
// 開いている run 詳細の分だけ、一定間隔で前回の続きの位置を送って追記分を取り、画面の状態へ
// 適用する。間隔と停止（前回の取得が終わるまで次を始めない、abort 後は取得も適用もしない）は
// startPolling に従う。ログが残っていない run は取得を始めず、取得の途中でログが残っていないと
// 分かったら、その応答を適用して止まる。取得に失敗した間は直前の状態を保ち、次の成功で続きから
// 再開する。
//
// v0 で確定した後は、状態が立てる印に従って、位置なしの v1 で1回だけ探索する。探索の応答が
// 旧版（v0）なら、確定済みの行・位置・活動を保ったまま通常の v0 取得へ戻る。探索が通信失敗でも
// 同じである。探索の応答が未知の版なら、従来の未知版の扱い（位置なしの v0 を一度試す）へ渡す。
import {
  applyRunUpdates,
  runLogRequestVersion,
  type RunLogCursor,
  type RunLogView,
  type RunUpdates,
} from "../state/run-log-stream";
import { startPolling, type PollingHandle } from "./polling";

export type StartRunLogUpdatesOptions = {
  signal: AbortSignal;
  intervalMs: number;
  initialView: RunLogView;
  fetchUpdates: (cursor: RunLogCursor | undefined, recordVersion: number) => Promise<RunUpdates>;
  onView: (view: RunLogView) => void;
  onError: (error: unknown) => void;
};

export function startRunLogUpdates(options: StartRunLogUpdatesOptions): PollingHandle {
  if (options.initialView.logsRemoved) {
    return { stop: () => {} };
  }
  let view = options.initialView;
  let probing = false;
  const polling: PollingHandle = startPolling({
    intervalMs: options.intervalMs,
    signal: options.signal,
    load: () => {
      probing = view.v1Probe === true;
      return options.fetchUpdates(probing ? undefined : view.cursor, runLogRequestVersion(view));
    },
    onValue: (updates) => {
      if (probing) {
        probing = false;
        const version = updates.recordVersion;
        if (version === 0 || version === undefined) {
          if (updates.logsRemoved) {
            // 探索への応答でも logsRemoved は版の判定より先に採用し、表示を
            // 消して自動取得を止めます。
            view = applyRunUpdates({ ...view, v1Probe: false }, updates);
            options.onView(view);
            polling.stop();
            return;
          }
          // 探索への旧版の応答は表示へ混ぜません。印だけを解き、確定済みの
          // 位置から通常の v0 取得を再開します。
          view = { ...view, v1Probe: false };
          return;
        }
        view = applyRunUpdates({ ...view, v1Probe: false }, updates);
      } else {
        view = applyRunUpdates(view, updates);
      }
      options.onView(view);
      if (view.logsRemoved || view.unsupportedVersion === true) {
        polling.stop();
      }
    },
    onError: (error) => {
      if (probing) {
        // 探索の通信失敗では、確定済みの表示と位置を保って通常取得へ戻ります。
        // 探索だけの失敗は、通常取得の失敗として通知しません。
        probing = false;
        view = { ...view, v1Probe: false };
        return;
      }
      options.onError(error);
    },
  });
  return polling;
}
