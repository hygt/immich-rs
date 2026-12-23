# AGENTS.md

Trimmed Immich monorepo for local deployment:

- `rust/` — Rust backend (`immich-server`), embedded ML (`immich-ml`), migration/admin binaries, and e2e/contract checks. See `rust/NATIVE_DEPLOYMENT.md`, `rust/MIGRATION_RUNBOOK.md`, and `rust/SCALE_BENCHMARKS.md`.
- `web/` — SvelteKit web frontend. Read `web/AGENTS.md` before changing it.
- `packages/sdk/` — generated TypeScript API client used by web and e2e.
- `i18n/` — web translation catalogs.
- `open-api/immich-openapi-specs.json` — API contract checked by Rust tests.
- `e2e/` — Rust-backed API and Playwright tests. Read `e2e/AGENTS.md` before changing them.

## Rules

- Run build, lint, test, and codegen tasks through mise: `mise //<dir>:<task>`, root tasks as `mise //:<task>`. `mise tasks ls --all` lists them.
- Never hand-edit generated files: `open-api/immich-openapi-specs.json` and `packages/sdk/src/fetch-client.ts`.
- Only edit `i18n/en.json`; other locale files come from Weblate.
- Do not add code comments. Make the code self-explanatory through naming and structure instead.
- PR titles are conventional commits. Keep a PR to one focused change.
- No PRs of LLM-generated code; the human contributor must understand and explain every change.

## Skills

- **Regenerate the TypeScript SDK**: after changing the API contract, run `mise //:open-api-typescript` and `mise //:sdk:build`.
- **Add a translation string**: add the key to `i18n/en.json`, then run `mise //:i18n:format-fix` so the file stays key-sorted. Web keys are typed against `en.json`, so the key must exist before `tsc` passes.
- **Verify Rust changes**: run `mise //:rust:check`, the Rust scripts in `rust/`, and `mise //e2e:test` / `mise //e2e:test-maintenance` as needed.
