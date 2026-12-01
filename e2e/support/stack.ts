import { spawn, type ChildProcess } from "node:child_process";
import { closeSync, openSync, readFileSync } from "node:fs";
import { appendFile, mkdir, mkdtemp, readFile, rename, rm, writeFile } from "node:fs/promises";
import { createServer, connect, type AddressInfo, type Server } from "node:net";
import os from "node:os";
import path from "node:path";
import {
  buildMockState,
  buildRunFiles,
  PROJECT_ABOUT,
  PROJECT_NAME,
  RUN_BODY_LOG,
  RUN_SLUG,
  SERVER_ID,
  SERVER_NAME,
  toJsonLines,
} from "./fixture";

// リポジトリのルートは e2e/support から2階層上。ビルド済み成果物と実行ファイルをここから解決する。
const REPO_ROOT = path.resolve(__dirname, "../..");
const BACKEND_BIN = path.join(REPO_ROOT, "target", "debug", "takt-dash-backend");
const MOCK_SERVER_SCRIPT = path.join(REPO_ROOT, "backend", "tests", "mock_mcp_server.mjs");
const MOCK_PROXY_SCRIPT = path.join(REPO_ROOT, "e2e", "support", "mock-proxy.mjs");
const WEB_DIR = path.join(REPO_ROOT, "frontend", "web");
const NEXT_BIN = path.join(WEB_DIR, "node_modules", ".bin", "next");

export type ToolCall = {
  name: string;
  arguments: Record<string, unknown>;
};

export type Stack = {
  backendAddress: string;
  webUrl: string;
  // ループバック以外のアドレス（LAN など）で同じ Web を開く URL。該当するインタフェースが無ければ undefined。
  lanWebUrl: string | undefined;
  projectDir: string;
  readCalls: () => Promise<ToolCall[]>;
  // Inspect only this fixture's process output, without exposing log text in test failures.
  diagnosticsContainAny: (markers: readonly string[]) => Promise<boolean>;
  updateState: (mutate: (state: Record<string, unknown>) => Record<string, unknown>) => Promise<void>;
  // 実行中の run（RUN_SLUG）の本体ログの末尾へ、レコードを1行ずつ追記する。
  // run のファイルを書く既定の状態（mockState を渡さない起動）でだけ使える。
  appendRunLog: (records: readonly Record<string, unknown>[]) => Promise<void>;
  setMockDelay: (ms: number) => Promise<void>;
  stopMock: () => Promise<void>;
  stopBackend: () => Promise<void>;
  stop: () => Promise<void>;
};

type ProcessEnv = { [key: string]: string | undefined };

let tempCounter = 0;

const delay = (ms: number): Promise<void> => new Promise((resolve) => setTimeout(resolve, ms));

// ループバック以外の IPv4 アドレスを1つ選ぶ。私設アドレス（LAN）を優先する。
const PRIVATE_IPV4 = /^(10\.|192\.168\.|172\.(1[6-9]|2\d|3[01])\.)/;
const nonLoopbackAddress = (): string | undefined => {
  const addresses = Object.values(os.networkInterfaces())
    .flatMap((entries) => entries ?? [])
    .filter((entry) => entry.family === "IPv4" && !entry.internal)
    .map((entry) => entry.address);
  return addresses.find((address) => PRIVATE_IPV4.test(address)) ?? addresses[0];
};

// 空きポートで listen したソケットを返す。番号を読むまで握っておくために使う。
const listenOnFreePort = (host: string): Promise<Server> =>
  new Promise((resolve, reject) => {
    const server = createServer();
    server.once("error", reject);
    server.listen(0, host, () => resolve(server));
  });

const closeServer = (server: Server): Promise<void> =>
  new Promise((resolve, reject) => server.close((error) => (error === undefined ? resolve() : reject(error))));

