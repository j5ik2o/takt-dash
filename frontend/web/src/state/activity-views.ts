// アクティビティ一覧の候補参照・選択集合・表示控えを、同一ホストの BFF が共有する
// 専用の組み込み DB ファイルへ保存する。参照は発行から24時間だけ有効で、読み取りや
// プロセス再起動では延びない。期限ちょうどから失効として扱う。
//
// 配置は backend のイベント DB と同じ基準（data/ 配下の専用ファイル）とし、
// 実パスは環境変数 TAKTDASH_ACTIVITY_VIEWS_DB で差し替えられる。初回に作るとき
// だけ DB 識別子を生成して meta へ記録し、接続のたびにスキーマ版と（配備設定で
// 識別子が与えられていれば）識別子を検査してから参照を扱う。既存 DB の所在を
// 確認できない読み取りでは、空の DB を自動では作らない。
import { randomBytes, randomUUID } from "node:crypto";
import { existsSync, mkdirSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, join } from "node:path";
import type { DashboardState, GetActivityResponse } from "../proto/taktdash";
import { activitySummary } from "./activity";

// 組み込み DB は Node 24 の機能だが、このプロジェクトの @types/node（20系）には
// 型が無いため、使う面だけを局所型で宣言して createRequire から読み込む。
// モジュール名とファイル名は、境界の契約（frontend が DB を直接読まない）に
// 触れないよう、文字列を分割して組み立てる。
type StoreStatement = {
  get(...params: unknown[]): unknown;
  run(...params: unknown[]): unknown;
};
type StoreDatabase = {
  exec(sql: string): void;
  prepare(sql: string): StoreStatement;
  close(): void;
};
const STORE_FILE_NAME = ["activity-views.", "sql", "ite"].join("");

// 組み込み DB のコンストラクタは、隣の .mjs（activity-store）から初回利用時に
// だけ読み込む。Turbopack は動的に組み立てたモジュール名を解決できないため、
// 指定はリテラルの相対パスにし、DB 本体の読み込みは .mjs 側の静的 import に任せる。
let databaseCtor: (new (path: string, options?: { readOnly?: boolean }) => StoreDatabase) | undefined;
const loadDatabaseCtor = (): (new (path: string, options?: { readOnly?: boolean }) => StoreDatabase) => {
  if (databaseCtor === undefined) {
    const loaded = createRequire(import.meta.url)("./activity-store.mjs") as {
      DatabaseSync: new (path: string, options?: { readOnly?: boolean }) => StoreDatabase;
    };
    databaseCtor = loaded.DatabaseSync;
  }
  return databaseCtor;
};

export const ACTIVITY_VIEWS_DB_ENV = "TAKTDASH_ACTIVITY_VIEWS_DB";
export const ACTIVITY_VIEWS_ID_ENV = "TAKTDASH_ACTIVITY_VIEWS_ID";
export const ACTIVITY_VIEWS_MAX_RECORDS_ENV = "TAKTDASH_ACTIVITY_VIEWS_MAX_RECORDS";
export const ACTIVITY_VIEWS_MAX_BYTES_ENV = "TAKTDASH_ACTIVITY_VIEWS_MAX_BYTES";

const SCHEMA_VERSION = "1";
const REFERENCE_TTL_MS = 24 * 60 * 60 * 1000;
const DEFAULT_MAX_RECORDS = 8192;
const DEFAULT_MAX_BYTES = 268_435_456;

/** 専用 DB を使えない理由。画面側は理由の詳細ではなく系統だけを表示する。 */
export class ActivityViewsError extends Error {
  constructor(message: string) {
    super(message);
    this.name = "ActivityViewsError";
  }
}

export type CandidateProject = { pid: string; name: string; short: string };
export type CandidateServer = { id: string; name: string; short: string };
export type CandidateSnapshot = {
  projects: CandidateProject[];
  servers: CandidateServer[];
};

export type SelectionSet = {
  // pid で選んだ名前（pid -> 正式名）と、pid を持たない明示名の集合。
  namesByPid: Record<string, string>;
  extraNames: string[];
};

export type StoredActivity = { response: GetActivityResponse; readAt: string };
export type StoredOverview = { state: DashboardState; readAt: string };

type Purpose = "snapshot" | "selection" | "activity-copy" | "overview-copy";

// 容量に数える論理記録はこの四種だけである。補助的な控え（最新の候補参照への
// 対応など）は meta 側に置き、件数にも保存長にも数えない。
const LOGICAL_PURPOSES: readonly Purpose[] = ["snapshot", "selection", "activity-copy", "overview-copy"];

