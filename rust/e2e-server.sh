#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")"

export IMMICH_ENV="${IMMICH_ENV:-testing}"
export IMMICH_PORT="${IMMICH_PORT:-2285}"
export IMMICH_DATABASE_PATH="${IMMICH_DATABASE_PATH:-/tmp/immich-e2e.db}"
export IMMICH_CONFIG_MACHINE_LEARNING_ENABLED="${IMMICH_CONFIG_MACHINE_LEARNING_ENABLED:-false}"
export IMMICH_TEST_ASSET_DIR="${IMMICH_TEST_ASSET_DIR:-$(cd .. && pwd)/e2e/test-assets}"
export IMMICH_GEODATA_DIR="${IMMICH_GEODATA_DIR:-$(pwd)/geodata}"
export IMMICH_BUILD="${IMMICH_BUILD:-1234567890}"
export IMMICH_BUILD_IMAGE="${IMMICH_BUILD_IMAGE:-e2e}"
export IMMICH_SOURCE_REF="${IMMICH_SOURCE_REF:-e2e}"
export IMMICH_SOURCE_COMMIT="${IMMICH_SOURCE_COMMIT:-e2eeeeeeeeeeeeeeeeee}"

if [[ "${RESET_DB:-0}" == "1" ]]; then
  rm -f "${IMMICH_DATABASE_PATH}" "${IMMICH_DATABASE_PATH}-shm" "${IMMICH_DATABASE_PATH}-wal"
fi

exec ./target/debug/immich-server
