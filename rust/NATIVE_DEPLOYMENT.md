# Native deployment (cargo install + systemd)

The Rust server can run directly on the host as native binaries with no container. The `immich-server` binary can embed the built web frontend, the geodata index, Turso, and the in-process ML engine, so systemd only needs to manage one service. `immich-ml` is still available as an optional standalone HTTP service. For moving an existing Postgres/media deployment, see `rust/MIGRATION_RUNBOOK.md`.

## Prerequisites

- Linux with systemd
- Rust 1.100.1 (`rustup toolchain install 1.100.1 && rustup default 1.100.1`)
- Build-time only: Node.js and pnpm for the web frontend
- Runtime: `ffmpeg`/`ffprobe`, `ca-certificates`, `curl`, `libgomp1`
- Debian/Ubuntu packages:

```bash
sudo apt-get update
sudo apt-get install -y build-essential pkg-config libssl-dev ffmpeg libgomp1 ca-certificates curl git
```

For OpenVINO GPU/NPU inference, install the OpenVINO runtime dependencies required by ONNX Runtime on your distribution and add the service user to the device groups (`render` and `video` on Intel GPUs):

```bash
sudo usermod -aG render,video immich
```

The NUC validation record in `rust/SCALE_BENCHMARKS.md` includes CPU EP, OpenVINO CPU, and OpenVINO GPU measurements for the migrated 363-asset library; on the Kaby Lake NUC the plain CPU EP was slightly faster than the OpenVINO CPU/GPU paths, while all three paths loaded successfully.

## Quick install from a fork checkout

```bash
git clone <your-fork-url> immich
cd immich
git checkout feature/rust
./rust/install-native.sh --enable
```

`install-native.sh` builds the web frontend with pnpm, downloads GeoNames geodata if needed, runs `cargo install` into a temporary staging root with the web/geodata assets embedded, installs `immich-server`, `immich-admin`, `immich-ml`, and `immich-migrate-pg` under `/usr/local/bin`, creates the `immich` system user and `/etc/immich/immich.env`, installs the systemd units, and enables/starts `immich-server.service`.

Useful options:

```bash
./rust/install-native.sh --help
./rust/install-native.sh --prefix /opt/immich --no-systemd
./rust/install-native.sh --git-url <your-fork-url> --git-ref feature/rust --enable
./rust/install-native.sh --skip-web-build --debug
```

## Direct `cargo install --git`

Prepare the web build and geodata once in a checkout:

```bash
pnpm install --frozen-lockfile
pnpm --filter @immich/sdk build
pnpm --filter immich-web build
./rust/fetch-geodata.sh
```

Install from the fork with those asset directories embedded:

```bash
export IMMICH_EMBED_WEB_DIR="$PWD/web/build"
export IMMICH_EMBED_GEODATA_DIR="$PWD/rust/geodata"
cargo install --git <your-fork-url> --branch feature/rust --locked \
  --root "$HOME/.local" immich-server immich-ml immich-migrate-pg
```

Without the embed environment variables the binaries still work, but the web root and geodata must be provided at runtime with `IMMICH_WEB_ROOT` and `IMMICH_GEODATA_DIR`; a missing geodata directory leaves map/place search empty.

## Configuration

Edit `/etc/immich/immich.env` and restart the service after changing values. Default paths:

- Database: `/var/lib/immich/immich.db`
- Media/library: `/var/lib/immich/media`
- Model cache: `/var/cache/immich/models`
- Web build/geodata: embedded in the server binary; override with `IMMICH_WEB_ROOT` / `IMMICH_GEODATA_DIR` if needed

Common environment variables:

| Variable | Default | Purpose |
| --- | --- | --- |
| `IMMICH_HOST` | `0.0.0.0` | Listen address |
| `IMMICH_PORT` | `2283` | Listen port |
| `IMMICH_DATABASE_PATH` | `/var/lib/immich/immich.db` | Turso/SQLite database file |
| `IMMICH_MEDIA_LOCATION` | `/var/lib/immich/media` | Media library root |
| `MACHINE_LEARNING_CACHE_FOLDER` | `/var/cache/immich/models` | Model cache directory |
| `MACHINE_LEARNING_OPENVINO_DEVICE` | `CPU` | OpenVINO device (`CPU`, `GPU`, `NPU`) |
| `MACHINE_LEARNING_DISABLE_OPENVINO` | `false` | Disable OpenVINO EP and force ONNX Runtime CPU EP |
| `MACHINE_LEARNING_PRELOAD__CLIP__VISUAL` / `TEXTUAL` | unset | Preload CLIP models at startup |
| `MACHINE_LEARNING_PRELOAD__FACIAL_RECOGNITION__DETECTION` / `RECOGNITION` | unset | Preload face models at startup |
| `MACHINE_LEARNING_MODEL_TTL` | `300` | Idle in-memory model eviction TTL in seconds (`0` disables) |
| `MACHINE_LEARNING_OFFLINE` | `false` | Fail model loads that are not already in the cache instead of downloading |
| `MACHINE_LEARNING_MODEL_REVISION` | `v2` | Model repository revision (`main` matches legacy cache layouts) |
| `HF_TOKEN` | unset | Hugging Face token for gated/rate-limited model downloads |
| `IMMICH_CONFIG_MACHINE_LEARNING_ENABLED` | `true` | Toggle in-process ML |

