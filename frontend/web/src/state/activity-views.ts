// アクティビティ一覧の候補参照・選択集合・表示控えを、同一ホストの BFF が共有する
// 専用の組み込み DB ファイルへ保存する。参照は発行から24時間だけ有効で、読み取りや
// プロセス再起動では延びない。期限ちょうどから失効として扱う（#79）。
import { randomBytes } from "node:crypto";
import {
  commitRecords,
  insertRecord,
  withDatabase,
  type Purpose,
  type RecordEntry,
  type RecordRow,
  type StoreDatabase,
} from "./activity-views-store";
import {
  activityCopyPayload,
  copyRef,
  overviewCopyPayload,
  reviveActivityPayload,
  reviveOverviewPayload,
  type StoredActivity,
  type StoredOverview,
} from "./activity-views-format";

export {
  ACTIVITY_VIEWS_DB_ENV,
  ACTIVITY_VIEWS_ID_ENV,
  ACTIVITY_VIEWS_MAX_BYTES_ENV,
  ACTIVITY_VIEWS_MAX_RECORDS_ENV,
  ActivityViewsError,
  activityViewsDbPath,
} from "./activity-views-store";
export type { StoredActivity, StoredOverview } from "./activity-views-format";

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

const newReference = (): string => randomBytes(24).toString("base64url");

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

/** 一覧の両成功で確定する控えと候補を、依存ごと一括で保存する。 */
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

/** 表示中の候補表と一致する既発行スナップショットがあれば、その参照を返す。 */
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

export function saveActivityCopy(
  scope: string,
  copy: StoredActivity,
  env: NodeJS.ProcessEnv = process.env,
): void {
  withDatabase(env, true, (db) =>
    insertRecord(db, env, copyRef("activity-copy", scope), "activity-copy", scope, activityCopyPayload(copy), Date.now()),
  );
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
    const result = readRecord(env, "activity-copy", scope, copyRef("activity-copy", scope), reviveActivityPayload);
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
    const result = readRecord(env, "overview-copy", scope, copyRef("overview-copy", scope), reviveOverviewPayload);
    return result.status === "ok" ? result.value : undefined;
  } catch {
    return undefined;
  }
}
