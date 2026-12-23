# Immich Monorepo Modules

This repository is trimmed to the Rust backend and web frontend for local deployment.

## Application Modules

### `rust/`
- **Purpose:** Rust backend REST/WebSocket API, authentication, Turso database, background jobs, embedded ML inference (`immich-ml`), migration/admin binaries, and contract/e2e verification scripts.
- **Language:** Rust (with Python verification scripts).
- **Main stack:** Tokio, Axum-compatible routing stack, Turso/libSQL, ONNX Runtime (CPU/OpenVINO), ffmpeg, Metal/OpenVINO device support.

### `web/`
- **Purpose:** Browser-based photo and video library frontend.
- **Language:** TypeScript + Svelte.
- **Main stack:** SvelteKit (static adapter), Svelte 5, Vite, Tailwind CSS 4, TanStack Query, MapLibre GL, `@immich/sdk`.

## Shared Packages

### `packages/sdk/`
- **Purpose:** Auto-generated TypeScript client for the Immich OpenAPI specification, consumed by web and e2e tests.
- **Language:** TypeScript.
- **Main stack:** `@oazapfts/runtime`.

## Contracts, Data & Tooling

### `open-api/`
- **Purpose:** OpenAPI specification (`immich-openapi-specs.json`) validated by Rust contract checks and web tests.

### `i18n/`
- **Purpose:** Translation catalogs used by web (`en.json` is the source of truth).

### `e2e/`
- **Purpose:** Rust-backed API, maintenance, and browser end-to-end tests.
- **Language:** TypeScript.
- **Main stack:** Vitest, Playwright, `@immich/sdk`, `supertest`, `socket.io-client`.

### `.github/workflows/rust.yml`
- **Purpose:** CI for the Rust backend, migration/native installs, and Rust-backed e2e/web smoke tests.

## Tooling

- **Package manager:** pnpm workspace (`packages/sdk`, `e2e`, `web`).
- **Task runner:** mise (`mise.toml`, plus `web/mise.toml` and `e2e/mise.toml`).