Set `IMMICH_MEDIA_LOCATION` to your existing library path when migrating from another deployment. The migration CLI reads `IMMICH_DATABASE_PATH` by default or accepts `--sqlite` and `--pg-url`; run it before starting the service:

```bash
sudo -u immich immich-migrate-pg \
  --pg-url postgres://user:pass@host/immich \
  --sqlite /var/lib/immich/immich.db \
  --media-root /var/lib/immich/media
```

## Supported topology and single-writer assumptions

The supported deployment is one `immich-server` process per Turso database on a single Linux host with the database, media, backups, and model cache on local filesystems (ext4/xfs/btrfs/apfs). Turso runs with multiprocess WAL for same-host tool access, but it is not a network filesystem database: do not put the database on NFS/SMB and do not run multiple `immich-server` replicas against the same database file.

- `immich-server` is the only long-running writer. It owns uploads, jobs, realtime, and API writes.
- `immich-admin` can run while the server is active for `list-users`, `grant-admin`, `reset-admin-password`, password-login/maintenance flags, and `schema-check`. Use the admin API maintenance/restore flow for online backups and restore.
- `immich-migrate-pg` requires the server to be stopped for a normal or `--resume` migration during cutover. `--verify-only` is read-only and can inspect the database while the server is running.
- `immich-admin checkpoint` is an offline maintenance command: stop `immich-server`, run `sudo -u immich immich-admin checkpoint`, then start it again when WAL growth after crashes or heavy load needs compaction.
- The optional standalone `immich-ml` service does not touch Turso and may run alongside the server; it shares `/var/cache/immich/models` with the embedded ML engine.
- Horizontal scaling, multi-writer server clusters, shared network storage for the database, and Postgres/Redis runtime dependencies are out of scope for this topology. Postgres is only a migration source.

`rust/reliability-check.py` exercises the supported model: concurrent server + admin access under mixed load, backup snapshots under load, SIGKILL during uploads/jobs with queue recovery, SIGKILL during migration followed by `--resume`, WAL checkpoint compaction, and multi-process migration verification against Postgres. Run it with:

```bash
cd rust
cargo build -p immich-server --bins -p immich-loadtest -p immich-migrate-pg
PG_URL=postgres://user:pass@127.0.0.1:5432/immich_disposable ./reliability-check.py
```

## systemd operation

```bash
sudo systemctl enable --now immich-server
sudo systemctl status immich-server
sudo journalctl -u immich-server -f
sudo systemctl restart immich-server
```

Health and metrics endpoints:

```bash
curl -fsS http://127.0.0.1:2283/healthz
curl -fsS http://127.0.0.1:2283/readyz
curl -fsS http://127.0.0.1:2283/metrics
```

## Optional standalone `immich-ml` service

`immich-server` embeds ML in-process by default. The standalone HTTP ML service is optional and exposes `/ping` and `/predict` on `127.0.0.1:3003`:

```bash
sudo systemctl enable --now immich-ml
curl -fsS http://127.0.0.1:3003/ping
```

Both units read `/etc/immich/immich.env` and share `/var/cache/immich/models`. Quiet the embedded engine with `IMMICH_CONFIG_MACHINE_LEARNING_ENABLED=false` only if you are not using server-side ML jobs.

## Updating

```bash
git pull
./rust/install-native.sh
```

If the service was already running, the installer restarts it; otherwise enable it with `sudo systemctl enable --now immich-server`.

## Manual service registration

Copy `rust/systemd/immich-server.service` (and `immich-ml.service`) to `/etc/systemd/system/`, copy `rust/systemd/immich.env.example` to `/etc/immich/immich.env`, create the `immich` user and `/var/lib/immich` + `/var/cache/immich`, then run:

```bash
sudo systemctl daemon-reload
sudo systemctl enable --now immich-server
```
