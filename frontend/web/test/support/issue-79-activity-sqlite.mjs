import assert from "node:assert/strict";
import { DatabaseSync } from "node:sqlite";
import * as isolated from "./issue-79-activity-adapter.mjs";

const databaseFaults = new Map();

export async function initialize(options) {
  const { path } = await isolated.initialize(options);
  databaseFaults.set(path, false);
  return { path };
}

const configureFault = (database, fault, enabled) => {
  const db = new DatabaseSync(database.path);
  try {
    if (fault === "read") {
      // 製品は専用DBを開くたびに meta を読む。記録を残したまま、そのSQLを失敗させる。
      db.exec(enabled
        ? "ALTER TABLE meta RENAME TO issue79_read_fault_meta"
        : "ALTER TABLE issue79_read_fault_meta RENAME TO meta");
      if (enabled) {
        assert.throws(() => db.prepare("SELECT value FROM meta WHERE key = 'schema'").get(), { errcode: 1 });
      }
      return;
    }
    if (enabled) {
      // INSERT は成功し、外部キー制約を検査する実SQLiteのCOMMITだけが失敗する。
      // 候補確定のトランザクションに限って発火させる。
      db.exec(`
        BEGIN;
        CREATE TABLE issue79_commit_parent (id INTEGER PRIMARY KEY);
        CREATE TABLE issue79_commit_child (
          parent_id INTEGER REFERENCES issue79_commit_parent(id) DEFERRABLE INITIALLY DEFERRED
        );
        CREATE TRIGGER issue79_commit_fault AFTER INSERT ON records
          WHEN NEW.purpose = 'snapshot'
          BEGIN INSERT INTO issue79_commit_child VALUES (1); END;
        COMMIT;
      `);
      // 外部キーの違反が INSERT 時ではなく COMMIT 時に出ることを確認する。
      db.exec("BEGIN; INSERT INTO issue79_commit_child VALUES (1)");
      try {
        assert.throws(() => db.exec("COMMIT"), { errcode: 787 });
      } finally {
        if (db.isTransaction) db.exec("ROLLBACK");
      }
      return;
    }
    db.exec(`
      BEGIN;
      DROP TRIGGER issue79_commit_fault;
      DROP TABLE issue79_commit_child;
      DROP TABLE issue79_commit_parent;
      COMMIT;
    `);
  } finally {
    db.close();
  }
};

export async function start({ database, maxRecords, ...options }) {
  const env = { TAKTDASH_ACTIVITY_VIEWS_DB: database.path };
  if (database.id !== undefined) env.TAKTDASH_ACTIVITY_VIEWS_ID = database.id;
  if (maxRecords !== undefined) env.TAKTDASH_ACTIVITY_VIEWS_MAX_RECORDS = String(maxRecords);
  const app = await isolated.start({ ...options, database, env });
  let activeFault;
  const setFault = async (fault) => {
    assert.ok(fault === null || fault === "read" || fault === "commit", "既知のDB障害を指定する");
    if (activeFault !== undefined) {
      configureFault(database, activeFault, false);
      databaseFaults.set(database.path, false);
      activeFault = undefined;
    }
    if (fault === null) return;
    assert.equal(databaseFaults.get(database.path), false, "障害のない試験専用DBを指定する");
    configureFault(database, fault, true);
    databaseFaults.set(database.path, true);
    activeFault = fault;
  };
  const close = async () => {
    try {
      await app.close();
    } finally {
      await setFault(null);
    }
  };
  return { ...app, close, setFault };
}
