import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { existsSync } from "node:fs";
import { mkdtemp, readdir, readFile, rmdir, unlink, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { setTimeout as wait } from "node:timers/promises";
import { fileURLToPath } from "node:url";

const mockScript = process.env.MCP_HTTP_MOCK_SCRIPT ?? fileURLToPath(new URL("./mock_mcp_http_server.mjs", import.meta.url));
const cwd = "/abs/takt-dash";
const owner = `director-${"b".repeat(64)}`;
const defaultOwner = `manager-${"a".repeat(64)}`;
const approve = "takt_approve_goal_registration";
const reject = "takt_reject_goal_registration";
const listProposals = "takt_list_goal_registration_proposals";
const listGoals = "takt_list_goals";

const projectState = {
  applyRegistrationDecisions: true,
  proposals: [{ revision: 4, conversationId: owner, repositoryDirectory: cwd, summary: { objective: "新しいゴール" } }],
  goals: [],
};

async function startMock(t, state) {
  const directory = await mkdtemp(join(tmpdir(), "takt-dash-mcp-http-"));
  const statePath = join(directory, "state.json");
  const readyPath = join(directory, "ready.json");
  const callsPath = join(directory, "calls.jsonl");
  await writeFile(statePath, JSON.stringify(state));
  const child = spawn(process.execPath, [mockScript, "--state", statePath, "--ready-file", readyPath, "--calls", callsPath], {
    stdio: ["ignore", "ignore", "inherit"],
  });
  const closed = new Promise((resolve) => child.once("close", resolve));
  t.after(async () => {
    if (child.exitCode === null && child.signalCode === null) child.kill("SIGKILL");
    await closed;
    for (const file of await readdir(directory)) await unlink(join(directory, file));
    await rmdir(directory);
  });
  await once(child, "spawn");

  const deadline = Date.now() + 5_000;
  while (!existsSync(readyPath)) {
    assert.equal(child.exitCode ?? child.signalCode, null, "HTTP mock exited before writing ready.json");
    assert.ok(Date.now() < deadline, "HTTP mock did not write ready.json in time");
    await wait(10);
  }

  const { port } = JSON.parse(await readFile(readyPath, "utf8"));
  const url = `http://127.0.0.1:${port}/`;
  const headers = { authorization: "Bearer test-token", "content-type": "application/json" };
  const post = (message) => fetch(url, {
    method: "POST",
    headers,
    body: JSON.stringify({ jsonrpc: "2.0", ...message }),
    signal: AbortSignal.timeout(5_000),
  });
  let id = 0;
  const initialized = await post({
    id: ++id,
    method: "initialize",
    params: { protocolVersion: "2025-06-18", capabilities: {}, clientInfo: { name: "takt-dash", version: "test" } },
  });
  assert.equal(initialized.status, 200);
  assert.equal((await initialized.json()).result.protocolVersion, "2025-06-18");
  headers["mcp-session-id"] = initialized.headers.get("mcp-session-id");
  assert.ok(headers["mcp-session-id"]);
  assert.equal((await post({ method: "notifications/initialized" })).status, 202);

  return {
    async call(name, args = {}) {
      const response = await post({ id: ++id, method: "tools/call", params: { name, arguments: { cwd, ...args } } });
      assert.equal(response.status, 200, name);
      const { result, error } = await response.json();
      assert.ok(result, JSON.stringify(error));
      return result;
    },
    readState: async () => JSON.parse(await readFile(statePath, "utf8")),
    readCalls: async () => (await readFile(callsPath, "utf8")).trim().split("\n").map((line) => JSON.parse(line)),
  };
}

function success(result) {
  assert.notEqual(result.isError, true, result.content[0]?.text);
  return JSON.parse(result.content[0].text);
}

for (const [operation, tool] of [["approve", approve], ["reject", reject]]) {
  test(`${operation} checks and consumes the pending proposal revision`, async (t) => {
    const fixture = { byCwd: { [cwd]: projectState } };
    const { call, readState, readCalls } = await startMock(t, fixture);
    const listedBefore = success(await call(listProposals)).proposals;
    assert.deepEqual(listedBefore.map(({ revision, conversationId }) => ({ revision, conversationId })), [
      { revision: 4, conversationId: owner },
    ]);

    const staleArgs = { revision: 3, conversationId: owner };
    const currentArgs = { revision: 4, conversationId: owner };
    const stale = await call(tool, staleArgs);
    const stateAfterStale = await readState();
    const current = await call(tool, currentArgs);
    const stored = (await readState()).byCwd[cwd];
    const listed = success(await call(listProposals)).proposals;
    const goals = success(await call(listGoals)).goals;

    assert.deepEqual(await readCalls(), [
      { name: listProposals, arguments: { cwd } },
      { name: tool, arguments: { cwd, ...staleArgs } },
      { name: tool, arguments: { cwd, ...currentArgs } },
      { name: listProposals, arguments: { cwd } },
      { name: listGoals, arguments: { cwd } },
    ]);
    await t.test("revision 3 returns stale_summary", () => {
      assert.equal(stale.isError, true, JSON.stringify(stale));
      assert.match(stale.content[0].text, /\bstale_summary\b/);
    });
    await t.test("revision 3 leaves the fixture unchanged", () => {
      assert.deepEqual(stateAfterStale, fixture);
    });
    await t.test("revision 4 consumes the proposal in the fixture and the next HTTP list", () => {
      assert.deepEqual({ stored: stored.proposals, listed }, { stored: [], listed: [] });
    });
    await t.test("revision 4 returns the decision and the expected goal count", () => {
      const result = success(current);
      assert.equal(result.revision, 4);
      if (tool === approve) {
        assert.match(result.goal?.id, /\S/);
        assert.deepEqual(stored.goals.map(({ id }) => id), [result.goal.id]);
      } else {
        assert.match(result.notice, /\S/);
        assert.deepEqual(stored.goals, []);
      }
      assert.deepEqual(goals, stored.goals);
    });
  });
}

test("ordinary fixture keeps the legacy registration replies", async (t) => {
  // http_read_test.rs の http_handle_reads_tools_over_the_resident_server が使う状態。
  const fixture = {
    goals: [{ id: "g1", status: "created", executionStatus: "active", objective: "ゴール g1", integrationBranch: "takt/g1" }],
    tasks: [{ name: "implement", status: "running", runSlug: "r1", startedAt: "2026-11-13T09:00:00Z" }],
    runs: { r1: { runSlug: "r1", status: "running", startedAt: "2026-11-13T09:00:00Z" } },
    proposals: [{ revision: 3, repositoryDirectory: cwd, summary: { objective: "常駐接続でも登録案の本文を読む" } }],
  };
  const { call, readState } = await startMock(t, fixture);
  const before = success(await call(listProposals));
  assert.equal(before.proposals[0].conversationId, defaultOwner);
  const args = { revision: 4, conversationId: defaultOwner };
  assert.deepEqual(success(await call(approve, args)), { revision: 4, goal: { id: "approved-4" } });
  assert.deepEqual(success(await call(reject, args)), { revision: 4, notice: "却下しました" });
  assert.deepEqual(success(await call(listProposals)), before);
  assert.deepEqual(await readState(), fixture);
});

test("injected tool errors take precedence over registration decisions", async (t) => {
  const injected = "合成した道具エラー";
  const fixture = { ...projectState, toolErrors: { [approve]: injected, [reject]: injected } };
  const { call, readState } = await startMock(t, fixture);
  for (const tool of [approve, reject]) {
    assert.deepEqual(await call(tool, { revision: 4, conversationId: owner }), {
      content: [{ type: "text", text: injected }],
      isError: true,
    });
  }
  assert.deepEqual(await readState(), fixture);
});
