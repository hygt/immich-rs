import { spawn } from 'node:child_process';
import { resolve } from 'node:path';

export default async function setup() {
  const rustDir = resolve(import.meta.dirname, '../../rust');
  const child = spawn('./e2e-server.sh', [], {
    cwd: rustDir,
    env: { ...process.env, RESET_DB: '1' },
    stdio: ['ignore', 'pipe', 'pipe'],
  });

  let output = '';
  child.stdout.on('data', (data) => (output += data.toString()));
  child.stderr.on('data', (data) => (output += data.toString()));

  const deadline = Date.now() + 60_000;
  while (Date.now() < deadline) {
    if (child.exitCode !== null) {
      throw new Error(`Rust e2e server exited during startup:\n${output}`);
    }
    try {
      const response = await fetch('http://127.0.0.1:2285/api/server/ping');
      if (response.ok) {
        return async () => {
          child.kill('SIGTERM');
        };
      }
    } catch {
      // server not ready yet
    }
    await new Promise((resolve) => setTimeout(resolve, 250));
  }

  child.kill('SIGTERM');
  throw new Error(`Timed out starting Rust e2e server:\n${output}`);
}
