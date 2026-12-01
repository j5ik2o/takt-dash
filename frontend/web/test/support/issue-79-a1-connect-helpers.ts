import assert from "node:assert/strict";
import { existsSync } from "node:fs";
import { writeFile } from "node:fs/promises";
import { createRequire } from "node:module";
import { JSDOM } from "jsdom";
import { closeBackendClient } from "../../src/grpc/client.ts";

export const AUTHORITY_PATH_ENV = "TAKTDASH_ACTIVITY_AUTHORITY_PATH";
export const ACTIVITY_FRAME = 'data: {"v":1,"type":"activity-changed"}';

export type AuthorityRecord = {
  version: 1;
  dashboardId: string;
  publisherId: string;
  publisherPid: number;
  generation: number;
  status: "applying" | "active";
  scope: string;
};

type SqliteDb = { prepare(sql: string): { get(): unknown }; close(): void };
const { DatabaseSync } = createRequire(import.meta.url)("../../src/state/activity-store.mjs") as {
  DatabaseSync: new (path: string, options?: { readOnly?: boolean }) => SqliteDb;
};

export const authority = (overrides: Partial<AuthorityRecord> = {}): AuthorityRecord => ({
  version: 1,
  dashboardId: "dash-alpha",
  publisherId: "boot-1",
  publisherPid: process.pid,
  generation: 1,
  status: "active",
  scope: "scope-a",
  ...overrides,
});

export const readFirstEvent = async (reader: ReadableStreamDefaultReader<Uint8Array>): Promise<string> => {
  const decoder = new TextDecoder();
  let buffer = "";
  while (!buffer.includes("\n\n")) {
    const { value, done } = await reader.read();
    if (done) throw new Error("イベントが届く前にストリームが終了しました");
    buffer += decoder.decode(value, { stream: true });
  }
  return buffer.slice(0, buffer.indexOf("\n\n"));
};

export const waitUntil = async (predicate: () => boolean, timeoutMs = 1_500): Promise<boolean> => {
  const deadline = Date.now() + timeoutMs;
  while (!predicate() && Date.now() < deadline) {
    await new Promise((resolve) => setTimeout(resolve, 15));
  }
  return predicate();
};

export const withEnv = async <T>(
  overrides: Record<string, string | undefined>,
  run: () => Promise<T>,
): Promise<T> => {
  await closeBackendClient();
  const previous = new Map<string, string | undefined>();
  for (const [key, value] of Object.entries(overrides)) {
    previous.set(key, process.env[key]);
    if (value === undefined) delete process.env[key];
    else process.env[key] = value;
  }
  try {
    return await run();
  } finally {
    await closeBackendClient();
    for (const [key, value] of previous) {
      if (value === undefined) delete process.env[key];
      else process.env[key] = value;
    }
  }
};

export const writeAuthority = (path: string, record: AuthorityRecord): Promise<void> =>
  writeFile(path, JSON.stringify(record), "utf8");

export const countStoredRecords = (dbPath: string): number => {
  if (!existsSync(dbPath)) return 0;
  const db = new DatabaseSync(dbPath, { readOnly: true });
  try {
    const row = db.prepare("SELECT COUNT(*) AS count FROM records").get() as { count: number };
    return row.count;
  } finally {
    db.close();
  }
};

export const parseDocument = (html: string, url: string) => {
  const dom = new JSDOM(html, { url });
  const doc = dom.window.document;
  const rows = doc.querySelectorAll("ul.events > li.ev").length;
  const candidateNames = [...doc.querySelectorAll('input[type="checkbox"][name="pid"]')]
    .map((input) => (input as HTMLInputElement).labels?.[0]?.textContent ?? "")
    .sort();
  const text = (doc.body.textContent ?? "").replace(/\s+/g, " ").trim();
  const links = [...doc.querySelectorAll("a[href]")].map((a) => a.getAttribute("href") ?? "");
  dom.window.close();
  return { rows, candidateNames, text, links };
};

export const extractViewRef = (links: readonly string[]): string => {
  for (const href of links) {
    if (!href.startsWith("/activity/projects?")) continue;
    const view = new URL(href, "http://localhost").searchParams.get("view");
    if (view !== null && view !== "") return view;
  }
  throw new Error("候補画面への view 参照が見つかりません");
};

export type FakeStream = { url: string; closed: boolean; fireError: () => void };

export const runChangesScript = (html: string) => {
  const opened: FakeStream[] = [];
  const timers = new Map<number, () => void>();
  let nextTimerId = 1;
  let randomCalls = 0;
  const dom = new JSDOM(html, {
    url: "http://localhost/activity",
    runScripts: "dangerously",
    beforeParse(win) {
      Object.defineProperty(win, "crypto", {
        configurable: true,
        value: {
          getRandomValues<T extends ArrayBufferView>(buf: T): T {
            randomCalls += 1;
            const bytes = new Uint8Array(buf.buffer, buf.byteOffset, buf.byteLength);
            bytes.fill(0xab);
            return buf;
          },
        },
      });
      win.setTimeout = ((fn: () => void) => {
        const id = nextTimerId++;
        timers.set(id, fn);
        return id;
      }) as typeof win.setTimeout;
      win.clearTimeout = ((id?: number) => {
        if (id !== undefined) timers.delete(id);
      }) as typeof win.clearTimeout;
      class FakeEventSource {
        onerror: (() => void) | null = null;
        private readonly errorListeners: (() => void)[] = [];
        private readonly record: FakeStream;
        constructor(url: string) {
          this.record = {
            url,
            closed: false,
            fireError: () => {
              this.onerror?.();
              for (const listener of this.errorListeners) listener();
            },
          };
          opened.push(this.record);
        }
        addEventListener(type: string, listener: () => void) {
          if (type === "error") this.errorListeners.push(listener);
        }
        removeEventListener() {}
        close() {
          this.record.closed = true;
        }
      }
      Object.defineProperty(win, "EventSource", { configurable: true, value: FakeEventSource });
    },
  });
  return {
    opened,
    getRandomCalls: () => randomCalls,
    flushTimers: () => {
      const pending = [...timers.values()];
      timers.clear();
      for (const fn of pending) fn();
    },
    dispatchPagehide: () => dom.window.dispatchEvent(new dom.window.Event("pagehide")),
    close: () => dom.window.close(),
  };
};

export const assertFailClosed = async (res: Response, url: string, label: string, leakedRef: string) => {
  assert.equal(res.headers.get("cache-control"), "private, no-store");
  const parsed = parseDocument(await res.text(), url);
  assert.match(parsed.text, /閲覧範囲を確認できません/, `${label} で閲覧範囲未確認の案内を出す`);
  assert.equal(parsed.rows, 0, `${label} でアクティビティ行を開示しない`);
  assert.equal(parsed.candidateNames.length, 0, `${label} で候補名を開示しない`);
  assert.ok(!parsed.text.includes(leakedRef), `${label} で不明参照を本文へ再掲しない`);
  assert.ok(parsed.links.every((href) => !href.includes(leakedRef)), `${label} で不明参照をリンクへ再掲しない`);
  const retry = parsed.links.find((href) => {
    const u = new URL(href, "http://localhost");
    return u.searchParams.get("kind") === "inquiry" && u.searchParams.get("server") === "s1";
  });
  assert.ok(retry !== undefined, `${label} で明示条件（kind・server）を保った再試行リンクを出す`);
};
