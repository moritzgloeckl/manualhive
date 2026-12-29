#!/usr/bin/env bash
# Sets up native dependencies for development and CI:
#   - downloads PDFium (bblanchon/pdfium-binaries, BSD-3/Apache-2.0) into .deps/pdfium/
#   - checks that the tesseract CLI is installed (OCR)
#
# Environment:
#   PDFIUM_VERSION   chromium build number to download (default: pinned below)
#   PDFIUM_SHA256    expected sha256 of the archive (required to verify a non-default version)
#   PDFIUM_FORCE=1   re-download even if the library is present
#   REQUIRE_TESSERACT=1  fail (instead of warn) when tesseract is missing
#   PDFIUM_PLATFORM  linux-x64 or linux-arm64 (default: this machine's)
#   PDFIUM_DEST      install folder (default: .deps/pdfium)
#   PDFIUM_ONLY=1    skip the tesseract check (release tarballs)
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
DEST="${PDFIUM_DEST:-$ROOT/.deps/pdfium}"
DEFAULT_VERSION="8193"
PDFIUM_VERSION="${PDFIUM_VERSION:-$DEFAULT_VERSION}"

if [[ -z "${PDFIUM_PLATFORM:-}" ]]; then
  case "$(uname -s)-$(uname -m)" in
    Linux-x86_64)  PDFIUM_PLATFORM="linux-x64" ;;
    Linux-aarch64|Linux-arm64) PDFIUM_PLATFORM="linux-arm64" ;;
    *) echo "dev-setup: unsupported platform $(uname -s)-$(uname -m) (supported: Linux x86_64/aarch64)" >&2; exit 1 ;;
  esac
fi
case "$PDFIUM_PLATFORM" in
  linux-x64)   PLATFORM="linux-x64";   PINNED_SHA="36c4e0662cd8189e43a67632dc39ed895ff80d68d51213058f17cc2d186845d3" ;;
  linux-arm64) PLATFORM="linux-arm64"; PINNED_SHA="b1277515589da87eff56325f56cbd2cf1c7e5a0cf9ab5ef82af46f3690d36792" ;;
  *) echo "dev-setup: unsupported PDFIUM_PLATFORM $PDFIUM_PLATFORM (linux-x64 or linux-arm64)" >&2; exit 1 ;;
esac

if [[ "$PDFIUM_VERSION" == "$DEFAULT_VERSION" ]]; then
  EXPECTED_SHA="${PDFIUM_SHA256:-$PINNED_SHA}"
else
  EXPECTED_SHA="${PDFIUM_SHA256:-}"
fi

LIB="$DEST/lib/libpdfium.so"
STAMP="$DEST/.version"

if [[ -f "$LIB" && "${PDFIUM_FORCE:-0}" != "1" && "$(cat "$STAMP" 2>/dev/null)" == "$PDFIUM_VERSION-$PLATFORM" ]]; then
  echo "dev-setup: PDFium $PDFIUM_VERSION ($PLATFORM) already present at $LIB"
else
  URL="https://github.com/bblanchon/pdfium-binaries/releases/download/chromium/$PDFIUM_VERSION/pdfium-$PLATFORM.tgz"
  TMP="$(mktemp -d)"
  trap 'rm -rf "$TMP"' EXIT
  echo "dev-setup: downloading $URL"
  curl -fsSL --retry 3 -o "$TMP/pdfium.tgz" "$URL"
  if [[ -n "$EXPECTED_SHA" ]]; then
    echo "$EXPECTED_SHA  $TMP/pdfium.tgz" | sha256sum -c --quiet - \
      || { echo "dev-setup: checksum mismatch for $URL" >&2; exit 1; }
  else
    echo "dev-setup: warning: no PDFIUM_SHA256 given for version $PDFIUM_VERSION; checksum not verified" >&2
  fi
  mkdir -p "$TMP/x"
  tar -xzf "$TMP/pdfium.tgz" -C "$TMP/x"
  [[ -f "$TMP/x/lib/libpdfium.so" ]] || { echo "dev-setup: archive has no lib/libpdfium.so" >&2; exit 1; }
  rm -rf "$DEST"
  mkdir -p "$DEST"
  cp -R "$TMP/x/lib" "$TMP/x/LICENSE" "$TMP/x/VERSION" "$DEST/"
  [[ -d "$TMP/x/licenses" ]] && cp -R "$TMP/x/licenses" "$DEST/"
  echo "$PDFIUM_VERSION-$PLATFORM" > "$STAMP"
  echo "dev-setup: installed PDFium $PDFIUM_VERSION ($PLATFORM) at $LIB"
fi

if [[ "${PDFIUM_ONLY:-0}" == "1" ]]; then
  exit 0
fi

if command -v tesseract >/dev/null 2>&1; then
  echo "dev-setup: $(tesseract --version 2>&1 | head -n1) at $(command -v tesseract)"
  echo "dev-setup: tesseract languages: $(tesseract --list-langs 2>/dev/null | tail -n +2 | tr '\n' ' ')"
else
  msg="dev-setup: tesseract not found (install e.g. 'apt-get install tesseract-ocr tesseract-ocr-deu tesseract-ocr-fra'); OCR tests will be skipped"
  if [[ "${REQUIRE_TESSERACT:-0}" == "1" ]]; then
    echo "$msg" >&2
    exit 1
  fi
  echo "$msg" >&2
fi