// 実行時に空きポートを確保する。固定ポート（本番や並行タスクが使う）を避ける。
// 待ち受けるホストごとに、すべてのソケットを開いたまま番号を読んでから閉じる。1つずつ閉じてから
// 次を取ると、閉じたばかりの番号が次にも返り、同じ番号を2つのプロセスへ渡してしまう（#479）。
// ホストが違うと OS は同じ番号を返しうるため、取った番号と exclude に重なる番号は握ったまま取り直す。
const freePorts = async (hosts: readonly string[], exclude: readonly number[] = []): Promise<number[]> => {
  const held: Server[] = [];
  const taken = new Set(exclude);
  const ports: number[] = [];
  try {
    for (const host of hosts) {
      for (;;) {
        const server = await listenOnFreePort(host);
        held.push(server);
        const port = (server.address() as AddressInfo).port;
        if (!taken.has(port)) {
          taken.add(port);
          ports.push(port);
          break;
        }
      }
    }
    return ports;
  } finally {
    await Promise.all(held.map(closeServer));
  }
};

// web が番号を取られて起動に失敗したとき（EADDRINUSE）に、番号を取り直して起動し直す回数の上限。
const WEB_START_ATTEMPTS = 3;

const canConnect = (port: number): Promise<boolean> =>
  new Promise((resolve) => {
    const socket = connect({ host: "127.0.0.1", port });
    socket.once("connect", () => {
      socket.destroy();
      resolve(true);
    });
    socket.once("error", () => {
      socket.destroy();
      resolve(false);
    });
  });

const waitForPort = async (port: number, timeoutMs: number, what: string, hasExited: () => boolean): Promise<void> => {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (hasExited()) {
      throw new Error(`${what} が待ち受ける前に終了しました。`);
    }
    if (await canConnect(port)) {
      return;
    }
    await delay(100);
  }
  throw new Error(`${what} が 127.0.0.1:${port} で待ち受けませんでした。`);
};

