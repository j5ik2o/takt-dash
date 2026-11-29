// 試しのプロジェクトのゴールを作る・通知を足す（使い捨ての場所だけ）。node goal.mjs <proj> create|notify <id>
import { randomUUID } from 'node:crypto';
const { GoalStore } = await import('/Users/j5ik2o/local/takt-custom/dist/infra/goals/store.js');
const [dir, cmd, idArg] = process.argv.slice(2);
const store = new GoalStore(dir);
const now = new Date().toISOString();
const base = (id, extra) => ({ id, objective: 'trial goal for #40 measurement', branch: 'main', status: 'created', executionStatus: 'active', createdAt: now, workLog: [], notifications: [], questions: [], outOfScope: [], acceptanceCriteria: ['trial'], constraints: [], mode: 'local', acceptanceCriteriaVersion: 1, startBranch: 'main', integrationBranch: 'takt/trial-goal', ...extra });
if (cmd === 'create-merge-wait') {
  // PR を持つ人のマージ待ちのゴール（gh の確かめを走らせるため。PR は読むだけ）。
  const id = idArg ?? randomUUID();
  const sha = 'a'.repeat(40);
  const g = await store.create(base(id, { status: 'awaiting_merge', integrationBranch: 'takt/trial-merge',
    completion: { goalBranch: 'takt/trial-merge', goalSha: sha, targetBranch: 'main', summary: 'trial', changeSummary: { filesChanged: 0, additions: 0, deletions: 0, files: [], truncated: false, totalsTruncated: false }, instructions: [] },
    pullRequest: { number: 485, url: 'https://github.com/j5ik2o/takt-dash/pull/485' } }));
  console.log('created', g.id);
} else if (cmd === 'create') {
  const id = idArg ?? randomUUID();
  try {
    const g = await store.create({ id, objective: 'trial goal for #40 measurement', branch: 'main', status: 'created', executionStatus: 'active', createdAt: now, workLog: [], notifications: [], questions: [], outOfScope: [], acceptanceCriteria: ['trial'], constraints: [], mode: 'local', acceptanceCriteriaVersion: 1, startBranch: 'main', integrationBranch: 'takt/trial-goal' });
    console.log('created', g.id);
  } catch (e) { console.log(JSON.stringify(e.issues ?? String(e)).slice(0, 1500)); }
} else {
  const { appendGoalNotification } = await import('/Users/j5ik2o/local/takt-custom/dist/infra/goals/notifications.js');
  await store.update(idArg, (g) => appendGoalNotification(g, { kind: 'progress', body: `trial notification ${now}`, severity: 'info' }, { progress: true }));
  console.log('notified');
}