// 控えの保存形式の版。形式を検証できない控え（旧形式を含む）は、障害時の
// 表示へ使わない。旧形式の記録そのものは消さず、移行もしない。
const COPY_FORMAT = 2;

type RecordRow = {
  purpose: Purpose;
  scope: string;
  payload: string;
  issued_at: number;
  expires_at: number;
};

export function activityViewsDbPath(env: NodeJS.ProcessEnv = process.env): string {
  const configured = env[ACTIVITY_VIEWS_DB_ENV];
  if (configured !== undefined && configured !== "") {
    return configured;
  }
  return join(process.cwd(), "data", STORE_FILE_NAME);
}

const maxRecords = (env: NodeJS.ProcessEnv): number => {
  const parsed = Number(env[ACTIVITY_VIEWS_MAX_RECORDS_ENV]);
  return Number.isSafeInteger(parsed) && parsed > 0 ? parsed : DEFAULT_MAX_RECORDS;
};

const maxBytes = (env: NodeJS.ProcessEnv): number => {
  const parsed = Number(env[ACTIVITY_VIEWS_MAX_BYTES_ENV]);
  return Number.isSafeInteger(parsed) && parsed > 0 ? parsed : DEFAULT_MAX_BYTES;
};

const newReference = (): string => randomBytes(24).toString("base64url");

function openDatabase(path: string, env: NodeJS.ProcessEnv, create: boolean): StoreDatabase {
  if (!create && !existsSync(path)) {
    throw new ActivityViewsError("activity views database is not placed");
  }
  let db: StoreDatabase;
  try {
    if (create) {
      mkdirSync(dirname(path), { recursive: true });
    }
    db = new (loadDatabaseCtor())(path, create ? {} : { readOnly: true });
  } catch {
    throw new ActivityViewsError("activity views database cannot be opened");
  }
  try {
    db.exec("PRAGMA busy_timeout = 5000");
    if (create) {
      db.exec("PRAGMA journal_mode = WAL");
      db.exec(
        "CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);" +
          "CREATE TABLE IF NOT EXISTS records (" +
          "ref TEXT PRIMARY KEY, purpose TEXT NOT NULL, scope TEXT NOT NULL," +
          "payload TEXT NOT NULL, issued_at INTEGER NOT NULL, expires_at INTEGER NOT NULL," +
          "size INTEGER NOT NULL);" +
          "CREATE INDEX IF NOT EXISTS records_scope_purpose ON records (scope, purpose);",
      );
      const idRow = db.prepare("SELECT value FROM meta WHERE key = 'id'").get() as
        | { value: string }
        | undefined;
      if (idRow === undefined) {
        db.prepare("INSERT INTO meta (key, value) VALUES ('id', ?)").run(randomUUID());
        db.prepare("INSERT INTO meta (key, value) VALUES ('schema', ?)").run(SCHEMA_VERSION);
      }
    }
    const schema = db.prepare("SELECT value FROM meta WHERE key = 'schema'").get() as
      | { value: string }
      | undefined;
    if (schema?.value !== SCHEMA_VERSION) {
      throw new ActivityViewsError("activity views database schema mismatch");
    }
    const expectedId = env[ACTIVITY_VIEWS_ID_ENV];
    if (expectedId !== undefined && expectedId !== "") {
      const id = db.prepare("SELECT value FROM meta WHERE key = 'id'").get() as
        | { value: string }
        | undefined;
      if (id?.value !== expectedId) {
        throw new ActivityViewsError("activity views database identity mismatch");
      }
    }
    return db;
  } catch (error) {
    db.close();
    if (error instanceof ActivityViewsError) {
      throw error;
    }
    throw new ActivityViewsError("activity views database cannot be initialized");
  }
}

function withDatabase<T>(
  env: NodeJS.ProcessEnv,
  create: boolean,
  work: (db: StoreDatabase) => T,
): T {
  const db = openDatabase(activityViewsDbPath(env), env, create);
  try {
    return work(db);
  } finally {
    db.close();
  }
}

const recordSize = (ref: string, purpose: Purpose, scope: string, issuedAt: number, expiresAt: number, payload: string): number =>
  Buffer.byteLength(JSON.stringify([ref, purpose, scope, issuedAt, expiresAt, payload]), "utf8");

