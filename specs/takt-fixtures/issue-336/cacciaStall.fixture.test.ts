// issue #336 の fixture：Caccia が、新しいコミットを push しても同じ指摘が出続けるとき、
// 回数の上限まで回ることを確かめる。CodeRabbit・git・ワークフローはスタブで置き換える。
// run.sh が TAKT のソースの src/__tests__/ に写して vitest で流す。takt-dash の CI では流さない。
import { mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import {
  runCaccia,
  type CacciaDependencies,
  type CacciaReviewThread,
} from '../features/caccia/index.js';

const FINDING_PATH = 'src/handler.ts';
const FINDING_BODY = 'The error from parse() is swallowed; propagate it to the caller.';

interface Stall {
  dependencies: CacciaDependencies;
  workflowRuns: string[][];
  pushedHeads: string[];
  fetchedThreads: CacciaReviewThread[];
  resolved: string[];
}

// CodeRabbit は毎回、同じ path・同じ本文の指摘を、新しいスレッド ID で出し直す。
// ワークフローは毎回その指摘を有効と判断し、コミットを1つ作って push する。
function stalledPullRequest(): Stall {
  let review = 0;
  let head = 'head-0';
  const stall: Stall = { dependencies: undefined as never, workflowRuns: [], pushedHeads: [], fetchedThreads: [], resolved: [] };
  stall.dependencies = {
    detectVcsProvider: () => 'github',
    waitForCodeRabbitReview: async (_pr, options) => ({ headSha: options.afterHeadSha ?? head }),
    fetchCodeRabbitReviewThreads: async () => {
      review += 1;
      const thread = {
        id: `thread-${review}`, author: 'coderabbitai', body: FINDING_BODY, replies: [],
        path: FINDING_PATH, line: 10 + review,
      };
      stall.fetchedThreads.push(thread);
      return [thread];
    },
    createTemporaryClone: async () => ({ cwd: '/clone', title: 'PR', body: '' }),
    executeWorkflow: async ({ threadIds }) => {
      stall.workflowRuns.push([...threadIds]);
      return {
        reportPath: '/report', outcome: 'complete', reason: '',
        decisions: threadIds.map((threadId) => ({ threadId, valid: true, reason: 'parse() error is still swallowed' })),
      };
    },
    commitAndPush: async () => {
      head = `head-${stall.pushedHeads.length + 1}`;
      stall.pushedHeads.push(head);
      return { headSha: head, pushed: true };
    },
    fetchCurrentPullRequestHeadSha: async () => head,
    resolveReviewThread: async (threadId) => { stall.resolved.push(threadId); },
    removeTemporaryClone: async () => undefined,
    logResult: () => undefined,
    notifyResult: async () => undefined,
  };
  return stall;
}

let projectCwd = '';
let configDir = '';
const savedConfigDir = process.env.TAKT_CONFIG_DIR;

beforeAll(() => {
  projectCwd = mkdtempSync(join(tmpdir(), 'takt-336-project-'));
  configDir = mkdtempSync(join(tmpdir(), 'takt-336-config-'));
  process.env.TAKT_CONFIG_DIR = configDir;
});

afterAll(() => {
  if (savedConfigDir === undefined) delete process.env.TAKT_CONFIG_DIR;
  else process.env.TAKT_CONFIG_DIR = savedConfigDir;
  rmSync(projectCwd, { recursive: true, force: true });
  rmSync(configDir, { recursive: true, force: true });
});

async function runStalled(maxIterations: number): Promise<{ stall: Stall; outcome: string; unresolved: number }> {
  const stall = stalledPullRequest();
  const result = await runCaccia({
    entry: 'standalone', prNumber: 42, projectCwd, outputMode: 'silent',
    abortSignal: new AbortController().signal,
    settings: { enabled: true, waitTimeoutMs: 1_000, maxIterations, workflow: 'caccia' },
  } as Parameters<typeof runCaccia>[0], stall.dependencies);
  return { stall, outcome: result.outcome, unresolved: result.unresolvedCount };
}

describe('issue #336 Caccia stall', () => {
  it('既定の上限 3 では、同じ指摘のまま 3 周して limit で終わる', async () => {
    const { stall, outcome, unresolved } = await runStalled(3);
    const fingerprints = new Set(stall.fetchedThreads.map((thread) => `${thread.path}\n${thread.body}`));
    expect(fingerprints.size).toBe(1);
    expect(stall.fetchedThreads).toHaveLength(4);
    expect(stall.workflowRuns).toEqual([['thread-1'], ['thread-2'], ['thread-3']]);
    expect(stall.pushedHeads).toEqual(['head-1', 'head-2', 'head-3']);
    expect(stall.resolved).toEqual(['thread-1', 'thread-2', 'thread-3']);
    expect(outcome).toBe('limit');
    expect(unresolved).toBe(1);
  });

  it('takt-dash の設定（max_iterations: 1）では、1 周で limit になる', async () => {
    const { stall, outcome } = await runStalled(1);
    expect(stall.workflowRuns).toEqual([['thread-1']]);
    expect(stall.pushedHeads).toEqual(['head-1']);
    expect(outcome).toBe('limit');
  });
});
