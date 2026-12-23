#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")"
PG_URL="${PG_URL:-postgres://postgres:postgres@127.0.0.1:5432/immich}"
BIN="${IMMICH_MIGRATE_PG_BIN:-./target/debug/immich-migrate-pg}"
WORK="${MIGRATION_FIXTURE_WORK_DIR:-$(mktemp -d "${TMPDIR:-/tmp}/immich-migration-fixture.XXXXXX")}"
cleanup() {
  if [[ "${KEEP_MIGRATION_FIXTURE_WORK_DIR:-0}" != "1" ]]; then
    rm -rf "${WORK}"
  fi
}
trap cleanup EXIT
mkdir -p "${WORK}/media/upload"
printf 'image' > "${WORK}/media/upload/asset1.jpg"
psql "${PG_URL}" -v ON_ERROR_STOP=1 -q -f fixtures/migration-minimal.sql
echo "==> migrate fixture"
"${BIN}" --pg-url "${PG_URL}" --sqlite "${WORK}/target.db" --tables cluster_group,user,asset,asset_exif,asset_metadata,asset_keyframe,smart_search,system_metadata --media-root "${WORK}/media"
echo "==> verify-only"
"${BIN}" --pg-url "${PG_URL}" --sqlite "${WORK}/target.db" --verify-only --tables cluster_group,user,asset,asset_exif,asset_metadata,asset_keyframe,smart_search,system_metadata --media-root "${WORK}/media"
echo "==> resume no-op"
"${BIN}" --pg-url "${PG_URL}" --sqlite "${WORK}/target.db" --resume --tables cluster_group,user,asset,asset_exif,asset_metadata,asset_keyframe,smart_search,system_metadata --media-root "${WORK}/media"
echo "==> resume after tampering"
python3 - "${WORK}/target.db" <<'PY'
import sqlite3, sys
conn = sqlite3.connect(sys.argv[1])
conn.execute("DELETE FROM asset_keyframe")
conn.execute("DELETE FROM smart_search")
conn.commit()
conn.close()
PY
"${BIN}" --pg-url "${PG_URL}" --sqlite "${WORK}/target.db" --resume --tables cluster_group,user,asset,asset_exif,asset_metadata,asset_keyframe,smart_search,system_metadata --media-root "${WORK}/media"
echo "migration fixture check passed"
