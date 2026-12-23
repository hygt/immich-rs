#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"

PREFIX="${PREFIX:-/usr/local}"
SERVICE_USER="${SERVICE_USER:-immich}"
ENABLE_SERVICE="${ENABLE_SERVICE:-0}"
INSTALL_SYSTEMD="1"
BUILD_WEB="1"
DEBUG_INSTALL="0"
GIT_URL="${IMMICH_GIT_URL:-}"
GIT_REF="${IMMICH_GIT_REF:-feature/rust}"
SYSTEMCTL="systemctl"
SUDO=""
if [[ "${EUID}" -ne 0 ]]; then
  SUDO="sudo"
fi

usage() {
  cat <<'EOF'
Usage: ./rust/install-native.sh [options]

Options:
  --prefix <dir>         Install binaries under <dir>/bin (default: /usr/local)
  --user <name>          System service user (default: immich)
  --enable               Enable and start/restart immich-server.service
  --no-systemd           Install binaries and unit files without touching /etc/systemd
  --skip-web-build       Reuse an existing web/build directory
  --git-url <url>        Use cargo install --git <url> instead of the local checkout
  --git-ref <ref>        Branch, tag, or commit for --git-url (default: feature/rust)
  --debug                Use cargo install --debug
  -h, --help             Show this help
EOF
}

GIT_TAG=""
GIT_REV=""
while [[ $# -gt 0 ]]; do
  case "$1" in
    --prefix)
      PREFIX="$2"
      shift 2
      ;;
    --user)
      SERVICE_USER="$2"
      shift 2
      ;;
    --enable)
      ENABLE_SERVICE="1"
      shift
      ;;
    --no-systemd)
      INSTALL_SYSTEMD="0"
      shift
      ;;
    --skip-web-build)
      BUILD_WEB="0"
      shift
      ;;
    --git-url)
      GIT_URL="$2"
      shift 2
      ;;
    --git-ref)
      GIT_REF="$2"
      shift 2
      ;;
    --debug)
      DEBUG_INSTALL="1"
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "Unknown option: $1" >&2
      usage >&2
      exit 1
      ;;
  esac
done

if [[ -n "${GIT_URL}" && "${GIT_REF}" =~ ^[0-9a-f]{7,40}$ ]]; then
  GIT_REV="${GIT_REF}"
elif [[ -n "${GIT_URL}" && "${GIT_REF}" == v* ]]; then
  GIT_TAG="${GIT_REF}"
fi

if [[ "${BUILD_WEB}" == "1" ]]; then
  if ! command -v pnpm >/dev/null 2>&1; then
    echo "pnpm is required to build web assets; install Node/pnpm or pass --skip-web-build with an existing web/build" >&2
    exit 1
  fi
  (
    cd "${REPO_ROOT}"
    pnpm install --frozen-lockfile
    pnpm --filter @immich/sdk build
    pnpm --filter immich-web build
  )
fi

if [[ ! -f "${REPO_ROOT}/web/build/index.html" ]]; then
  echo "Missing ${REPO_ROOT}/web/build/index.html; run without --skip-web-build" >&2
  exit 1
fi

if [[ ! -f "${SCRIPT_DIR}/geodata/cities500.txt" ]]; then
  "${SCRIPT_DIR}/fetch-geodata.sh"
fi

STAGE="$(mktemp -d "${TMPDIR:-/tmp}/immich-native-install.XXXXXX")"
cleanup() {
  rm -rf "${STAGE}"
}
trap cleanup EXIT

export IMMICH_EMBED_WEB_DIR="${REPO_ROOT}/web/build"
export IMMICH_EMBED_GEODATA_DIR="${SCRIPT_DIR}/geodata"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-${SCRIPT_DIR}/target}"

CARGO_ARGS=(install --locked --root "${STAGE}")
if [[ "${DEBUG_INSTALL}" == "1" ]]; then
  CARGO_ARGS+=(--debug)
