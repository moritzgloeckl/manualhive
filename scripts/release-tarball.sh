#!/usr/bin/env bash
# Builds the native release tarball for DietPi / Debian (see
# deploy/dietpi/install.sh):
#
#   dist/manualhive-<version>-linux-<arch>.tar.gz (+ .sha256)
#
# containing the release binary (web UI embedded), libpdfium.so for that
# architecture, install.sh, uninstall.sh, the systemd unit template and the
# licenses (Manual Hive, PDFium and its third-party code, pdf.js, a NOTICE
# listing the Rust crates in the binary and licenses/THIRD_PARTY_LICENSES with
# their full licence texts, scripts/third-party-licenses.sh).
#
# Usage: scripts/release-tarball.sh [--target <rust target triple>] [--out <dir>]
#
#   --target  build for another architecture: aarch64-unknown-linux-gnu or
#             x86_64-unknown-linux-gnu (default: this machine). Set CARGO to
#             a cross-building cargo, e.g. CARGO="cargo zigbuild" (the target
#             may then carry a glibc version: aarch64-unknown-linux-gnu.2.36)
#             or CARGO=cross.
#   --out     output folder (default: dist)
#
# glibc: the binary needs the glibc of the build machine or newer. For
# Debian bookworm (glibc 2.36) build on bookworm (the release workflow
# builds in a rust:bookworm container) or with cargo-zigbuild and a
# ".2.36" target.
#
# The web UI is built (npm ci && npm run build in web/) when web/build is
# missing. A binary for this machine is smoke-tested (/api/health and the
# embedded UI) before it is packed.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
TARGET=""
OUT="$ROOT/dist"
read -r -a CARGO_CMD <<<"${CARGO:-cargo}"

while (($#)); do
    case "$1" in
        --target) TARGET="${2:?--target needs a triple}"; shift ;;
        --out) OUT="${2:?--out needs a folder}"; shift ;;
        -h | --help) sed -n '2,/^set -euo/{/^set -euo/d;s/^# \{0,1\}//;p}' "$0"; exit 0 ;;
        *) echo "release-tarball: unknown option $1" >&2; exit 2 ;;
    esac
    shift
done

host_arch() {
    case "$(uname -m)" in
        x86_64) echo amd64 ;;
        aarch64 | arm64) echo arm64 ;;
        *) echo "release-tarball: unsupported machine $(uname -m)" >&2; exit 1 ;;
    esac
}

if [[ -z "$TARGET" ]]; then
    ARCH="$(host_arch)"
else
    case "${TARGET%%.*}" in
        x86_64-unknown-linux-gnu) ARCH=amd64 ;;
        aarch64-unknown-linux-gnu) ARCH=arm64 ;;
        *) echo "release-tarball: unsupported target $TARGET" >&2; exit 2 ;;
    esac
fi
case "$ARCH" in
    amd64) PDFIUM_PLATFORM=linux-x64 ;;
    arm64) PDFIUM_PLATFORM=linux-arm64 ;;
esac

VERSION="$(sed -n 's/^version = "\(.*\)"$/\1/p' "$ROOT/Cargo.toml" | head -n1)"
[[ -n "$VERSION" ]] || { echo "release-tarball: no version in Cargo.toml" >&2; exit 1; }
NAME="manualhive-$VERSION-linux-$ARCH"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
STAGE="$WORK/$NAME"

echo "release-tarball: building $NAME"

# --- web UI (embedded at compile time) ---------------------------------------
if [[ ! -f "$ROOT/web/build/index.html" ]]; then
    echo "release-tarball: building the web UI"
    (cd "$ROOT/web" && npm ci --no-audit --no-fund && npm run build)
fi

# --- binary ----------------------------------------------------------------
cargo_args=(build --release --locked --bin manualhive)
BIN_DIR="$ROOT/target/release"
if [[ -n "$TARGET" ]]; then
    cargo_args+=(--target "$TARGET")
    BIN_DIR="$ROOT/target/${TARGET%%.*}/release"
fi
(cd "$ROOT" && "${CARGO_CMD[@]}" "${cargo_args[@]}")

# --- PDFium for the target architecture --------------------------------------
PDFIUM_DIR="$WORK/pdfium"
PDFIUM_PLATFORM="$PDFIUM_PLATFORM" PDFIUM_DEST="$PDFIUM_DIR" PDFIUM_ONLY=1 \
    "$ROOT/scripts/dev-setup.sh"

# --- stage -----------------------------------------------------------------
mkdir -p "$STAGE/bin" "$STAGE/lib" "$STAGE/licenses/manualhive" "$STAGE/licenses/pdfium" "$STAGE/licenses/pdfjs"
install -m 0755 "$BIN_DIR/manualhive" "$STAGE/bin/manualhive"
STRIP="${STRIP:-strip}"
if [[ "$ARCH" == "$(host_arch)" ]] && command -v "$STRIP" >/dev/null 2>&1; then
    "$STRIP" "$STAGE/bin/manualhive"
fi
install -m 0644 "$PDFIUM_DIR/lib/libpdfium.so" "$STAGE/lib/libpdfium.so"
for f in install.sh uninstall.sh; do
    install -m 0755 "$ROOT/deploy/dietpi/$f" "$STAGE/$f"
