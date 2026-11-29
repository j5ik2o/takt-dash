// 試しのプロジェクトにタスクを積む（使い捨ての場所だけ）。node feed.mjs <proj> <wf> <count> <prefix>
const { TaskRunner } = await import('/Users/j5ik2o/local/takt-custom/dist/infra/task/runner.js');
const [dir, wf, count, prefix, goalId] = process.argv.slice(2);
const r = new TaskRunner(dir);
for (let i = 0; i < Number(count); i++) r.addTask(`trial task ${prefix}-${i}`, { name: `${prefix}-${i}`, workflow: wf, ...(goalId ? { goal_id: goalId } : {}) });
console.log('added', count);