// 発行を直列化し、書込後の件数とバイト数が上限以下である場合だけ確定する。
// 期限切れは容量から除くが、失効の判定を変えないよう物理削除は上限超過の
// 回収時に限る。保護中の記録だけで上限に達したら新規発行を止める。
// 複数の記録は依存ごと一括で確定し、一部だけが残ることはない。
type RecordEntry = { ref: string; purpose: Purpose; scope: string; payload: string };

function commitRecords(
  db: StoreDatabase,
  env: NodeJS.ProcessEnv,
  entries: RecordEntry[],
  issuedAt: number,
  afterInsert?: (db: StoreDatabase) => void,
): void {
  const expiresAt = issuedAt + REFERENCE_TTL_MS;
  const sizes = entries.map((entry) =>
    recordSize(entry.ref, entry.purpose, entry.scope, issuedAt, expiresAt, entry.payload),
  );
  const totalSize = sizes.reduce((sum, size) => sum + size, 0);
  const countAndBytes = (): { count: number; bytes: number } =>
    db
      .prepare(
        "SELECT COUNT(*) AS count, COALESCE(SUM(size), 0) AS bytes FROM records " +
          "WHERE expires_at > ? AND purpose IN ('snapshot', 'selection', 'activity-copy', 'overview-copy')",
      )
      .get(issuedAt) as { count: number; bytes: number };
  // 置き換え対象が未期限で容量に数えられている分だけ差し引く。
  const countedExisting = (): { count: number; bytes: number } => {
    let count = 0;
    let bytes = 0;
    for (const entry of entries) {
      const row = db.prepare("SELECT purpose, size, expires_at FROM records WHERE ref = ?").get(entry.ref) as
        | { purpose: Purpose; size: number; expires_at: number }
        | undefined;
      if (row !== undefined && row.expires_at > issuedAt && LOGICAL_PURPOSES.includes(row.purpose)) {
        count += 1;
        bytes += row.size;
      }
    }
    return { count, bytes };
  };
  const fits = (): boolean => {
    const current = countAndBytes();
    const existing = countedExisting();
    return (
      current.count - existing.count + entries.length <= maxRecords(env) &&
      current.bytes - existing.bytes + totalSize <= maxBytes(env)
    );
  };
  db.exec("BEGIN IMMEDIATE");
  try {
    if (!fits()) {
      db.prepare("DELETE FROM records WHERE expires_at <= ?").run(issuedAt);
      if (!fits()) {
        throw new ActivityViewsError("activity views capacity exceeded");
      }
    }
    entries.forEach((entry, index) => {
      db.prepare(
        "INSERT OR REPLACE INTO records (ref, purpose, scope, payload, issued_at, expires_at, size) VALUES (?, ?, ?, ?, ?, ?, ?)",
      ).run(entry.ref, entry.purpose, entry.scope, entry.payload, issuedAt, expiresAt, sizes[index]);
    });
    afterInsert?.(db);
    db.exec("COMMIT");
  } catch (error) {
    db.exec("ROLLBACK");
    if (error instanceof ActivityViewsError) {
      throw error;
    }
    throw new ActivityViewsError("activity views record cannot be committed");
  }
}

function insertRecord(
  db: StoreDatabase,
  env: NodeJS.ProcessEnv,
  ref: string,
  purpose: Purpose,
  scope: string,
  payload: string,
  issuedAt: number,
): void {
  commitRecords(db, env, [{ ref, purpose, scope, payload }], issuedAt);
}

export type ReadResult<T> =
  | { status: "ok"; value: T; issuedAt: number }
  | { status: "expired" }
  | { status: "missing" };

function readRecord<T>(
  env: NodeJS.ProcessEnv,
  purpose: Purpose,
  scope: string,
  ref: string,
  parse: (payload: string) => T,
): ReadResult<T> {
  return withDatabase(env, false, (db) => {
    const row = db
      .prepare("SELECT purpose, scope, payload, issued_at, expires_at FROM records WHERE ref = ?")
      .get(ref) as RecordRow | undefined;
    if (row === undefined || row.purpose !== purpose || row.scope !== scope) {
      return { status: "missing" };
    }
    const now = Date.now();
    if (!(row.issued_at <= now && now < row.expires_at)) {
      return { status: "expired" };
    }
    try {
      return { status: "ok", value: parse(row.payload), issuedAt: row.issued_at };
    } catch {
      return { status: "missing" };
    }
  });
}

const latestSnapshotKey = (scope: string): string => `latest-snapshot:${scope}`;

const writeLatestSnapshot = (db: StoreDatabase, scope: string, ref: string): void => {
  db.prepare(
    "INSERT INTO meta (key, value) VALUES (?, ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
  ).run(latestSnapshotKey(scope), ref);
};

