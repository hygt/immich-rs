# e2e/AGENTS.md

End-to-end tests against the local Rust backend (server on port 2285): API specs with Vitest, browser specs with Playwright.

## Rules

- `test-assets/` is a git submodule; initialize it before running exif or upload specs.
- Use the shared helpers in `src/utils.ts` (`utils.adminSetup`, `utils.userSetup`, `utils.resetDatabase`, `utils.createAsset`, `utils.waitForQueueFinish`, `asBearerAuth`, `asKeyAuth`, `immichAdmin`) instead of re-implementing login or fixtures.

## Skills

- **Build the server first**: `mise //:rust:build` builds the debug `immich-server`/`immich-admin` binaries used by the tests.
- **Run API specs**: `src/specs/server/**/*.e2e-spec.ts`, run with `mise //e2e:test`. If nothing answers at `127.0.0.1:2285`, the Vitest global setup starts `rust/e2e-server.sh`; set `VITEST_DISABLE_SERVER_SETUP=true` to reuse a running server. One file: `pnpm exec vitest --run src/specs/server/api/album.e2e-spec.ts`. Maintenance-mode specs use `mise //e2e:test-maintenance` or `pnpm exec vitest --run --config vitest.maintenance.config.ts`.
- **Run browser specs**: Playwright projects are `web` (`src/specs/web/`, real backend) and `maintenance` (`src/specs/maintenance/web/`). `mise //e2e:test-web` builds the SDK and installs browsers first; Playwright starts the local Rust server if needed. One project or file: `pnpm exec playwright test --project=web src/specs/web/auth.e2e-spec.ts`; add `--ui` for the Playwright UI. Set `PLAYWRIGHT_DISABLE_WEBSERVER=1` to reuse a running server.
- **Write an API spec**: in `beforeAll` call `await utils.resetDatabase()` and `admin = await utils.adminSetup()`, create users with `utils.userSetup(admin.accessToken, dto)`, and call the server through `@immich/sdk` functions with `asBearerAuth(token)` or through `supertest` on `app` for raw status-code and validation checks. After uploads, `await utils.waitForQueueFinish(admin.accessToken, 'thumbnailGeneration')` before asserting on derived data.
