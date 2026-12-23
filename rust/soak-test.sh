#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")"

PORT="${SOAK_PORT:-2299}"
ASSETS="${SOAK_ASSET_COUNT:-200}"
CONCURRENCY="${SOAK_CONCURRENCY:-8}"
DURATION="${SOAK_DURATION:-3}"
CRASH_ASSETS="${SOAK_CRASH_ASSETS:-100}"
WORK_DIR="${SOAK_WORK_DIR:-$(mktemp -d "${TMPDIR:-/tmp}/immich-soak.XXXXXX")}"
ASSET_FILE="${SOAK_ASSET_FILE:-../e2e/test-assets/albums/nature/silver_fir.jpg}"
SERVER_PID=""

cleanup() {
  if [[ -n "${SERVER_PID}" ]] && kill -0 "${SERVER_PID}" 2>/dev/null; then
    kill "${SERVER_PID}" 2>/dev/null || true
    wait "${SERVER_PID}" 2>/dev/null || true
  fi
  if [[ "${KEEP_SOAK_WORK_DIR:-0}" != "1" ]]; then
    rm -rf "${WORK_DIR}"
  fi
}
trap cleanup EXIT INT TERM

echo "==> building binaries"
cargo build -p immich-server --bins -p immich-loadtest >/dev/null

mkdir -p "${WORK_DIR}/media"
export IMMICH_PORT="${PORT}"
export IMMICH_HOST=127.0.0.1
export IMMICH_DATABASE_PATH="${WORK_DIR}/immich.db"
export IMMICH_MEDIA_LOCATION="${WORK_DIR}/media"
export IMMICH_ENV=testing
export IMMICH_CONFIG_MACHINE_LEARNING_ENABLED=false
export IMMICH_GEODATA_DIR="$(pwd)/geodata"
BASE_URL="http://127.0.0.1:${PORT}/api"

start_server() {
  ./target/debug/immich-server > "${WORK_DIR}/server.log" 2>&1 &
  SERVER_PID=$!
  for _ in $(seq 1 60); do
    if curl -fsS -m 1 "${BASE_URL}/server/ping" >/dev/null 2>&1; then
      return 0
    fi
    sleep 0.25
  done
  echo "server failed to start:" >&2
  tail -50 "${WORK_DIR}/server.log" >&2
  return 1
}

stop_server() {
  if [[ -n "${SERVER_PID}" ]] && kill -0 "${SERVER_PID}" 2>/dev/null; then
    kill "${SERVER_PID}" 2>/dev/null || true
    wait "${SERVER_PID}" 2>/dev/null || true
  fi
  SERVER_PID=""
}

echo "==> phase 1: ${ASSETS} assets mixed workload (concurrency ${CONCURRENCY}, soak ${DURATION}s)"
start_server
./target/debug/immich-loadtest \
  --url "${BASE_URL}" \
  --assets "${ASSETS}" \
  --concurrency "${CONCURRENCY}" \
  --mode mixed \
  --duration "${DURATION}" \
  --read-ops 1 \
  --asset-file "${ASSET_FILE}" \
  --min-assets "${ASSETS}" | tee "${WORK_DIR}/mixed.json"

./target/debug/immich-loadtest \
  --url "${BASE_URL}" \
  --mode verify \
  --min-assets "${ASSETS}" | tee "${WORK_DIR}/verify-before-crash.json"

echo "==> phase 2: crash recovery (SIGKILL during upload/jobs)"
./target/debug/immich-loadtest \
  --url "${BASE_URL}" \
  --assets "${CRASH_ASSETS}" \
  --concurrency 4 \
  --mode upload \
  --asset-file "${ASSET_FILE}" > "${WORK_DIR}/crash-upload.log" 2>&1 &
LOAD_PID=$!
sleep 0.5
kill -9 "${SERVER_PID}" 2>/dev/null || true
wait "${SERVER_PID}" 2>/dev/null || true
SERVER_PID=""
wait "${LOAD_PID}" 2>/dev/null || true

echo "==> offline integrity check after SIGKILL"
./target/debug/immich-admin schema-check | tee "${WORK_DIR}/schema-check-offline.log"

echo "==> restarting server and verifying recovery"
start_server
sleep 0.5
./target/debug/immich-loadtest \
  --url "${BASE_URL}" \
  --mode verify \
  --min-assets "${ASSETS}" | tee "${WORK_DIR}/verify-after-crash.json"

./target/debug/immich-loadtest \
  --url "${BASE_URL}" \
  --assets 10 \
  --concurrency 2 \
  --mode upload \
  --asset-file "${ASSET_FILE}" \
  --min-assets "$((ASSETS + 10))" | tee "${WORK_DIR}/post-crash-upload.json"

echo "==> final integrity check"
./target/debug/immich-admin schema-check | tee "${WORK_DIR}/schema-check-online.log"
stop_server
./target/debug/immich-admin schema-check | tee "${WORK_DIR}/schema-check-final.log"

echo "==> soak test passed (work dir: ${WORK_DIR})"