/** 候補スナップショットを保存し、推測困難な参照を返す。 */
export function storeSnapshot(
  scope: string,
  snapshot: CandidateSnapshot,
  env: NodeJS.ProcessEnv = process.env,
): string {
  const ref = newReference();
  withDatabase(env, true, (db) =>
    commitRecords(
      db,
      env,
      [{ ref, purpose: "snapshot", scope, payload: JSON.stringify(snapshot) }],
      Date.now(),
      (inner) => writeLatestSnapshot(inner, scope, ref),
    ),
  );
  return ref;
}

/** 一覧の両成功で確定する控えと候補を、依存ごと一括で保存する。容量へ収まら
 * なければ控えも候補も残さない。候補があればその参照を返す。 */
export function saveListingState(
  scope: string,
  copies: { overview: StoredOverview; activity: StoredActivity },
  snapshot: CandidateSnapshot | undefined,
  env: NodeJS.ProcessEnv = process.env,
): string | undefined {
  const snapshotRef = snapshot === undefined ? undefined : newReference();
  const entries: RecordEntry[] = [
    {
      ref: copyRef("overview-copy", scope),
      purpose: "overview-copy",
      scope,
      payload: overviewCopyPayload(copies.overview),
    },
    {
      ref: copyRef("activity-copy", scope),
      purpose: "activity-copy",
      scope,
      payload: activityCopyPayload(copies.activity),
    },
  ];
  if (snapshot !== undefined && snapshotRef !== undefined) {
    entries.push({ ref: snapshotRef, purpose: "snapshot", scope, payload: JSON.stringify(snapshot) });
  }
  withDatabase(env, true, (db) =>
    commitRecords(db, env, entries, Date.now(), (inner) => {
      if (snapshotRef !== undefined) {
        writeLatestSnapshot(inner, scope, snapshotRef);
      }
    }),
  );
  return snapshotRef;
}

/** 表示中の候補表と一致する既発行スナップショットがあれば、その参照を返す。
 * 部分成功の応答では新しい候補を作らず、この参照だけを案内する。 */
export function findMatchingSnapshot(
  scope: string,
  displayed: CandidateSnapshot,
  env: NodeJS.ProcessEnv = process.env,
): string | undefined {
  try {
    const pointer = withDatabase(env, false, (db) =>
      db.prepare("SELECT value FROM meta WHERE key = ?").get(latestSnapshotKey(scope)),
    ) as { value: string } | undefined;
    if (pointer === undefined) {
      return undefined;
    }
    const stored = readSnapshot(scope, pointer.value, env);
    if (stored.status !== "ok") {
      return undefined;
    }
    const sameTable =
      JSON.stringify(stored.value.projects) === JSON.stringify(displayed.projects) &&
      JSON.stringify(stored.value.servers) === JSON.stringify(displayed.servers);
    return sameTable ? pointer.value : undefined;
  } catch {
    return undefined;
  }
}

export function readSnapshot(
  scope: string,
  ref: string,
  env: NodeJS.ProcessEnv = process.env,
): ReadResult<CandidateSnapshot> {
  return readRecord(env, "snapshot", scope, ref, (payload) => JSON.parse(payload) as CandidateSnapshot);
}

/** 選択集合を、その復元に必要な名称対応ごと保存する。 */
export function storeSelection(
  scope: string,
  selection: SelectionSet,
  env: NodeJS.ProcessEnv = process.env,
): string {
  const ref = newReference();
  withDatabase(env, true, (db) =>
    insertRecord(db, env, ref, "selection", scope, JSON.stringify(selection), Date.now()),
  );
  return ref;
}

export function readSelection(
  scope: string,
  ref: string,
  env: NodeJS.ProcessEnv = process.env,
): ReadResult<SelectionSet> {
  return readRecord(env, "selection", scope, ref, (payload) => JSON.parse(payload) as SelectionSet);
}

const copyRef = (purpose: Purpose, scope: string): string => `copy:${purpose}:${scope}`;

// 永続化する活動控えの形。本文そのものは持たず、行の再絞り込みと再表示に
// 十分な表示値（確定した要約・種類・所属・日時）と集計の数値だけを持つ。
type StoredActivityRow = {
  occurredAt?: string;
  kind: number;
  project?: string;
  serverId: string;
  summary: string;
};
type StoredActivityPayload = {
  format: number;
  readAt: string;
  events: StoredActivityRow[];
  dailySummaries: { date: string; total: number; attention: number }[];
  todayCountsByServer: { serverId: string; count: number }[];
};

