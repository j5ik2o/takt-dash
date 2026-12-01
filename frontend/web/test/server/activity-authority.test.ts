// 権威ファイルの 2 点照合・フェイルクローズと専用通知スクリプトの単体テスト（#79）。
import assert from "node:assert/strict";
import { mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import test from "node:test";
import { JSDOM } from "jsdom";
import {
  ACTIVITY_AUTHORITY_PATH_ENV,
  activityAuthorityPath,
  authorityRetryHref,
  readActivityAuthority,
  renderAuthorityUnavailable,
  sameActivityAuthority,
} from "../../src/server/activity-authority.ts";
import { ACTIVITY_CHANGES_SCRIPT } from "../../src/server/activity-changes-script.ts";

const validRecord = (overrides: Record<string, unknown> = {}) => ({
  version: 1,
  dashboardId: "dash-unit",
  publisherId: "boot-unit",
  publisherPid: process.pid,
  generation: 2,
  status: "active",
  scope: "scope-unit",
  ...overrides,
});

const envWith = (path: string): NodeJS.ProcessEnv => ({
  NODE_ENV: "test",
  [ACTIVITY_AUTHORITY_PATH_ENV]: path,
});

test("activityAuthorityPath は環境変数を優先し、未設定時は既定パスを返す", () => {
  assert.equal(activityAuthorityPath(envWith("/custom/authority.json")), "/custom/authority.json");
  const fallback = activityAuthorityPath(envWith(""));
  assert.ok(
    fallback === join(process.cwd(), "data", "activity-authority.json") ||
      fallback === resolve(process.cwd(), "..", "..", "data", "activity-authority.json"),
  );
});

test("readActivityAuthority は有効な権威から複合鍵を作り、不正・停止済みでは undefined を返す", async () => {
  const dir = await mkdtemp(join(tmpdir(), "activity-authority-unit-"));
  const file = join(dir, "authority.json");
  try {
    assert.equal(readActivityAuthority(envWith(file)), undefined);

    await writeFile(file, "{broken", "utf8");
    assert.equal(readActivityAuthority(envWith(file)), undefined);

    await writeFile(file, "null", "utf8");
    assert.equal(readActivityAuthority(envWith(file)), undefined);

    const invalidCases = [
      validRecord({ version: 2 }),
      validRecord({ status: "applying" }),
      validRecord({ dashboardId: "" }),
      validRecord({ publisherId: "" }),
      validRecord({ scope: "" }),
      validRecord({ publisherPid: 0 }),
      validRecord({ generation: 0 }),
      validRecord({ publisherPid: 99_999_999 }),
    ];
    for (const candidate of invalidCases) {
      await writeFile(file, JSON.stringify(candidate), "utf8");
      assert.equal(readActivityAuthority(envWith(file)), undefined);
    }

    await writeFile(file, JSON.stringify(validRecord()), "utf8");
    const verified = readActivityAuthority(envWith(file));
    assert.deepEqual(verified, {
      dashboardId: "dash-unit",
      generation: 2,
      scope: "scope-unit",
      compositeScope: JSON.stringify([1, "dash-unit", 2, "scope-unit"]),
    });
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
});

test("sameActivityAuthority は dashboardId・generation・scope の一致だけを認める", () => {
  const base = {
    dashboardId: "dash-a",
    generation: 1,
    scope: "scope-a",
    compositeScope: JSON.stringify([1, "dash-a", 1, "scope-a"]),
  };
  assert.equal(sameActivityAuthority(base, { ...base }), true);
  assert.equal(sameActivityAuthority(base, undefined), false);
  assert.equal(sameActivityAuthority(base, { ...base, dashboardId: "dash-b" }), false);
  assert.equal(sameActivityAuthority(base, { ...base, generation: 2 }), false);
  assert.equal(sameActivityAuthority(base, { ...base, scope: "scope-b" }), false);
});

test("authorityRetryHref と renderAuthorityUnavailable は明示条件のみを保ち不明参照を再掲しない", async () => {
  assert.equal(authorityRetryHref(new URLSearchParams()), "/activity");
  const params = new URLSearchParams([
    ["kind", "inquiry"],
    ["server", ""],
    ["server", "s1"],
    ["project", "alpha"],
    ["pid", "p1"],
    ["view", "secret-view-ref"],
    ["sel", "secret-sel-ref"],
    ["unknown", "ignored"],
  ]);
  const href = authorityRetryHref(params);
  assert.equal(href, "/activity?kind=inquiry&server=&server=s1&project=alpha&pid=p1");

  const response = await renderAuthorityUnavailable(params);
  assert.equal(response.headers.get("cache-control"), "private, no-store");
  assert.match(response.headers.get("content-type") ?? "", /^text\/html/);
  const html = await response.text();
  assert.match(html, /閲覧範囲を確認できません/);
  assert.ok(!html.includes("secret-view-ref"));
  assert.ok(!html.includes("secret-sel-ref"));
  assert.ok(html.includes(href.replaceAll("&", "&amp;")));
});

test("ACTIVITY_CHANGES_SCRIPT はチケット付与・通知再取得時の状態保持・再接続・pagehide 解放を行う", async () => {
  type StreamHandle = {
    url: string;
    closed: boolean;
    emit: (type: "message" | "error", event?: { data: string }) => void;
  };
  const streams: StreamHandle[] = [];
  const timers = new Map<number, () => void>();
  let nextId = 1;
  let fetchCalls = 0;

  const initialHtml =
    `<!DOCTYPE html><html><body><form class="activity-filter">` +
    `<input type="checkbox" name="kind" value="inquiry" checked>` +
    `<input type="checkbox" name="kind" value="run_started">` +
    `<input type="text" name="note" value="before">` +
    `</form><p id="marker">old</p><script>${ACTIVITY_CHANGES_SCRIPT}</script></body></html>`;
  const updatedHtml =
    `<!DOCTYPE html><html><body><form class="activity-filter">` +
    `<input type="checkbox" name="kind" value="inquiry" checked>` +
    `<input type="checkbox" name="kind" value="run_started">` +
    `<input type="text" name="note" value="server">` +
    `</form><p id="marker">new</p></body></html>`;

  const dom = new JSDOM(initialHtml, {
    url: "http://localhost/activity?kind=inquiry",
    runScripts: "dangerously",
    beforeParse(win) {
      Object.defineProperty(win, "crypto", {
        configurable: true,
        value: {
          getRandomValues<T extends ArrayBufferView>(buf: T): T {
            new Uint8Array(buf.buffer, buf.byteOffset, buf.byteLength).fill(0xcd);
            return buf;
          },
        },
      });
      win.setTimeout = ((fn: () => void) => {
        const id = nextId++;
        timers.set(id, fn);
        return id;
      }) as typeof win.setTimeout;
      win.clearTimeout = ((id?: number) => {
        if (id !== undefined) timers.delete(id);
      }) as typeof win.clearTimeout;
      win.scrollTo = () => {};
      Object.defineProperty(win, "fetch", {
        configurable: true,
        value: async () => {
          fetchCalls += 1;
          return { ok: true, text: async () => updatedHtml };
        },
      });
      class FakeEventSource {
        private readonly listeners = new Map<string, ((event?: { data: string }) => void)[]>();
        private readonly handle: StreamHandle;
        constructor(url: string) {
          this.handle = {
            url,
            closed: false,
            emit: (type, event) => {
              for (const fn of this.listeners.get(type) ?? []) fn(event);
            },
          };
          streams.push(this.handle);
        }
        addEventListener(type: string, fn: (event?: { data: string }) => void) {
          const list = this.listeners.get(type) ?? [];
          list.push(fn);
          this.listeners.set(type, list);
        }
        close() {
          this.handle.closed = true;
        }
      }
      Object.defineProperty(win, "EventSource", { configurable: true, value: FakeEventSource });
    },
  });

  try {
    assert.equal(streams.length, 1);
    assert.equal(streams[0]!.url, `/api/activity/changes/v1?screen=${"cd".repeat(16)}&attempt=1`);

    const draft = dom.window.document.querySelector('input[value="run_started"]') as HTMLInputElement;
    draft.checked = true;
    draft.focus();

    // 不正フレームは無視される
    streams[0]!.emit("message", { data: "not-json" });
    streams[0]!.emit("message", { data: "[]" });
    streams[0]!.emit("message", { data: JSON.stringify({ v: 2, type: "activity-changed" }) });
    assert.equal(timers.size, 0);

    // 有効通知で再取得し、未適用チェックとフォーカスを保つ
    streams[0]!.emit("message", { data: JSON.stringify({ v: 1, type: "activity-changed" }) });
    assert.equal(timers.size, 1);
    const pending = [...timers.values()];
    timers.clear();
    for (const fn of pending) fn();
    await new Promise((r) => setTimeout(r, 10));
    assert.equal(fetchCalls, 1);
    assert.equal(dom.window.document.getElementById("marker")?.textContent, "new");
    const restoredDraft = dom.window.document.querySelector('input[value="run_started"]') as HTMLInputElement;
    assert.equal(restoredDraft.checked, true);
    assert.equal(dom.window.document.activeElement, restoredDraft);

    // エラーで旧接続を閉じ attempt=2 で再接続し、pagehide で閉じる
    streams[0]!.emit("error");
    assert.equal(streams[0]!.closed, true);
    const retry = [...timers.values()];
    timers.clear();
    for (const fn of retry) fn();
    assert.equal(streams.length, 2);
    assert.equal(streams[1]!.url, `/api/activity/changes/v1?screen=${"cd".repeat(16)}&attempt=2`);

    dom.window.dispatchEvent(new dom.window.Event("pagehide"));
    assert.equal(streams[1]!.closed, true);
  } finally {
    dom.window.close();
  }
});
