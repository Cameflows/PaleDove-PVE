import { spawn } from 'node:child_process';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const rootDir = resolve(dirname(fileURLToPath(import.meta.url)), '../..');
const serverDir = resolve(rootDir, 'server');
const isWin = process.platform === 'win32';

const children = [
  spawn('cargo', ['run'], {
    cwd: serverDir,
    stdio: 'inherit',
    env: process.env,
  }),
  spawn(isWin ? 'pnpm.cmd' : 'pnpm', ['--filter', '@paledove/web', 'dev'], {
    cwd: rootDir,
    stdio: 'inherit',
    env: process.env,
    shell: isWin,
  }),
];

let exiting = false;
function shutdown(code = 0) {
  if (exiting) return;
  exiting = true;
  for (const child of children) {
    if (!child.killed) {
      child.kill('SIGTERM');
    }
  }
  process.exit(code);
}

for (const child of children) {
  child.on('exit', (code) => {
    if (!exiting) shutdown(code ?? 0);
  });
}

process.on('SIGINT', () => shutdown(0));
process.on('SIGTERM', () => shutdown(0));
