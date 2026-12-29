#!/bin/bash
# Builds manualhive.zip, the release asset HACS installs (hacs.json:
# zip_release): the files of integrations/home-assistant/custom_components/
# manualhive at the zip's root, without caches, plus the Lovelace card
# (integrations/home-assistant/card/manualhive-card.js), which the
# integration serves, and the repository's LICENSE. Checks that the card's
# CARD_VERSION matches manifest.json and, with a version, that manifest.json
# says the same.
#
# Usage: scripts/ha-integration-zip.sh <out.zip> [version]
set -euo pipefail

out="${1:?usage: ha-integration-zip.sh <out.zip> [version]}"
version="${2:-}"
repo="$(cd "$(dirname "$0")/.." && pwd)"
src="$repo/integrations/home-assistant/custom_components/manualhive"

manifest_version="$(jq -r .version "$src/manifest.json")"
if [[ -n "$version" && "$manifest_version" != "$version" ]]; then
    echo "manifest.json has version $manifest_version, expected $version" >&2
    exit 1
fi
card="$repo/integrations/home-assistant/card/manualhive-card.js"
card_version="$(sed -n "s/^const CARD_VERSION = '\([^']*\)';$/\1/p" "$card")"
if [[ "$card_version" != "$manifest_version" ]]; then
    echo "manualhive-card.js has CARD_VERSION '$card_version', manifest.json $manifest_version" >&2
    exit 1
fi
if ! cmp -s "$src/manifest.json" "$repo/custom_components/manualhive/manifest.json"; then
    echo "custom_components/manualhive/manifest.json differs from the integration's" >&2
    exit 1
fi

case "$out" in
    /*) target="$out" ;;
    *) target="$PWD/$out" ;;
esac
rm -f "$target"
(cd "$src" && zip -q -r -X "$target" . -x '*__pycache__*' -x '*.pyc')
(cd "$repo/integrations/home-assistant/card" && zip -q -X "$target" manualhive-card.js)
(cd "$repo" && zip -q -X "$target" LICENSE)
echo "wrote $target"
