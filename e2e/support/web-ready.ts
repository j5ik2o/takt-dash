import { setTimeout as delay } from "node:timers/promises";

export const waitForHttp = async (url: string, timeoutMs: number, hasExited: () => boolean): Promise<void> => {
  const deadline = Date.now() + timeoutMs;
  let lastError = "";
  while (Date.now() < deadline) {
    if (hasExited()) {
      throw new Error(`web が応答する前に終了しました。`);
    }
    try {
      const response = await fetch(url, { signal: AbortSignal.timeout(Math.max(1, deadline - Date.now())) });
      await response.body?.cancel();
      if (response.ok) {
        return;
      }
      lastError = `HTTP ${response.status}`;
    } catch (error) {
      lastError = String(error);
    }
    await delay(100);
  }
  throw new Error(`${url} が応答しませんでした: ${lastError}`);
};

// backend は起動直後の最初の集約を終えるまで概要を返せない。ポートの待ち受けだけでは
// 足りないため、レイアウトが backend 不達の告知を出さなくなるまで待つ。
export const waitForBackendReady = async (url: string, timeoutMs: number, hasExited: () => boolean): Promise<void> => {
  const deadline = Date.now() + timeoutMs;
  let lastError = "";
  while (Date.now() < deadline) {
    if (hasExited()) {
      throw new Error(`web が backend の応答を得る前に終了しました。`);
    }
    try {
      const response = await fetch(url, { signal: AbortSignal.timeout(Math.max(1, deadline - Date.now())) });
      const body = await response.text();
      if (response.ok && !body.includes("backend に接続できません")) {
        return;
      }
      lastError = `HTTP ${response.status}`;
    } catch (error) {
      lastError = String(error);
    }
    await delay(100);
  }
  throw new Error(`${url} が backend の応答を得られませんでした: ${lastError}`);
};
