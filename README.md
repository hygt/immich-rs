# Immich-rs

Vibe-coded fork of [Immich](https://github.com/immich-app/immich) trimmed to a [backend](rust) rewritten in Rust,
plus the original SvelteKit [web](web) frontend.

> [!CAUTION]  
> Not meant for production use.

## Motivation

Replace the Node.js server, Python ML inference, Postgres, and Valkey/Redis stack with a single Rust server
using an embedded Turso database and the ONNX runtime.

Deployment without Docker Compose: native binaries and systemd.

## Installation

See [NATIVE_DEPLOYMENT.md](rust/NATIVE_DEPLOYMENT.md) for native `cargo install` + systemd setup and
[rust/MIGRATION_RUNBOOK.md](MIGRATION_RUNBOOK.md) to migrate an existing Immich 4.0 instance if needed.

## Missing features

- OAuth/OIDC and passkeys
- Email/SMTP, self-service signup, password reset, notifications/Apprise
- Memories and album activities/comments
- OCR pipeline and OCR search
- Video transcoding and HLS streaming
- XMP sidecar read/write
- Plugins/workflows (WASM runtime)
- FUTO/Yucca backups and full maintenance rollback integration
- Mobile app and CLI (removed from this fork)

Many corners were cut during the rewrite and might not offer 1:1 behavior. Use at your own risk.
