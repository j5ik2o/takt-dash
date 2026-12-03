import { execFileSync, spawnSync } from 'node:child_process';
import { existsSync, readFileSync } from 'node:fs';

const directory = 'node_modules/@informalsystems/quint';
const manifest = `${directory}/package.json`;
if (!existsSync(manifest) && process.env.NODE_ENV === 'production') process.exit(0);

if (JSON.parse(readFileSync(manifest, 'utf8')).version !== '0.32.0') {
  throw new Error('Review the Apalache archive patch before changing the Quint version.');
}

const args = ['apply', `--directory=${directory}`];
const patch = 'scripts/quint-0.32.0-apalache.patch';
if (spawnSync('git', [...args, '--reverse', '--check', patch], { stdio: 'ignore' }).status !== 0) {
  execFileSync('git', [...args, patch], { stdio: 'inherit' });
}