done
install -m 0644 "$ROOT/deploy/dietpi/manualhive.service.in" "$STAGE/manualhive.service.in"
install -m 0644 "$ROOT/LICENSE" "$STAGE/LICENSE"
install -m 0644 "$ROOT/LICENSE" "$STAGE/licenses/manualhive/LICENSE"
install -m 0644 "$PDFIUM_DIR/LICENSE" "$STAGE/licenses/pdfium/LICENSE"
if [[ -d "$PDFIUM_DIR/licenses" ]]; then
    cp -R "$PDFIUM_DIR/licenses/." "$STAGE/licenses/pdfium/"
fi
PDFJS_LICENSE="$ROOT/web/node_modules/pdfjs-dist/LICENSE"
if [[ -f "$PDFJS_LICENSE" ]]; then
    install -m 0644 "$PDFJS_LICENSE" "$STAGE/licenses/pdfjs/LICENSE"
else
    echo "release-tarball: $PDFJS_LICENSE missing (run npm ci in web/)" >&2
    exit 1
fi
# Written by the web build from the packages in the bundle.
install -D -m 0644 "$ROOT/web/build/THIRD_PARTY_LICENSES.txt" "$STAGE/licenses/web/THIRD_PARTY_LICENSES.txt"
"$ROOT/scripts/third-party-licenses.sh" ${TARGET:+--target "$TARGET"} \
    --out "$STAGE/licenses/THIRD_PARTY_LICENSES"
echo "$VERSION" >"$STAGE/VERSION"
echo "$ARCH" >"$STAGE/ARCH"

tree_target=()
if [[ -n "$TARGET" ]]; then
    tree_target=(--target "${TARGET%%.*}")
fi
{
    echo "Manual Hive $VERSION ($ARCH)"
    echo "Copyright (c) Manual Hive contributors. MIT License: see LICENSE."
    echo
    echo "This package contains third-party software:"
    echo
    echo "- PDFium ($(tr '\n' ' ' <"$PDFIUM_DIR/VERSION" | sed 's/ *$//'), bblanchon/pdfium-binaries):"
    echo "  BSD-3-Clause and Apache-2.0, see licenses/pdfium/LICENSE; the code it"
    echo "  includes is listed with its licenses in licenses/pdfium/."
    echo "- pdf.js (embedded in the web UI): Apache-2.0, see licenses/pdfjs/LICENSE."
    echo "- The web UI bundles Svelte and SvelteKit (MIT) and other npm packages;"
    echo "  licence texts in licenses/web/THIRD_PARTY_LICENSES.txt."
    echo "- Rust crates compiled into bin/manualhive (name, version, license; full"
    echo "  licence texts in licenses/THIRD_PARTY_LICENSES):"
    echo
    (cd "$ROOT" && cargo tree --color never --locked -e normal -p manualhive-server "${tree_target[@]}" \
        --prefix none --format '{p} {l}') |
        sed -e 's/ (\*)$//' -e 's/ (proc-macro)//' -e 's| ([^)]*/[^)]*)||' |
        grep -v '^manualhive' | sort -u | sed 's/^/  /'
    echo
    echo "tesseract (OCR) is not included: install.sh installs it from Debian"
    echo "(Apache-2.0)."
} >"$STAGE/NOTICE"

cat >"$STAGE/README.md" <<EOF
# Manual Hive $VERSION for DietPi / Debian ($ARCH)

    sudo ./install.sh            # install or upgrade (keeps data and settings)
    sudo ./install.sh --help     # options: OCR languages, data/watch folder, port
    sudo /opt/manualhive/uninstall.sh [--purge]

Needs Debian bookworm or trixie (DietPi, Raspberry Pi OS 64-bit) on $ARCH.
Settings: /etc/manualhive/manualhive.env. Logs: journalctl -u manualhive.
EOF

# --- smoke test (this machine's architecture only) ------------------------------
if [[ "$ARCH" == "$(host_arch)" ]] && command -v curl >/dev/null 2>&1; then
    SMOKE="$WORK/smoke"
    mkdir -p "$SMOKE"
    MANUALHIVE_DATA="$SMOKE/data" MANUALHIVE_PORT=0 MANUALHIVE_BIND=127.0.0.1 \
        MANUALHIVE_PDFIUM="$STAGE/lib/libpdfium.so" RUST_LOG=warn \
        "$STAGE/bin/manualhive" serve >"$SMOKE/out" 2>"$SMOKE/err" &
    pid=$!
    addr=""
    for _ in $(seq 1 100); do
        addr="$(sed -n 's/^manualhive listening on //p' "$SMOKE/out")"
        [[ -n "$addr" ]] && break
        sleep 0.1
    done
    ok=1
    if [[ -z "$addr" ]] || ! curl -fsS "http://$addr/api/health" | grep -q '"status":"ok"' ||
        ! curl -fsS "http://$addr/" | grep -qi '<html'; then
        ok=0
    fi
    kill "$pid" 2>/dev/null || true
    wait "$pid" 2>/dev/null || true
    if ((ok == 0)); then
        echo "release-tarball: smoke test failed" >&2
        cat "$SMOKE/err" >&2
        exit 1
    fi
    echo "release-tarball: smoke test passed (health and embedded web UI)"
fi

mkdir -p "$OUT"
tar -C "$WORK" --owner=0 --group=0 --numeric-owner -czf "$OUT/$NAME.tar.gz" "$NAME"
(cd "$OUT" && sha256sum "$NAME.tar.gz" >"$NAME.tar.gz.sha256")
echo "release-tarball: $OUT/$NAME.tar.gz ($(du -h "$OUT/$NAME.tar.gz" | cut -f1))"
