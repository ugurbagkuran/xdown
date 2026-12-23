#!/usr/bin/env bash
set -euo pipefail

REPO="${XDOWN_REPO:-ugurbagkuran/xdown}"
TAG="${XDOWN_RELEASE_TAG:-server-latest}"
INSTALL_DIR="${XDOWN_DIR:-/opt/xdown}"
SERVICE_NAME="${XDOWN_SERVICE:-xdown}"
BASE_URL="${XDOWN_BASE_URL:-https://github.com/${REPO}/releases/download/${TAG}}"

LOCK_FILE="${XDOWN_LOCK_FILE:-$([ "$(id -u)" -eq 0 ] && echo /run/xdown-auto-update.lock || echo "/tmp/xdown-auto-update-$(id -u).lock")}"
exec 9>"$LOCK_FILE"
flock -n 9 || exit 0

if ! REMOTE_VER="$(curl -fsSL --max-time 15 -H "Cache-Control: no-cache" "${BASE_URL}/version.txt" | tr -d '[:space:]')"; then
  exit 0
fi
if [ -z "$REMOTE_VER" ]; then
  exit 0
fi

LOCAL_VER=""
if [ -f "${INSTALL_DIR}/.version" ]; then
  LOCAL_VER="$(tr -d '[:space:]' < "${INSTALL_DIR}/.version")"
fi

if [ "$REMOTE_VER" = "$LOCAL_VER" ]; then
  exit 0
fi

echo "[xdown-updater] Updating ${LOCAL_VER:-none} -> ${REMOTE_VER}"

TMP_DIR="$(mktemp -d)"
trap 'rm -rf "$TMP_DIR"' EXIT

curl -fsSL --max-time 120 -H "Cache-Control: no-cache" -o "${TMP_DIR}/xdown-linux-amd64.tar.gz" "${BASE_URL}/xdown-linux-amd64.tar.gz"
curl -fsSL --max-time 30 -H "Cache-Control: no-cache" -o "${TMP_DIR}/xdown-linux-amd64.tar.gz.sha256" "${BASE_URL}/xdown-linux-amd64.tar.gz.sha256"

(cd "$TMP_DIR" && sha256sum -c xdown-linux-amd64.tar.gz.sha256)

mkdir -p "${TMP_DIR}/pkg"
tar -xzf "${TMP_DIR}/xdown-linux-amd64.tar.gz" -C "${TMP_DIR}/pkg"

if [ ! -f "${TMP_DIR}/pkg/xdown-server" ]; then
  echo "[xdown-updater] Missing xdown-server in archive" >&2
  exit 1
fi

mkdir -p "$INSTALL_DIR"
OWNER="$(stat -c '%u:%g' "$INSTALL_DIR")"

install -m 755 "${TMP_DIR}/pkg/xdown-server" "${INSTALL_DIR}/xdown-server.new"
mv -f "${INSTALL_DIR}/xdown-server.new" "${INSTALL_DIR}/xdown-server"

for f in index.html app.js style.css download.svg manifest.json; do
  if [ -f "${TMP_DIR}/pkg/${f}" ]; then
    cp -f "${TMP_DIR}/pkg/${f}" "${INSTALL_DIR}/${f}.new"
    chmod a+r "${INSTALL_DIR}/${f}.new"
    mv -f "${INSTALL_DIR}/${f}.new" "${INSTALL_DIR}/${f}"
  fi
done

if [ -d "${TMP_DIR}/pkg/js" ]; then
  rm -rf "${INSTALL_DIR}/js.new"
  cp -a "${TMP_DIR}/pkg/js" "${INSTALL_DIR}/js.new"
  chmod -R a+rX "${INSTALL_DIR}/js.new"
  rm -rf "${INSTALL_DIR}/js"
  mv "${INSTALL_DIR}/js.new" "${INSTALL_DIR}/js"
fi

if [ "$(id -u)" -eq 0 ]; then
  chown "$OWNER" "${INSTALL_DIR}/xdown-server"
  for f in index.html app.js style.css download.svg manifest.json; do
    [ -f "${INSTALL_DIR}/${f}" ] && chown "$OWNER" "${INSTALL_DIR}/${f}"
  done
  [ -d "${INSTALL_DIR}/js" ] && chown -R "$OWNER" "${INSTALL_DIR}/js"
fi

if command -v systemctl >/dev/null 2>&1 && systemctl list-unit-files "${SERVICE_NAME}.service" --no-legend 2>/dev/null | grep -q "^${SERVICE_NAME}\.service"; then
  systemctl restart "${SERVICE_NAME}"
  echo "[xdown-updater] Restarted ${SERVICE_NAME}.service"
fi

printf '%s\n' "$REMOTE_VER" > "${INSTALL_DIR}/.version.new"
chmod a+r "${INSTALL_DIR}/.version.new"
[ "$(id -u)" -eq 0 ] && chown "$OWNER" "${INSTALL_DIR}/.version.new"
mv -f "${INSTALL_DIR}/.version.new" "${INSTALL_DIR}/.version"

echo "[xdown-updater] Updated to ${REMOTE_VER}"
