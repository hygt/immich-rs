# Migration and cutover runbook

Use this runbook to move an existing Immich Postgres deployment to the native Rust server with Turso, systemd, and the existing media library.

## Cutover principles

- Run `immich-migrate-pg` only while the Rust server is stopped. Turso is single-writer; do not run `immich-server` and a normal migration against the same database at the same time.
- Treat Postgres as read-only during the migration. Stop the legacy Immich server (or put it in maintenance mode) before taking the final database backup so the source does not change mid-migration.
- Keep the legacy Postgres database, media files, and deployment units untouched until the Rust server has passed smoke checks. They are the rollback path.
- Use `--resume` after an interrupted migration. Matching tables are skipped and migration restarts from the first table whose row count, blob totals, or embedding lengths differ.
- Snapshot the existing Turso database before any cutover rerun if it already contains data.

## Prerequisites

- Native binaries installed with `rust/install-native.sh` or `cargo install` (see [NATIVE_DEPLOYMENT.md](NATIVE_DEPLOYMENT.md)):
  - `immich-server`
  - `immich-admin`
  - `immich-migrate-pg`
  - `immich-ml` (optional standalone)
- Access to the source Postgres connection URL (`postgres://...`) with read access to the `public` schema.
- Media directory available on the target host. Logical `/data/...` asset paths are resolved against `--media-root` (for example `/var/lib/immich/media` containing `upload/`, `library/`, `thumbs/`).
- `ffmpeg`/`ffprobe` installed for video metadata/keyframes and thumbnails.
- Free disk space for the Turso database, WAL, model cache, and backups.

## 1. Preflight and backup

On the old deployment:

```bash
# Stop writes: stop the legacy Immich server or enable maintenance mode.
# Export a final logical/custom-format dump and keep it off the target host.
pg_dump -Fc --no-owner --no-privileges -d immich -f immich-full.dump
# Or keep a plain schema for reference:
pg_dump --schema-only -d immich -f immich-schema.sql
```

On the target host:

```bash
sudo systemctl stop immich-server || true
sudo -u immich cp /var/lib/immich/immich.db /var/lib/immich/immich.db.pre-cutover-$(date +%Y%m%d%H%M%S) 2>/dev/null || true
sudo install -d -o immich -g immich /var/lib/immich/media
```

Confirm the media root has the paths referenced by `asset.originalPath` (`/data/upload/...`, `/data/library/...`, etc.) and that the same disk layout is mounted at the target media root.

## 2. Migrate

Run the migration CLI with a report file. The default table list covers the supported API/DB features and skips transient/audit/deferred tables:

```bash
sudo -u immich immich-migrate-pg \
  --pg-url 'postgres://user:password@postgres-host:5432/immich' \
  --sqlite /var/lib/immich/immich.db \
  --media-root /var/lib/immich/media \
  --report-json /var/lib/immich/migration-report.json
```

Useful options:

```text
--reset               Clear migrated tables in target before migrating
--resume              Skip matching tables and resume from first changed table
--verify-only         Compare existing target against Postgres without writing
--tables a,b,c        Limit to a comma-separated table list
--media-root <path>   Verify migrated /data paths exist under this root
--json                Print JSON report to stdout
--dry-run             Validate mapping and print plan without writing
```

Migration behavior to expect:

- `asset_keyframe`, `smart_search`, and `face_search` are migrated; vector embeddings are converted to 2048-byte float32 blobs and checked for length. Postgres vector/`halfvec` columns must be available in the source schema; text/hex embedding columns are also accepted.
- `asset_upload` columns `updatedAt` and `updateId` are synthesized when absent from older schemas.
- Logical paths under `/data/` stay logical in Turso and are checked against `--media-root` when supplied. Asset checksums must be 20-byte SHA-1 blobs; GPS coordinates must be in valid ranges.
- Existing vector sidecar files (`<sqlite>.<kind>.ann`) are removed after a successful migration so the index is rebuilt from migrated embeddings.

Success requires exit code 0, no table `mismatch`, `Foreign key check: ok`, no missing media (`media.missing == 0` when `--media-root` is set), zero invalid GPS rows, and zero invalid checksum lengths.

## 3. Verify

Run verification again without writing, then an offline database integrity check:

```bash
sudo -u immich immich-migrate-pg \
  --pg-url 'postgres://user:password@postgres-host:5432/immich' \
  --sqlite /var/lib/immich/immich.db \
  --verify-only \
  --media-root /var/lib/immich/media \
  --report-json /var/lib/immich/migration-verify.json

sudo -u immich immich-admin schema-check
```

Inspect the JSON report in `/var/lib/immich/migration-report.json`:

```bash
python3 - <<'PY'
import json
r = json.load(open('/var/lib/immich/migration-report.json'))
print('mode:', r['mode'])
print('skippedSourceTables:', len(r['skippedSourceTables']))
print('foreignKeyViolations:', len(r['foreignKeyViolations']))
print('verification:', json.dumps(r['verification'], indent=2))
bad = [t['table'] for t in r['tables'] if t['status'] == 'mismatch']
print('mismatched tables:', bad)
PY
```

If the migration was interrupted, rerun with `--resume` using the same target database. If verification finds mismatches, inspect the table notes and rerun `--resume`; use `--reset` only for a disposable target database.

## 4. Start and smoke-test the Rust server

```bash
sudo systemctl enable --now immich-server
sudo systemctl status immich-server
curl -fsS http://127.0.0.1:2283/healthz
curl -fsS http://127.0.0.1:2283/readyz
curl -fsS http://127.0.0.1:2283/api/server/ping
sudo journalctl -u immich-server -n 100 --no-pager
```

Smoke checks:

- Log in with an existing migrated user and confirm the library/timeline loads.
- Open an existing photo/video thumbnail and download one original asset.
- Confirm map markers / reverse geocoding work for GPS assets.
- Run a metadata/search query and confirm smart search/face pages load if those models are configured.
- Check `/metrics` for asset/user/job counts and verify queued jobs drain (`/api/jobs`) without failures.
- Verify backups: create a database backup via the admin API/UI and download it.

If model names or revisions changed, queue `SmartSearch`/`FaceDetection` jobs or trigger `VectorIndexRebuild`; embeddings migrated from the old server remain usable only when dimensions/model match.

## 5. Rollback

Before cutover validation completes, leave the old deployment and media read-only and available.

If the Rust server fails validation:

1. Stop the new service: `sudo systemctl stop immich-server`.
2. To retry the conversion: fix the cause, restore/rename the pre-cutover Turso database copy if needed, then rerun `immich-migrate-pg --reset` (or `--resume`) with the same source Postgres and media root.
3. To return to the legacy deployment: start the legacy Immich service/containers with the untouched Postgres database and media files. No migration step writes to Postgres or media, so rollback requires no reverse migration.
4. If the Rust server had already accepted new writes before rollback, restore the pre-cutover Turso snapshot (or a database backup taken after cutover if intentionally keeping new data) before restarting.

## Systemd maintenance window checklist

```bash
# 1. Freeze legacy writes (stop old service or enable maintenance mode)
# 2. Ensure final Postgres dump/backup exists
# 3. Stop Rust service and snapshot existing Turso DB if present
# 4. Run migration with --media-root and --report-json
# 5. Run --verify-only and immich-admin schema-check
# 6. Start immich-server and run smoke/health checks
# 7. Keep legacy deployment until accepted, then retire on your schedule
```
