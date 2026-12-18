#!/usr/bin/env bash
# Builds the ESP32-S3 release firmware, exports an OTA-ready `handheld.bin`
# image, verifies it fits in the 2.94 MB A/B OTA slot, and publishes a GitHub
# Release (via `GITHUB_TOKEN` + curl REST API, or `gh` CLI if installed).
#
# Usage:
#   ./tools/release.sh                 # build + export target/release-ota/handheld.bin
#   GITHUB_TOKEN=ghp_... ./tools/release.sh v0.12
#   GITHUB_TOKEN=ghp_... ./tools/release.sh v0.12 jrm224/eink-handheld
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
OUT_DIR="$ROOT/target/release-ota"
BIN="$OUT_DIR/handheld.bin"
MAX_BYTES=$((0x2F0000))
DEFAULT_REPO="jrm224/eink-handheld"

if [[ -f "$HOME/export-esp.sh" ]]; then
  # shellcheck disable=SC1091
  source "$HOME/export-esp.sh"
fi

echo "==> Building ESP32-S3 release firmware..."
(cd "$ROOT/crates/firmware" && RUSTFLAGS="--cfg espidf_time64 --remap-path-prefix=$HOME=/build --remap-path-prefix=$ROOT=/src" cargo build --release)

mkdir -p "$OUT_DIR"
echo "==> Exporting OTA .bin image..."
espflash save-image --chip esp32s3 --flash-size 8mb \
  "$ROOT/target/xtensa-esp32s3-espidf/release/handheld" "$BIN"

SIZE=$(stat -c%s "$BIN")
SHA=$(sha256sum "$BIN" | awk '{print $1}')
COMMIT=$(git -C "$ROOT" rev-parse --short=7 HEAD 2>/dev/null || true)
PCT=$(awk "BEGIN { printf \"%.1f\", ($SIZE * 100.0) / $MAX_BYTES }")

echo "    Image:  $BIN"
echo "    Size:   $SIZE / $MAX_BYTES bytes ($PCT% of 2.94 MB OTA slot)"
echo "    SHA256: $SHA"
echo "    Commit: ${COMMIT:-unknown}"

if (( SIZE > MAX_BYTES )); then
  echo "ERROR: image exceeds OTA partition size ($MAX_BYTES bytes)!" >&2
  exit 1
fi

TAG="${1:-}"
REPO="${2:-$DEFAULT_REPO}"
if [[ -z "$TAG" ]]; then
  echo "==> Built locally. Pass a tag (e.g. ./tools/release.sh v0.1) to publish to $REPO."
  exit 0
fi

if command -v gh >/dev/null 2>&1; then
  echo "==> Publishing GitHub Release $TAG to $REPO via gh..."
  gh release create "$TAG" "$BIN" \
    --repo "$REPO" \
    --title "E-Ink Handheld $TAG" \
    --notes "Commit: $COMMIT | SHA-256: \`$SHA\` ($SIZE bytes)"
  echo "==> Published! Tap 'Sprawdź i wgraj aktualizację z GitHub' in the companion app."
  exit 0
fi

if [[ -z "${GITHUB_TOKEN:-}" && -f "$HOME/.git-credentials-eink" ]]; then
  GITHUB_TOKEN=$(python3 -c '
import os, urllib.parse
p = os.path.expanduser("~/.git-credentials-eink")
for line in open(p):
    u = urllib.parse.urlparse(line.strip())
    if u.hostname == "github.com" and u.password:
        print(urllib.parse.unquote(u.password))
        break
')
fi

if [[ -z "${GITHUB_TOKEN:-}" ]]; then
  echo "ERROR: Set GITHUB_TOKEN (with Contents: Write on $REPO) to publish via curl." >&2
  echo "       Or upload $BIN manually to https://github.com/$REPO/releases/new?tag=$TAG" >&2
  exit 1
fi

echo "==> Creating GitHub Release $TAG on $REPO via REST API..."
CREATE_RESP=$(curl -sS -X POST "https://api.github.com/repos/$REPO/releases" \
  -H "Authorization: Bearer $GITHUB_TOKEN" \
  -H "Accept: application/vnd.github+json" \
  -H "X-GitHub-Api-Version: 2022-11-28" \
  -d "{\"tag_name\":\"$TAG\",\"name\":\"E-Ink Handheld $TAG\",\"body\":\"Commit: $COMMIT | SHA-256: $SHA ($SIZE bytes)\"}")

UPLOAD_URL=$(python3 -c 'import sys, json; d = json.load(sys.stdin); print(d.get("upload_url", "").split("{")[0])' <<< "$CREATE_RESP")
if [[ -z "$UPLOAD_URL" ]]; then
  echo "ERROR: failed to create release: $CREATE_RESP" >&2
  exit 1
fi

echo "==> Uploading handheld.bin ($SIZE bytes)..."
UPLOAD_RESP=$(curl -sS -X POST "${UPLOAD_URL}?name=handheld.bin" \
  -H "Authorization: Bearer $GITHUB_TOKEN" \
  -H "Content-Type: application/octet-stream" \
  --data-binary "@$BIN")

DL_URL=$(python3 -c 'import sys, json; d = json.load(sys.stdin); print(d.get("browser_download_url", ""))' <<< "$UPLOAD_RESP")
if [[ -z "$DL_URL" ]]; then
  echo "ERROR: failed to upload asset: $UPLOAD_RESP" >&2
  exit 1
fi

echo "==> Published: $DL_URL"
echo "==> Tap 'Sprawdź i wgraj aktualizację z GitHub' in the companion app."
