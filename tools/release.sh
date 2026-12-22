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
APK="$OUT_DIR/eink-companion.apk"
MAX_BYTES=$((0x2F0000))
DEFAULT_REPO="jrm224/eink-handheld"
TAG="${1:-}"
REPO="${2:-$DEFAULT_REPO}"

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

# Compute monotonic Android versionCode from tag (v0.9 -> 9, v1.2 -> 1002, v1.2.3 -> 100203).
VNAME="${TAG:-0.1-dev}"
VCODE=$(python3 -c '
import re, sys
s = sys.argv[1].lstrip("vV").split("-")[0]
nums = [int(x) for x in re.findall(r"\d+", s)]
if len(nums) >= 3: print(nums[0]*10000 + nums[1]*100 + nums[2])
elif len(nums) == 2: print(nums[0]*1000 + nums[1])
elif len(nums) == 1: print(nums[0])
else: print(1)
' "$VNAME")

echo "==> Building Android companion release APK ($VNAME / versionCode=$VCODE)..."
GRADLE_CMD="$ROOT/companion/gradlew"
GRADLE_ARGS=("-p" "$ROOT/companion" "assembleRelease" "-PversionName=$VNAME" "-PversionCode=$VCODE")
if [[ -x "$HOME/personal/android/gradle-9.8.1/bin/gradle" ]]; then
  GRADLE_CMD="$HOME/personal/android/gradle-9.8.1/bin/gradle"
  export GRADLE_USER_HOME="$HOME/personal/android/gradle-home"
  GRADLE_ARGS+=("--offline")
fi
"$GRADLE_CMD" "${GRADLE_ARGS[@]}"

BUILT_APK="$ROOT/companion/app/build/outputs/apk/release/app-release.apk"
if [[ ! -f "$BUILT_APK" ]]; then
  echo "ERROR: release APK not found at $BUILT_APK" >&2
  exit 1
fi
cp -f "$BUILT_APK" "$APK"
APK_SIZE=$(stat -c%s "$APK")
APK_SHA=$(sha256sum "$APK" | awk '{print $1}')
echo "    APK:    $APK ($APK_SIZE bytes)"
echo "    SHA256: $APK_SHA"

if [[ -z "$TAG" ]]; then
  echo "==> Built locally. Pass a tag (e.g. ./tools/release.sh v0.9) to publish to $REPO."
  exit 0
fi

if command -v gh >/dev/null 2>&1; then
  echo "==> Publishing GitHub Release $TAG to $REPO via gh..."
  gh release create "$TAG" "$BIN" "$APK" \
    --repo "$REPO" \
    --title "E-Ink Handheld $TAG" \
    --notes "Commit: $COMMIT | FW SHA-256: \`$SHA\` ($SIZE bytes) | APK SHA-256: \`$APK_SHA\` ($APK_SIZE bytes)"
  echo "==> Published! Direct APK install: https://github.com/$REPO/releases/latest/download/eink-companion.apk"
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
  -d "{\"tag_name\":\"$TAG\",\"name\":\"E-Ink Handheld $TAG\",\"body\":\"Commit: $COMMIT | FW SHA-256: $SHA ($SIZE bytes) | APK SHA-256: $APK_SHA ($APK_SIZE bytes)\"}")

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
  echo "ERROR: failed to upload handheld.bin: $UPLOAD_RESP" >&2
  exit 1
fi

echo "==> Uploading eink-companion.apk ($APK_SIZE bytes)..."
APK_RESP=$(curl -sS -X POST "${UPLOAD_URL}?name=eink-companion.apk" \
  -H "Authorization: Bearer $GITHUB_TOKEN" \
  -H "Content-Type: application/vnd.android.package-archive" \
  --data-binary "@$APK")

APK_URL=$(python3 -c 'import sys, json; d = json.load(sys.stdin); print(d.get("browser_download_url", ""))' <<< "$APK_RESP")
if [[ -z "$APK_URL" ]]; then
  echo "ERROR: failed to upload eink-companion.apk: $APK_RESP" >&2
  exit 1
fi

echo "==> Published FW:  $DL_URL"
echo "==> Published APK: $APK_URL"
echo "==> Direct install URL for any Android phone: https://github.com/$REPO/releases/latest/download/eink-companion.apk"
