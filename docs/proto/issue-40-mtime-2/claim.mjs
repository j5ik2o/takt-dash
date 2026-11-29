import { createHash } from 'node:crypto';
import { readFileSync, statSync, mkdirSync } from 'node:fs';
import { join } from 'node:path';
const { TaskRunner } = await import('/Users/j5ik2o/local/takt-custom/dist/infra/task/runner.js');
const h = (p) => { const b = readFileSync(p); const s = statSync(p); return `sha=${createHash('sha256').update(b).digest('hex').slice(0,12)} ino=${s.ino} mtime=${s.mtimeMs} size=${s.size}`; };
for (const dir of process.argv.slice(2)) {
  mkdirSync(join(dir, '.takt'), { recursive: true });
  const r = new TaskRunner(dir);
  const f = join(dir, '.takt', 'tasks.yaml');
  if (dir.endsWith('projB')) {
    r.addTask('probe task one', { name: 'probe-one' });
    
    const c = r.claimNextTasks(1); console.log('claimed', c.map(t => t.name));
  }
  console.log(dir.split('/').pop(), 'before', h(f));
  for (let i = 0; i < 3; i++) { const c = r.claimNextTasks(1); console.log(' empty claim', i, c.length, h(f)); }
}
