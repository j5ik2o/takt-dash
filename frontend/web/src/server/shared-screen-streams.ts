import { createScreenStreams, type ScreenStreams } from "./screen-streams";

// 画面ごとの状態配信の登録簿は、プロセスに 1 つだけ置く（#79 A1・#385）。
// 通常の /api/state とアクティビティ専用通知 /api/activity/changes/v1 が同じ
// 登録簿を共有するため、経路を切り替えた同じ画面の古い WatchState を閉じられる。
export const sharedScreenStreams: ScreenStreams = createScreenStreams();

export { createScreenStreams };
