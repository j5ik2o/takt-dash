import assert from "node:assert/strict";
import { fork } from "node:child_process";
import { randomUUID } from "node:crypto";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { setTimeout as delay } from "node:timers/promises";
import { fileURLToPath } from "node:url";
import { waitForBackendReady, waitForHttp } from "../../../../e2e/support/web-ready.ts";
import { BACKEND_ADDR_ENV } from "../../src/grpc/client.ts";
import { webDirectory } from "./issue-79-production-web.mjs";

export function initialize({ directory }) {
  const path = join(directory, "activity-views.sqlite");
  const db = new DatabaseSync(path);
  try {
    db.exec("VACUUM");
  } finally {
    db.close();
  }
  // 試験ごとのファイルを区別する値。製品の配備識別子は製品用の接続補助が返す。
  return { path, id: randomUUID() };
}

const childModule = fileURLToPath(new URL("./issue-79-activity-bff-child.mjs", import.meta.url));
const startupTimeout = 15_000;

export async function startBff({ database, backendAddress, now, env = {} }) {
  assert.match(backendAddress, /^127\.0\.0\.1:\d+$/, "合成RPCをループバックで使う");
  const child = fork(childModule, [], {
    cwd: webDirectory,
    execArgv: [],
    env: { ...env, NODE_ENV: "production", NEXT_TELEMETRY_DISABLED: "1", [BACKEND_ADDR_ENV]: backendAddress },
    stdio: ["ignore", "ignore", "ignore", "ipc"],
  });
  let exited = false;
  let requestId = 0;
  const stopped = new Promise((resolve) => {
    child.once("exit", resolve);
    child.once("error", resolve);
  }).then(() => { exited = true; });
  const close = async () => {
    if (exited) return;
    if (child.connected) child.send({ type: "close" }, () => {});
    const ended = await Promise.race([stopped.then(() => true), delay(2_000, false, { ref: false })]);
    if (!ended) child.kill("SIGKILL");
    await stopped;
  };
  const command = (type, payload) => new Promise((resolve, reject) => {
    const request = ++requestId;
    const failure = () => finish(new Error(`隔離BFFの試験操作「${type}」に失敗しました`));
    const timeout = setTimeout(failure, startupTimeout);
    const finish = (error, reply) => {
      clearTimeout(timeout);
      child.off("message", receive);
      child.off("exit", failure);
      child.off("error", failure);
      if (error) reject(error);
      else resolve(reply);
    };
    const receive = (reply) => {
      if (reply.request !== request) return;
      if (reply.failed) failure();
      else finish(null, reply);
    };
    child.on("message", receive);
    child.once("exit", failure);
    child.once("error", failure);
    child.send({ type, request, ...payload }, (error) => { if (error) failure(); });
  });
  try {
    const { origin } = await command("start", { now, databasePath: database.path });
    // 子自身の listen 通知を得たあと、通常のE2Eと同じHTTP・RPC準備判定を使う。
    await waitForHttp(origin + "/", startupTimeout, () => exited);
    await waitForBackendReady(origin + "/", startupTimeout, () => exited);
    return { origin, pid: child.pid, close, setClock: (value) => command("clock", { now: value }) };
  } catch (error) {
    await close();
    throw error;
  }
}

export async function start(options) {
  const app = await startBff(options);
  return {
    ...app,
    setFault: async () => { throw new Error("製品の専用SQLiteへ障害を注入する試験接続が未実装です"); },
    setScope: async () => { throw new Error("製品の閲覧範囲を切り替える試験接続が未実装です"); },
  };
}