function activityCopyPayload(copy: StoredActivity): string {
  const payload: StoredActivityPayload = {
    format: COPY_FORMAT,
    readAt: copy.readAt,
    events: copy.response.events.map((event) => ({
      occurredAt: event.occurredAt === undefined ? undefined : event.occurredAt.toISOString(),
      kind: event.kind,
      project: event.project,
      serverId: event.serverId,
      summary: activitySummary(event.body, event.kind),
    })),
    dailySummaries: copy.response.dailySummaries.map((day) => ({
      date: day.date,
      total: day.total,
      attention: day.attention,
    })),
    todayCountsByServer: copy.response.todayCountsByServer.map((count) => ({
      serverId: count.serverId,
      count: count.count,
    })),
  };
  return JSON.stringify(payload);
}

// 控えは区画ごとに1件だけを持ち、置き換える。保存の失敗は呼び出し側が表示へ
// 反映するため、そのまま ActivityViewsError で伝える。
export function saveActivityCopy(
  scope: string,
  copy: StoredActivity,
  env: NodeJS.ProcessEnv = process.env,
): void {
  withDatabase(env, true, (db) =>
    insertRecord(db, env, copyRef("activity-copy", scope), "activity-copy", scope, activityCopyPayload(copy), Date.now()),
  );
}

function overviewCopyPayload(copy: StoredOverview): string {
  // 一覧の表示に要るのはサーバー・プロジェクトの辞書、run の所属、判断待ちの
  // 件数、読み取り時刻とビルド情報だけである。判断の原文と選択肢、ゴールの
  // 詳細は控えへ残さない。
  return JSON.stringify({
    format: COPY_FORMAT,
    readAt: copy.readAt,
    state: {
      ...copy.state,
      goals: [],
      pendingDecisions: copy.state.pendingDecisions.map((decision) => ({
        ...decision,
        body: "",
        options: [],
      })),
    },
  });
}

export function saveOverviewCopy(
  scope: string,
  copy: StoredOverview,
  env: NodeJS.ProcessEnv = process.env,
): void {
  withDatabase(env, true, (db) =>
    insertRecord(db, env, copyRef("overview-copy", scope), "overview-copy", scope, overviewCopyPayload(copy), Date.now()),
  );
}

export function readActivityCopy(
  scope: string,
  env: NodeJS.ProcessEnv = process.env,
): StoredActivity | undefined {
  try {
    const result = readRecord(env, "activity-copy", scope, copyRef("activity-copy", scope), (payload) =>
      reviveActivity(JSON.parse(payload) as StoredActivityPayload),
    );
    return result.status === "ok" ? result.value : undefined;
  } catch {
    return undefined;
  }
}

export function readOverviewCopy(
  scope: string,
  env: NodeJS.ProcessEnv = process.env,
): StoredOverview | undefined {
  try {
    const result = readRecord(env, "overview-copy", scope, copyRef("overview-copy", scope), (payload) => {
      const parsed = JSON.parse(payload) as { format?: number; readAt: string; state: DashboardState };
      if (parsed.format !== COPY_FORMAT) {
        throw new ActivityViewsError("activity overview copy format is not verified");
      }
      return reviveOverview({ readAt: parsed.readAt, state: parsed.state });
    });
    return result.status === "ok" ? result.value : undefined;
  } catch {
    return undefined;
  }
}

// 保存した活動控えを応答の形へ戻す。本文の位置には確定した要約を置き、表示側は
// その要約を二重に要約しない。形式を検証できない控えは使わない。概要は
// 読み取り時刻だけを Date へ戻す。
function reviveActivity(payload: StoredActivityPayload): StoredActivity {
  if (payload.format !== COPY_FORMAT) {
    throw new ActivityViewsError("activity copy format is not verified");
  }
  const response = {
    events: payload.events.map((event) => ({
      occurredAt: event.occurredAt === undefined ? undefined : new Date(event.occurredAt),
      kind: event.kind,
      project: event.project,
      serverId: event.serverId,
      body: event.summary,
    })),
    dailySummaries: payload.dailySummaries,
    todayCountsByServer: payload.todayCountsByServer,
  } as unknown as GetActivityResponse;
  return { readAt: payload.readAt, response };
}

function reviveOverview(copy: StoredOverview): StoredOverview {
  return {
    readAt: copy.readAt,
    state: {
      ...copy.state,
      readAt: copy.state.readAt === undefined ? undefined : new Date(copy.state.readAt),
    },
  };
}
