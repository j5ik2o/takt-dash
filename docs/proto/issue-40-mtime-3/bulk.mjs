// 試しのプロジェクトの tasks.yaml を本番の大きさにする（終わったタスクを積む。使い捨ての場所だけ）。node bulk.mjs <proj> <count>
const { TaskStore } = await import('/Users/j5ik2o/local/takt-custom/dist/infra/task/store.js');
const [dir, count] = process.argv.slice(2);
const store = new TaskStore(dir);
const now = new Date().toISOString();
const filler = 'trial filler text for the #40 measurement. '.repeat(50);
store.update((current) => ({ tasks: [...current.tasks, ...Array.from({ length: Number(count) }, (_, i) => ({
  name: `bulk-${i}`, slug: `bulk-${i}`, status: 'completed', content: `${filler} ${i}`,
  created_at: now, started_at: now, completed_at: now, owner_pid: null,
}))] }));
console.log('bulk', count);
