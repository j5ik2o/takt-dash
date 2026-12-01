// アクティビティ参照の専用 DB を開き、件数・バイト枠の下で記録を確定する（#79）。
//
// 参照は発行から24時間だけ有効で、期限ちょうどから失効として扱う。発行の直列化と
// 容量判定は同一トランザクションで行い、複数の記録は依存ごと一括で確定する。
import { randomUUID } from "node:crypto";
import { existsSync, mkdirSync, statSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, join } from "node:path";

// 組み込み DB は Node 24 の機能だが、このプロジェクトの @types/node（20系）には
// 型が無いため、使う面だけを局所型で宣言して createRequire から読み込む。
type StoreStatement = {
  get(...params: unknown[]): unknown;
  run(...params: unknown[]): unknown;
};
export type StoreDatabase = {
  exec(sql: string): void;
  prepare(sql: string): StoreStatement;
  close(): void;
};
const STORE_FILE_NAME = ["activity-views.", "sql", "ite"].join("");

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
const DEFAULT_MAX_RECORDS = 8192;
const DEFAULT_MAX_BYTES = 268_435_456;

/** 専用 DB を使えない理由。画面側は理由の詳細ではなく系統だけを表示する。 */
export class ActivityViewsError extends Error {
  constructor(message: string) {
    super(message);
    this.name = "ActivityViewsError";
  }
}

export type Purpose = "snapshot" | "selection" | "activity-copy" | "overview-copy";

export type RecordRow = {
  purpose: Purpose;
  scope: string;
  payload: string;
  issued_at: number;
  expires_at: number;
};

export type RecordEntry = { ref: string; purpose: Purpose; scope: string; payload: string };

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

function initializeSchema(db: StoreDatabase): void {
  db.exec("PRAGMA journal_mode = WAL");
  db.exec("CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL)");
  db.exec("CREATE TABLE IF NOT EXISTS records (ref TEXT PRIMARY KEY, purpose TEXT NOT NULL, scope TEXT NOT NULL, payload TEXT NOT NULL, issued_at INTEGER NOT NULL, expires_at INTEGER NOT NULL, size INTEGER NOT NULL)");
  db.exec("CREATE INDEX IF NOT EXISTS records_scope_purpose ON records (scope, purpose)");
  const idRow = db.prepare("SELECT value FROM meta WHERE key = 'id'").get() as { value: string } | undefined;
  if (idRow === undefined) {
    db.prepare("INSERT INTO meta (key, value) VALUES ('id', ?)").run(randomUUID());
    db.prepare("INSERT INTO meta (key, value) VALUES ('schema', ?)").run(SCHEMA_VERSION);
  }
}

function assertSchemaAndIdentity(db: StoreDatabase, env: NodeJS.ProcessEnv): void {
  const schema = db.prepare("SELECT value FROM meta WHERE key = 'schema'").get() as { value: string } | undefined;
  if (schema?.value !== SCHEMA_VERSION) {
    throw new ActivityViewsError("activity views database schema mismatch");
  }
  const expectedId = env[ACTIVITY_VIEWS_ID_ENV];
  if (expectedId !== undefined && expectedId !== "") {
    const id = db.prepare("SELECT value FROM meta WHERE key = 'id'").get() as { value: string } | undefined;
    if (id?.value !== expectedId) {
      throw new ActivityViewsError("activity views database identity mismatch");
    }
  }
}

export function openDatabase(path: string, env: NodeJS.ProcessEnv, create: boolean): StoreDatabase {
  const expectedId = env[ACTIVITY_VIEWS_ID_ENV];
  const identityRequired = expectedId !== undefined && expectedId !== "";
  if (!create && !existsSync(path)) {
    throw new ActivityViewsError("activity views database is not placed");
  }
  // 識別子を指定した書込オープンでは、欠落パスや空ファイルを新しい DB として
  // 初期化しない。誤って指定した先を汚染せず、そのままフェイルクローズする。
  if (create && identityRequired) {
    if (!existsSync(path) || statSync(path).size === 0) {
      throw new ActivityViewsError("activity views database is not placed");
    }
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
    // 識別子を指定した書込オープンは、スキーマ初期化より先に識別子とスキーマ版を
    // 検査する。未知の DB を初期化・追記してから拒否することがないようにする。
    if (create && identityRequired) {
      assertSchemaAndIdentity(db, env);
    }
    if (create) {
      initializeSchema(db);
    }
    assertSchemaAndIdentity(db, env);
    return db;
  } catch (error) {
    db.close();
    if (error instanceof ActivityViewsError) {
      throw error;
    }
    throw new ActivityViewsError("activity views database cannot be initialized");
  }
}

export function withDatabase<T>(env: NodeJS.ProcessEnv, create: boolean, work: (db: StoreDatabase) => T): T {
  const db = openDatabase(activityViewsDbPath(env), env, create);
  try {
    return work(db);
  } finally {
    db.close();
  }
}

export const recordSize = (
  ref: string,
  purpose: Purpose,
  scope: string,
  issuedAt: number,
  expiresAt: number,
  payload: string,
): number => Buffer.byteLength(JSON.stringify([ref, purpose, scope, issuedAt, expiresAt, payload]), "utf8");

// 発行を直列化し、書込後の件数とバイト数が上限以下である場合だけ確定する。
// 期限切れは容量から除くが、失効の判定を変えないよう物理削除は上限超過の
// 回収時に限る。保護中の記録だけで上限に達したら新規発行を止める。
export function commitRecords(
  db: StoreDatabase,
  env: NodeJS.ProcessEnv,
  entries: RecordEntry[],
  issuedAt: number,
  afterInsert?: (db: StoreDatabase) => void,
): void {
  const expiresAt = issuedAt + 24 * 60 * 60 * 1000;
  const sizes = entries.map((entry) =>
    recordSize(entry.ref, entry.purpose, entry.scope, issuedAt, expiresAt, entry.payload),
  );
  const totalSize = sizes.reduce((sum, size) => sum + size, 0);
  const countAndBytes = (): { count: number; bytes: number } =>
    db
      .prepare(
        "SELECT COUNT(*) AS count, COALESCE(SUM(size), 0) AS bytes FROM records WHERE expires_at > ? AND purpose IN ('snapshot', 'selection', 'activity-copy', 'overview-copy')",
      )
      .get(issuedAt) as { count: number; bytes: number };
  const countedExisting = (): { count: number; bytes: number } => {
    let count = 0;
    let bytes = 0;
    for (const entry of entries) {
      const row = db.prepare("SELECT purpose, size, expires_at FROM records WHERE ref = ?").get(entry.ref) as
        | { purpose: Purpose; size: number; expires_at: number }
        | undefined;
      if (row !== undefined && row.expires_at > issuedAt) {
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

export function insertRecord(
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
