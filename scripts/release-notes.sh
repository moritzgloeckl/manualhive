#!/usr/bin/env bash
# Prints the release notes of a version: its CHANGELOG.md section and where
# to find the install guide. Usage: scripts/release-notes.sh 1.0.1
set -euo pipefail
version="${1:?usage: release-notes.sh VERSION}"
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
repo="https://github.com/moritzgloeckl/manualhive"

notes="$(awk -v head="## [$version]" '
  index($0, head) == 1 { on = 1; next }
  on && (/^## \[/ || /^\[[^]]*\]: /) { exit }
  on' "$root/CHANGELOG.md")"
if [[ -z "${notes//[[:space:]]/}" ]]; then
  echo "release-notes: CHANGELOG.md has no section for $version" >&2
  exit 1
fi

# GitHub shows every line break of release notes: join wrapped lines.
printf '%s\n' "$notes" | sed '/./,$!d' | awk '
  /^[[:space:]]*$/ || /^#/ || /^ *[-*] / { if (line != "") print line; line = "" }
  /^[[:space:]]*$/ || /^#/ { print; next }
  { text = $0; if (line != "") { sub(/^ +/, "", text); line = line " " text } else line = text }
  END { if (line != "") print line }'
cat <<EOF

### Install or update

Follow the [install guide]($repo/blob/v$version/docs/guide/install.md) for Docker, Home Assistant, Raspberry Pi and other systems. Take a backup before you update.
EOF
