// issue #336 の fixture：TAKT の run 間の排他が、どの経路・どのチェックアウトで効かないかを確かめる。
// run.sh が TAKT のソースの src/__tests__/ に写して vitest で流す。takt-dash の CI では流さない。
import { mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';
import {
  acquireProjectExecutionLock,
  ProjectExecutionAlreadyRunningError,
} from '../infra/task/project-execution-lock.js';
import { ActiveTaskTargetConflictError } from '../infra/task/activeTaskTarget.js';
import { TaskRunner } from '../infra/task/runner.js';

const created: string[] = [];

function checkout(): string {
  const dir = mkdtempSync(join(tmpdir(), 'takt-336-checkout-'));
  created.push(dir);
  return dir;
}

const prTask = { source: 'pr_review' as const, pr_number: 42, branch: 'feature/pr-42' };

afterEach(() => {
  for (const dir of created.splice(0)) rmSync(dir, { recursive: true, force: true });
});

describe('issue #336 run overlap', () => {
  it('同じチェックアウトの2つ目の run はロックで止まる', () => {
    const cwd = checkout();
    const first = acquireProjectExecutionLock(cwd, 'run');
    try {
      expect(() => acquireProjectExecutionLock(cwd, 'run')).toThrow(ProjectExecutionAlreadyRunningError);
    } finally {
      first.release();
    }
  });

  it('別のチェックアウトの run は、同じ PR でもロックを同時に取れる', () => {
    const a = acquireProjectExecutionLock(checkout(), 'run');
    const b = acquireProjectExecutionLock(checkout(), 'run');
    try {
      expect(a.owner.ownerId).not.toBe(b.owner.ownerId);
    } finally {
      a.release();
      b.release();
    }
  });

  it('照合を頼まない登録（takt add・MCP の enqueue）は、同じ PR のタスクを2件積める', () => {
    const runner = new TaskRunner(checkout());
    runner.addTask('fix review A', prTask);
    runner.addTask('fix review B', prTask);
    expect(runner.listTasks().filter((task) => task.data?.pr_number === 42)).toHaveLength(2);
  });

  it('照合を頼む登録（system enqueue）だけが、同じ PR の2件目を拒む', () => {
    const runner = new TaskRunner(checkout());
    runner.addTask('fix review A', { ...prTask, deduplicateActiveTargets: true });
    expect(() => runner.addTask('fix review B', { ...prTask, deduplicateActiveTargets: true }))
      .toThrow(ActiveTaskTargetConflictError);
  });

  it('取り出し（claimNextTasks）は、同じ PR の pending 2件を同時に running にする', () => {
    const runner = new TaskRunner(checkout());
    runner.addTask('fix review A', prTask);
    runner.addTask('fix review B', prTask);
    const claimed = runner.claimNextTasks(2);
    expect(claimed).toHaveLength(2);
    expect(claimed.map((task) => task.data?.pr_number)).toEqual([42, 42]);
  });

  it('直接の --pipeline は、実行のロックにもタスクストアにも触れない', () => {
    const sources = ['src/features/pipeline/execute.ts', 'src/features/pipeline/steps.ts']
      .map((path) => readFileSync(join(process.cwd(), path), 'utf8'))
      .join('\n');
    expect(sources).not.toMatch(/project-execution-lock|withProjectExecution|activeTaskTarget|TaskRunner|TaskStore/u);
  });
});
