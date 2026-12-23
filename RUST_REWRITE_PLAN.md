# Immich Rust Rewrite: Status and Backlog

## Overview

This fork keeps only the Rust backend and the original SvelteKit web frontend. Production runs as native binaries and systemd services without Docker Compose, Node, Python, Postgres, or Redis/Valkey.

- **Server runtime:** single `immich-server` binary with axum routes, embedded Turso database, durable in-process job queue, Socket.IO-compatible realtime, embedded web assets/geodata, and in-process ML (optional standalone `immich-ml`).
- **ML runtime:** ONNX Runtime with OpenVINO EP and CPU fallback; CLIP/SigLIP2/MCLIP embeddings and InsightFace face detection/recognition.
- **API contract:** `open-api/immich-openapi-specs.json` is the compatibility contract. Deferred features keep compatible API stubs.
- **Production deployment:** native `cargo install` + systemd ([NATIVE_DEPLOYMENT.md](rust/NATIVE_DEPLOYMENT.md), [MIGRATION_RUNBOOK.md](rust/MIGRATION_RUNBOOK.md)). `rust/Dockerfile` is a development/smoke artifact only.
- **Removed from the working tree:** Node `server/`, Python `machine-learning/`, mobile, native, CLI/plugin packages, docs, Docker Compose, and unrelated CI/Mise configuration remain available in git history.

## Directory structure

```text
.
├── rust/                          Rust workspace and verification scripts
│   ├── crates/
│   │   ├── immich-server/         axum API, auth, Turso schema, jobs, media, metadata, search, admin, realtime
│   │   ├── immich-ml/             ONNX Runtime engine, CLIP/SigLIP2/MCLIP, InsightFace, OpenVINO/CPU, image decode/ICC
│   │   ├── immich-migrate-pg/     Postgres -> Turso migration CLI with resume/verification
│   │   ├── immich-contract-check/ OpenAPI route and schema contract checker
│   │   └── immich-loadtest/       upload/queue load harness
│   ├── systemd/                   immich-server.service, immich-ml.service, immich.env.example
│   ├── fixtures/                  migration SQL fixture and ML golden embeddings
│   ├── geodata/                   GeoNames inputs and generated geodata cache (ignored)
│   ├── install-native.sh          native install + systemd setup
│   ├── e2e-server.sh              local Rust test server
│   ├── check-openapi.sh, contract-runtime.py, security-check.py, search-parity.py,
│   │   metadata-parity.py, ml-cache-check.py, video-playback-check.py, scale-bench.py,
│   │   soak-test.sh, reliability-check.py, migration-fixture.sh, nuc-ml-bench.py
│   └── NATIVE_DEPLOYMENT.md, MIGRATION_RUNBOOK.md, SCALE_BENCHMARKS.md
├── web/                           SvelteKit frontend (user/admin/auth/maintenance routes)
├── packages/sdk/                  generated TypeScript API client
├── open-api/immich-openapi-specs.json
├── i18n/                          translation catalogs (`en.json` is source of truth)
├── e2e/
│   ├── src/rust-server.ts         local Rust server setup for Vitest/Playwright
│   ├── src/specs/server/          Rust API and admin Vitest specs
│   ├── src/specs/maintenance/     maintenance server specs and web flows
│   ├── src/specs/web/             auth, websocket, and smoke Playwright specs
│   └── test-assets/               test media submodule
├── .github/workflows/rust.yml     Rust checks, e2e, web smoke, migration, native install CI
├── mise.toml, web/mise.toml, e2e/mise.toml
├── pnpm-workspace.yaml, pnpm-lock.yaml
├── README.md, MODULES.md, AGENTS.md, RUST_REWRITE_PLAN.md
```

## What was done

- **API and persistence:** Rust API covering the OpenAPI route contract, auth/sessions/API keys, users/partners, assets/uploads/trash/stacks, albums/tags, people/faces, timeline/map/geodata, search, sync stream/version history, realtime events, minimal shared links/external libraries, admin/CLI endpoints, maintenance mode, Turso schema and multi-process WAL.
- **Media:** EXIF/XMP/GPS/maker-note metadata extraction, thumbnails/previews, thumbhash, person thumbnail square crops, ICC-to-sRGB preview conversion, video keyframes/thumbnails, storage templates, duplicate/integrity/cleanup jobs, and original video byte-range streaming (no transcoding/HLS).
- **ML:** Rust CLIP/SigLIP2/MCLIP and InsightFace pipelines, OpenVINO EP + CPU fallback, model download/cache/offline mode/TTL eviction, smart-search and face-search embeddings, face clustering, and model-switch invalidation.
- **Search and scale:** scoped IVF vector sidecar index with fallback, persisted trigram text index with incremental refresh, cached geodata spatial/trigram search, and benchmarks for 10k/100k assets and 100k vectors ([SCALE_BENCHMARKS.md](rust/SCALE_BENCHMARKS.md)).
- **Migration and operations:** Postgres-to-Turso migration CLI with resume/verification/media checks, Turso snapshot backup/restore with maintenance rollback on failure, Prometheus metrics with `/healthz`/`/readyz`, security/permission matrix checks, and crash/reliability tooling.
- **Deployment:** native `cargo install`/systemd installer with embedded web/geodata assets. NUC validation migrated the live 363-asset dump and validated smart-search/face parity against the Python reference, with the native service on port `2284` and legacy containers still on `2283` for rollback.
- **Verification:** OpenAPI route/runtime contract checks, security/search/metadata/ML/video checks, Rust API e2e (`372 passed`, `3 skipped`), maintenance e2e (`20 passed`), and Playwright web/maintenance smoke (`15 passed`). Recent fixes include explore places data, binary disk usage reporting, preview ICC color management, person thumbnail cropping, fork version footer (`v4.0.0-rs`), and hiding unavailable FUTO backup entry points.

### Common commands

```bash
mise //:rust:check
mise //:rust:build
mise //e2e:test
mise //e2e:test-maintenance
mise //e2e:test-web
mise //web:check
mise //web:build
```

Verification scripts under `rust/` can be run directly (for example `./check-openapi.sh`, `./contract-runtime.py`, `./security-check.py`).

## Backlog

### Rollout

- [ ] Cut over the NUC from validation port `2284` to production port `2283`: stop legacy containers, set `IMMICH_PORT=2283` in `/etc/immich/immich.env`, restart `immich-server`, run smoke checks, then retire the legacy containers.

### Deferred features (API stubs remain)

- [ ] OAuth/OIDC and passkeys
- [ ] Email/SMTP, self-service signup, password reset, notifications/Apprise
- [ ] Memories and album activities/comments
- [ ] OCR pipeline and OCR search
- [ ] Video transcoding and HLS streaming
- [ ] XMP sidecar read/write
- [ ] Plugins/workflows (WASM runtime)
- [ ] FUTO/Yucca backups and full maintenance rollback integration

### Optional hardening and parity

- [ ] Broaden shared-link and external-library behavior beyond minimal compatibility if needed.
- [ ] Improve exotic media parity: HDR AVIF/JXL/gain maps, native codec reuse, RAW/metadata edge cases beyond current fixtures.
- [ ] Benchmark and tune vector search at 1M+ vectors; tune large-candidate text-search fallback.
- [ ] Add disk-level ML model cache eviction and Python-generated golden fixtures (NUC parity is already validated).
- [ ] Expand Playwright coverage for editing, sharing, bulk actions, people/faces, and responsive flows.
- [ ] Validate the CI workflow on GitHub-hosted runners; align observability metric names/labels with upstream where needed.
- [ ] Mobile and CLI support are out of scope for this fork.