fi
if [[ -n "${GIT_URL}" ]]; then
  CARGO_ARGS+=(--git "${GIT_URL}")
  if [[ -n "${GIT_TAG}" ]]; then
    CARGO_ARGS+=(--tag "${GIT_TAG}")
  elif [[ -n "${GIT_REV}" ]]; then
    CARGO_ARGS+=(--rev "${GIT_REV}")
  elif [[ -n "${GIT_REF}" ]]; then
    CARGO_ARGS+=(--branch "${GIT_REF}")
  fi
fi

for package in immich-server immich-ml immich-migrate-pg; do
  if [[ -n "${GIT_URL}" ]]; then
    cargo "${CARGO_ARGS[@]}" "${package}"
  else
    cargo "${CARGO_ARGS[@]}" --path "${SCRIPT_DIR}/crates/${package}"
  fi
done

if [[ ! -x "${STAGE}/bin/immich-server" || ! -x "${STAGE}/bin/immich-ml" || ! -x "${STAGE}/bin/immich-admin" || ! -x "${STAGE}/bin/immich-migrate-pg" ]]; then
  echo "cargo install did not produce all expected binaries" >&2
  exit 1
fi

if [[ "${PREFIX}" = "/usr" || "${PREFIX}" = "/usr/local" ]]; then
  ${SUDO} install -d -m 0755 "${PREFIX}/bin"
  ${SUDO} install -m 0755 \
    "${STAGE}/bin/immich-server" \
    "${STAGE}/bin/immich-admin" \
    "${STAGE}/bin/immich-ml" \
    "${STAGE}/bin/immich-migrate-pg" \
    "${PREFIX}/bin/"
else
  mkdir -p "${PREFIX}/bin"
  install -m 0755 \
    "${STAGE}/bin/immich-server" \
    "${STAGE}/bin/immich-admin" \
    "${STAGE}/bin/immich-ml" \
    "${STAGE}/bin/immich-migrate-pg" \
    "${PREFIX}/bin/"
fi

if [[ "${INSTALL_SYSTEMD}" == "0" ]]; then
  echo "Installed binaries to ${PREFIX}/bin (systemd setup skipped)"
  exit 0
fi

if [[ "${EUID}" -ne 0 ]] && ! command -v sudo >/dev/null 2>&1; then
  echo "Root privileges or sudo are required to install systemd units" >&2
  exit 1
fi

if ! id -u "${SERVICE_USER}" >/dev/null 2>&1; then
  NOLOGIN="$(command -v nologin || echo /usr/sbin/nologin)"
  ${SUDO} useradd --system --home-dir /var/lib/immich --no-create-home --shell "${NOLOGIN}" "${SERVICE_USER}"
fi
for group in render video; do
  if getent group "${group}" >/dev/null 2>&1; then
    ${SUDO} usermod -aG "${group}" "${SERVICE_USER}" || true
  fi
done
${SUDO} install -d -m 0755 -o "${SERVICE_USER}" -g "${SERVICE_USER}" /var/lib/immich /var/cache/immich
${SUDO} install -d -m 0755 /etc/immich
if [[ ! -f /etc/immich/immich.env ]]; then
  ${SUDO} install -m 0644 "${SCRIPT_DIR}/systemd/immich.env.example" /etc/immich/immich.env
fi
${SUDO} install -m 0644 \
  "${SCRIPT_DIR}/systemd/immich-server.service" \
  "${SCRIPT_DIR}/systemd/immich-ml.service" \
  /etc/systemd/system/

if ! command -v "${SYSTEMCTL}" >/dev/null 2>&1; then
  echo "systemctl not found; unit files installed under /etc/systemd/system" >&2
  exit 0
fi

${SUDO} "${SYSTEMCTL}" daemon-reload
if "${SYSTEMCTL}" is-active --quiet immich-server.service; then
  ${SUDO} "${SYSTEMCTL}" restart immich-server.service
elif [[ "${ENABLE_SERVICE}" == "1" ]]; then
  ${SUDO} "${SYSTEMCTL}" enable --now immich-server.service
fi
if [[ "${ENABLE_SERVICE}" == "1" ]]; then
  echo "immich-server.service enabled. Edit /etc/immich/immich.env and restart with: sudo systemctl restart immich-server"
else
  echo "Unit files installed. Enable with: sudo systemctl enable --now immich-server"
fi