const waitForHttp = async (url: string, timeoutMs: number, hasExited: () => boolean): Promise<void> => {
  const deadline = Date.now() + timeoutMs;
  let lastError = "";
  while (Date.now() < deadline) {
    if (hasExited()) {
      throw new Error(`web が応答する前に終了しました。`);
    }
    try {
      const response = await fetch(url);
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

// next start は自身の listen が終わったとき（listening）に「Ready in」をログへ出す。HTTP の応答だけを
// 待つと、番号を先に取った別のプロセスの応答を web の起動と取り違えるため、先にこのログを待つ。
const waitForWebListening = async (logPath: string, timeoutMs: number, hasExited: () => boolean): Promise<void> => {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (hasExited()) {
      throw new Error(`web が待ち受ける前に終了しました。`);
    }
    if ((await readFile(logPath, "utf8").catch(() => "")).includes("Ready in")) {
      return;
    }
    await delay(100);
  }
  throw new Error(`web が ${logPath} に待ち受けの開始を記録しませんでした。`);
};

// backend は起動直後の最初の集約を終えるまで概要を返せない。ポートの待ち受けだけでは
// 足りないため、レイアウトが backend 不達の告知を出さなくなるまで待つ。
const waitForBackendReady = async (url: string, timeoutMs: number, hasExited: () => boolean): Promise<void> => {
  const deadline = Date.now() + timeoutMs;
  let lastError = "";
  while (Date.now() < deadline) {
    if (hasExited()) {
      throw new Error(`web が backend の応答を得る前に終了しました。`);
    }
    try {
      const response = await fetch(url);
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

const isAlive = (pid: number): boolean => {
  try {
    process.kill(pid, 0);
    return true;
  } catch (error) {
    return (error as { code?: string }).code === "EPERM";
  }
};

const waitForExit = async (pid: number, timeoutMs: number): Promise<boolean> => {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (!isAlive(pid)) {
      return true;
    }
    await delay(50);
  }
  return !isAlive(pid);
};

// detached で起動した子はプロセスグループの先頭になる。グループごと止めて取りこぼしを防ぐ。
const signalGroup = (pid: number, signal: "SIGTERM" | "SIGKILL"): void => {
  try {
    process.kill(-pid, signal);
  } catch {
    try {
      process.kill(pid, signal);
    } catch {
      // 既に終了している。
    }
  }
};

const stopGroup = async (pid: number): Promise<void> => {
  signalGroup(pid, "SIGTERM");
  if (await waitForExit(pid, 5_000)) {
    return;
  }
  signalGroup(pid, "SIGKILL");
  await waitForExit(pid, 5_000);
};

const stopPid = async (pid: number): Promise<void> => {
  try {
    process.kill(pid, "SIGTERM");
  } catch {
    // 既に終了している。
  }
  if (await waitForExit(pid, 3_000)) {
    return;
  }
  try {
    process.kill(pid, "SIGKILL");
  } catch {
    // 既に終了している。
  }
  await waitForExit(pid, 3_000);
};

const readMockPid = async (pidFile: string): Promise<number | undefined> => {
  try {
    const pid = Number((await readFile(pidFile, "utf8")).trim());
    return Number.isInteger(pid) && pid > 0 ? pid : undefined;
  } catch {
    return undefined;
  }
};

const readMockPidSync = (pidFile: string): number | undefined => {
  try {
    const pid = Number(readFileSync(pidFile, "utf8").trim());
    return Number.isInteger(pid) && pid > 0 ? pid : undefined;
  } catch {
    return undefined;
  }
};

const spawnWithLog = (
  command: string,
  args: string[],
  cwd: string,
  logPath: string,
  env: ProcessEnv,
): ChildProcess => {
  const fd = openSync(logPath, "a");
  try {
    const child = spawn(command, args, {
      cwd,
      env,
      detached: true,
      stdio: ["ignore", fd, fd],
    });
    return child;
  } finally {
    closeSync(fd);
  }
};

const logTail = async (logPath: string): Promise<string> => {
  try {
    const text = await readFile(logPath, "utf8");
    return text.slice(-2_000);
  } catch {
    return "";
  }
};

// 設定へ書き出すプロジェクト。テスト専用に複数件を指定できるようにし、既定は現行の1件のまま。
export type StackProject = {
  name: string;
  about: string;
  subdirectory?: string;
};

// 開始するスタックの構成。プロジェクトを渡すとその件数・内容で起動し、
// 省略すると既定の1プロジェクト（PROJECT_NAME / PROJECT_ABOUT）で起動する。
// serverName を渡すと、その名前でサーバーを設定する（長いサーバー名の表示を測る検証用）。
// mockState を渡すと起動時のモックの状態をその関数で作り、省略すると既定の buildMockState を使う。
export type StartStackOptions = {
  projects?: readonly StackProject[];
  serverName?: string;
  mockState?: (now: Date) => Record<string, unknown>;
  // backend の起動前に、一時ホーム（manager の会話の保存先）へ記録を置く。
  seedHome?: (homeDir: string, projectDir: string) => Promise<void>;
  // web を起動する直前に、その回に使う番号を受け取る。番号の取り合いを再現するテスト（#479）だけが使う。
  beforeWebStart?: (port: number) => Promise<void>;
};

type StackConfigInput = {
  backendAddress: string;
  projectDir: string;
  statePath: string;
  callsPath: string;
  mockPidPath: string;
  delayPath: string;
  projects: readonly StackProject[];
  serverName: string;
};

const buildConfig = (input: StackConfigInput): Record<string, unknown> => ({
  mcpServers: {
    [SERVER_ID]: {
      command: "node",
      args: [
        MOCK_PROXY_SCRIPT,
        "--delay-file",
        input.delayPath,
        "--",
        MOCK_SERVER_SCRIPT,
        "--state",
        input.statePath,
        "--calls",
        input.callsPath,
        "--pid-file",
        input.mockPidPath,
      ],
      env: {},
      fileHost: "local",
    },
  },
  servers: {
    [SERVER_ID]: { name: input.serverName, kind: "mac-mini", concurrency: 1 },
  },
  projects: input.projects.map((project) => ({
    name: project.name, server: SERVER_ID, about: project.about, cwd: path.join(input.projectDir, project.subdirectory ?? ""),
  })),
  intervalSeconds: 1,
  // 応答なしの判定は本番の既定（3回・120秒）だと待ち時間がテストの上限に収まらないため、
  // 固定の fixture では短い値にして画面の遷移だけを観測する。
  thresholds: { pendingDecisionStaleMinutes: 240, runLogSilentMinutes: 10, connectionFailureCount: 1, connectionDelaySeconds: 1 },
  listen: input.backendAddress,
});

export async function startStack(options: StartStackOptions = {}): Promise<Stack> {
  // 状態・設定・SQLite・ログは実行ごとの一時ディレクトリへ置き、リポジトリ内に残さない。
  const tempDir = await mkdtemp(path.join(os.tmpdir(), "taktdash-e2e-"));
  const projectDir = path.join(tempDir, "project");
  await mkdir(projectDir, { recursive: true });
  const statePath = path.join(tempDir, "state.json");
  const configPath = path.join(tempDir, "config.json");
  const sqlitePath = path.join(tempDir, "db.sqlite");
  const callsPath = path.join(tempDir, "calls.jsonl");
  const mockPidPath = path.join(tempDir, "mock.pid");
  const delayPath = path.join(tempDir, "mock-delay.json");
  const backendLog = path.join(tempDir, "backend.log");
  // web を起動し直したときに前の回の EADDRINUSE を読まないよう、ログは回ごとに分ける。
  let webLog = path.join(tempDir, "web.log");
  const homeDir = path.join(tempDir, "home");
  const runDir = path.join(projectDir, ".takt", "runs", RUN_SLUG);
  const runBodyLogPath = path.join(runDir, "logs", RUN_BODY_LOG);

  let backend: ChildProcess | undefined;
  let web: ChildProcess | undefined;
  let backendExited = false;

  const stopBackendProcess = async (): Promise<void> => {
    if (backend?.pid !== undefined) {
      await stopGroup(backend.pid);
    }
  };

  // backend は読み取り失敗の次のサイクルでモックを起動し直すため、停止済みフラグでは
  // 短絡せず毎回 pid ファイルを読む。既に終了している pid を指していても失敗しない。
  const stopMockProcess = async (): Promise<void> => {
    const mockPid = await readMockPid(mockPidPath);
    if (mockPid !== undefined) {
      await stopPid(mockPid);
    }
  };

  const readCalls = async (): Promise<ToolCall[]> => {
    let text: string;
    try {
      text = await readFile(callsPath, "utf8");
    } catch (error) {
      if ((error as { code?: string }).code === "ENOENT") {
        return [];
      }
      throw error;
    }
    const endsWithNewline = text.endsWith("\n");
    const lines = text.split("\n");
    if (endsWithNewline) {
      lines.pop();
    }
    const calls: ToolCall[] = [];
    for (const [index, line] of lines.entries()) {
      if (line.trim() === "") {
        continue;
      }
      try {
        calls.push(JSON.parse(line) as ToolCall);
      } catch (error) {
        // 追記途中の末尾1行だけは、次の書き込みで完成するため読み飛ばす。
        if (!endsWithNewline && index === lines.length - 1) {
          continue;
        }
        throw error;
      }
    }
    return calls;
  };

  // 状態ファイルと遅延ファイルは読み手が毎回 JSON.parse するため、同じディレクトリの
  // 一時ファイルへ書いて rename し、途中状態の JSON を読ませない。
  const writeFileAtomically = async (targetPath: string, content: string, prefix: string): Promise<void> => {
    const tempPath = path.join(path.dirname(targetPath), `${prefix}.${process.pid}.${tempCounter}.tmp`);
    tempCounter += 1;
    await writeFile(tempPath, content, "utf8");
    try {
      await rename(tempPath, targetPath);
    } catch (error) {
      await rm(tempPath, { force: true });
      throw error;
    }
  };

  // backend は実行中の run を run のファイルから組み立てるため、モックの状態と同じ run を
  // プロジェクトの .takt へ書く。backend の起動前に用意し、最初の読み取りから一覧に載せる。
  const writeRunFiles = async (now: Date): Promise<void> => {
    const files = buildRunFiles(now);
    await mkdir(path.dirname(runBodyLogPath), { recursive: true });
    await writeFile(path.join(projectDir, ".takt", "tasks.yaml"), files.tasksYaml, "utf8");
    await writeFile(path.join(runDir, "meta.json"), JSON.stringify(files.meta), "utf8");
    await writeFile(runBodyLogPath, toJsonLines(files.bodyLogRecords), "utf8");
  };

  // 1回の appendFile で完結した行だけを書き、backend に書きかけの行を読ませない。
  const appendRunLog = async (records: readonly Record<string, unknown>[]): Promise<void> => {
    await appendFile(runBodyLogPath, toJsonLines(records), "utf8");
  };

  const updateState = async (
    mutate: (state: Record<string, unknown>) => Record<string, unknown>,
  ): Promise<void> => {
    const current = JSON.parse(await readFile(statePath, "utf8")) as Record<string, unknown>;
    await writeFileAtomically(statePath, JSON.stringify(mutate(current)), "state");
  };

  // ラッパーは転送する行ごとに遅延ファイルを読むため、モックを起動し直さずに量を変えられる。
  const setMockDelay = async (ms: number): Promise<void> => {
    const stdoutDelayMs = Number.isFinite(ms) && ms > 0 ? ms : 0;
    await writeFileAtomically(delayPath, JSON.stringify({ stdoutDelayMs }), "mock-delay");
  };

  const cleanup = async (): Promise<void> => {
    if (web?.pid !== undefined) {
      await stopGroup(web.pid);
    }
    await stopBackendProcess();
    await stopMockProcess();
    await rm(tempDir, { recursive: true, force: true });
  };

  // process.exit は finally を迂回するため、同期の最終手段を exit にだけ用意する。
  const onExit = (): void => {
    for (const pid of [web?.pid, backend?.pid]) {
      if (pid !== undefined) {
        signalGroup(pid, "SIGKILL");
      }
    }
    const killed = readMockPidSync(mockPidPath);
    if (killed !== undefined) {
      try {
        process.kill(killed, "SIGKILL");
      } catch {
        // 既に終了している。
      }
    }
  };
  process.once("exit", onExit);

  let backendAddress = "";
  let webUrl = "";
  let lanWebUrl: string | undefined;

  // 明示が無ければ既定の1プロジェクトで起動し、既存 spec の起動経路と設定を変えない。
  const projects: readonly StackProject[] =
    options.projects ?? [{ name: PROJECT_NAME, about: PROJECT_ABOUT }];
  const serverName = options.serverName ?? SERVER_NAME;

  try {
    const startedAt = new Date();
    await writeFile(statePath, JSON.stringify((options.mockState ?? buildMockState)(startedAt)), "utf8");
    // run のファイル（buildRunFiles）は既定の状態（buildMockState）の run を表すため、既定の状態のときだけ書く。
    // mockState を渡した状態（撮影の states.ts）では書かない。backend は対応表を読めない run を
    // takt_get_run から組み立てるため、run は同じモックの状態から読まれ、既定の run も混ざらない。
    if (options.mockState === undefined) {
      await writeRunFiles(startedAt);
    }
    // backend がモックを起動する前に遅延 0（透過）を用意し、ラッパーが初回から同じ契約で読めるようにする。
    await writeFile(delayPath, JSON.stringify({ stdoutDelayMs: 0 }), "utf8");
    await mkdir(homeDir, { recursive: true });
    await options.seedHome?.(homeDir, projectDir);
    const [backendPort, firstWebPort] = await freePorts(["127.0.0.1", "0.0.0.0"]);
    backendAddress = `127.0.0.1:${backendPort}`;
    await writeFile(
      configPath,
      JSON.stringify(buildConfig({ backendAddress, projectDir, statePath, callsPath, mockPidPath, delayPath, projects, serverName })),
      "utf8",
    );
    const lanAddress = nonLoopbackAddress();
    // 本番と同じく、許可ホストの環境変数は設定しない。実行する環境の値も引き継がない。
    const webEnv: ProcessEnv = { ...process.env, TAKTDASH_BACKEND_ADDR: backendAddress };
    delete webEnv.TAKTDASH_ALLOWED_HOSTS;

    backend = spawnWithLog(
      BACKEND_BIN,
      ["--config", configPath, "--listen", backendAddress, "--sqlite", sqlitePath],
      REPO_ROOT,
      backendLog,
      { ...process.env, HOME: homeDir },
    );
    if (backend.pid === undefined) {
      throw new Error("backend を起動できませんでした。");
    }
    backend.once("exit", () => {
      backendExited = true;
    });
    await waitForPort(backendPort, 30_000, "backend", () => backendExited);

    // 取った番号は起動までの間に他のプロセスに取られうる。web が EADDRINUSE で終わったときだけ、
    // 番号を取り直して起動し直す。それ以外の失敗は隠さず、そのまま投げる。
    let webPort = firstWebPort;
    for (let attempt = 1; ; attempt += 1) {
      await options.beforeWebStart?.(webPort);
      // 本番と同じく Web は 0.0.0.0 で待ち受け、利用側は listen 名と違う 127.0.0.1 から開く。
      webUrl = `http://127.0.0.1:${webPort}`;
      lanWebUrl = lanAddress === undefined ? undefined : `http://${lanAddress}:${webPort}`;
      webLog = path.join(tempDir, attempt === 1 ? "web.log" : `web-${attempt}.log`);
      const child = spawnWithLog(
        NEXT_BIN,
        ["start", "-H", "0.0.0.0", "-p", String(webPort)],
        WEB_DIR,
        webLog,
        webEnv,
      );
      web = child;
      if (child.pid === undefined) {
        throw new Error("web を起動できませんでした。");
      }
      let webExited = false;
      child.once("exit", () => {
        webExited = true;
      });
      try {
        await waitForWebListening(webLog, 60_000, () => webExited);
      } catch (error) {
        const addressInUse = webExited && (await readFile(webLog, "utf8").catch(() => "")).includes("EADDRINUSE");
        if (!addressInUse || attempt >= WEB_START_ATTEMPTS) {
          throw error;
        }
        await stopGroup(child.pid);
        [webPort] = await freePorts(["0.0.0.0"], [backendPort]);
        continue;
      }
      await waitForHttp(webUrl, 60_000, () => webExited);
      await waitForBackendReady(webUrl, 30_000, () => webExited);
      break;
    }
  } catch (error) {
    const backendTail = await logTail(backendLog);
    const webTail = await logTail(webLog);
    process.removeListener("exit", onExit);
    await cleanup();
    throw new Error(
      `${(error as Error).message}\n--- backend.log ---\n${backendTail}\n--- web.log ---\n${webTail}`,
    );
  }

  let stopped = false;
  const stop = async (): Promise<void> => {
    if (stopped) {
      return;
    }
    stopped = true;
    process.removeListener("exit", onExit);
    await cleanup();
  };

  return {
    backendAddress,
    webUrl,
    lanWebUrl,
    projectDir,
    readCalls,
    diagnosticsContainAny: async (markers) => {
      const logs = await Promise.all([backendLog, webLog].map((file) => readFile(file, "utf8")));
      return logs.some((log) => markers.some((marker) => log.includes(marker)));
    },
    updateState,
    appendRunLog,
    setMockDelay,
    stopMock: stopMockProcess,
    stopBackend: stopBackendProcess,
    stop,
  };
}
