import { defineConfig } from 'vitest/config';

const skipServerSetup = process.env.VITEST_DISABLE_SERVER_SETUP === 'true';

const globalSetup: string[] = [];
if (!skipServerSetup) {
  try {
    await fetch('http://127.0.0.1:2285/api/server/ping');
  } catch {
    globalSetup.push('src/rust-server.ts');
  }
}

export default defineConfig({
  test: {
    name: 'e2e:maintenance',
    retry: process.env.CI ? 4 : 0,
    include: ['src/specs/maintenance/server/**/*.e2e-spec.ts'],
    globalSetup,
    testTimeout: 15_000,
    pool: 'threads',
    maxWorkers: 1,
    isolate: false,
  },
  resolve: {
    tsconfigPaths: true,
  },
});
