#!/usr/bin/env bash
# Lays out a stand-alone Home Assistant App (add-on) repository for Manual
# Hive in <out>, ready to be pushed as the root of its own Git repository
# (or an orphan branch): Home Assistant only reads repository.yaml at the
# root of an app repository, so deploy/home-assistant/ in this repository
# cannot be added as-is.
#
#   scripts/ha-addon-repo.sh <owner> <out> [<version>]
#
#   <owner>    GitHub account publishing the images (ghcr.io/<owner>/...)
#   <out>      output folder (created; must be empty or missing)
#   <version>  app version (default: the version in Cargo.toml); the release
#              workflow publishes ghcr.io/<owner>/{amd64,aarch64}-manualhive-ha
#              with this tag
#
# The result:
#   <out>/repository.yaml       (url: https://github.com/<owner>/manualhive-ha)
#   <out>/README.md
#   <out>/manualhive/config.yaml (with image: ghcr.io/<owner>/{arch}-manualhive-ha
#                                 and the version, so the Supervisor pulls the
#                                 published image instead of building, and
#                                 url: https://github.com/<owner>/manualhive)
#   <out>/manualhive/...         DOCS.md, icon, logo, translations, run.sh,
#                                 Dockerfile (kept for reference/local builds)
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
OWNER="${1:-}"
OUT="${2:-}"
VERSION="${3:-$(sed -n 's/^version = "\(.*\)"$/\1/p' "$ROOT/Cargo.toml" | head -n1)}"

if [[ -z "$OWNER" || -z "$OUT" ]]; then
    sed -n '2,/^set -euo/{/^set -euo/d;s/^# \{0,1\}//;p}' "$0" >&2
    exit 2
fi
[[ "$OWNER" =~ ^[A-Za-z0-9]([A-Za-z0-9-]{0,38})$ ]] || { echo "ha-addon-repo: invalid GitHub owner \"$OWNER\"" >&2; exit 2; }
[[ "$VERSION" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo "ha-addon-repo: version must be x.y.z (got \"$VERSION\")" >&2; exit 2; }
if [[ -e "$OUT" && -n "$(ls -A -- "$OUT")" ]]; then
    echo "ha-addon-repo: $OUT is not empty" >&2
    exit 2
fi
OWNER_LC="$(printf '%s' "$OWNER" | tr '[:upper:]' '[:lower:]')"

mkdir -p "$OUT"
cp -R "$ROOT/deploy/home-assistant/." "$OUT/"

# repository.yaml: this repository's URL.
sed -i "s|^url: .*|url: https://github.com/$OWNER/manualhive-ha|" "$OUT/repository.yaml"

# config.yaml: the published image (one per architecture) and its version.
config="$OUT/manualhive/config.yaml"
sed -i "s|^version: .*|version: \"$VERSION\"|" "$config"
sed -i "s|^url: .*|url: https://github.com/$OWNER/manualhive|" "$config"
grep -q '^image:' "$config" && sed -i '/^image:/d' "$config"
sed -i "/^version: /a image: ghcr.io/$OWNER_LC/{arch}-manualhive-ha" "$config"

cat >"$OUT/README.md" <<EOF
# Manual Hive — Home Assistant App repository

Add this repository in Home Assistant under **Settings → Apps → App store →
⋮ → Repositories**:

    https://github.com/$OWNER/manualhive-ha

then install *Manual Hive*. The app pulls the published image
\`ghcr.io/$OWNER_LC/{arch}-manualhive-ha:$VERSION\` (amd64, aarch64). See
[manualhive/DOCS.md](manualhive/DOCS.md).

Generated from the main repository with \`scripts/ha-addon-repo.sh\`; do not
edit by hand.
EOF

echo "ha-addon-repo: app repository for $OWNER (version $VERSION) in $OUT"
