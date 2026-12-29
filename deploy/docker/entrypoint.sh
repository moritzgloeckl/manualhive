#!/bin/bash
# Manual Hive image entrypoint.
#
# - Started as root (the image default, and Unraid's way): the server runs
#   as PUID:PGID (default 1000:1000, the image's manualhive user; Unraid
#   uses 99:100). /data is handed to that user only when needed: when /data
#   itself is not owned by PUID:PGID (first start, or the IDs changed), its
#   contents are re-owned without following symlinks or leaving the /data
#   file system; otherwise nothing is touched. Then UMASK is applied and
#   privileges are dropped (setpriv, else su-exec). The server never runs
#   as root: PUID or PGID 0 is refused.
# - Started as any other user (`docker run --user 1234:1234`, Kubernetes,
#   rootless Podman): runs the server directly; /data must be writable for
#   that user.
#
# Only /data is ever re-owned, never a watch folder or other mounts.
#
# Environment: PUID, PGID (numeric IDs), UMASK (octal, e.g. 022 or 0002).
set -euo pipefail

# Tests run the script against a temporary tree: every container path is
# below this prefix (empty in the image).
ROOT="${MANUALHIVE_ENTRYPOINT_ROOT:-}"
DATA=/data
BIN="$ROOT/usr/local/bin/manualhive"

fail() {
    echo "manualhive entrypoint: $*" >&2
    exit 1
}

# A user or group ID: decimal digits, 1..4294967294 (0 is root, 2^32-1 is
# "no ID"). Prints the normalised number.
numeric_id() {
    local name=$1 value=$2
    [[ "$value" =~ ^[0-9]{1,10}$ ]] || fail "$name must be a number (got \"$value\")"
    value=$((10#$value))
    ((value != 0)) || fail "$name 0 (root) is not allowed; the server never runs as root"
    ((value <= 4294967294)) || fail "$name $value is out of range"
    printf '%s' "$value"
}

if [[ -n "${UMASK:-}" ]]; then
    [[ "$UMASK" =~ ^0?[0-7]{3}$ ]] || fail "UMASK must be octal like 022 or 0002 (got \"$UMASK\")"
    umask "$UMASK"
fi

# The server's arguments (default: serve).
if (($# == 0)); then
    set -- serve
fi

if [[ "$(id -u)" != 0 ]]; then
    if [[ -n "${PUID:-}${PGID:-}" ]]; then
        echo "manualhive entrypoint: running as $(id -u):$(id -g); PUID/PGID only apply when the container starts as root" >&2
    fi
    if [[ "${MANUALHIVE_DATA:-$DATA}" == "$DATA" && ! -w "$ROOT$DATA" ]]; then
        echo "manualhive entrypoint: warning: $DATA is not writable for user $(id -u); mount a folder this user owns" >&2
    fi
    exec "$BIN" "$@"
fi

PUID="$(numeric_id PUID "${PUID:-1000}")"
PGID="$(numeric_id PGID "${PGID:-1000}")"

if [[ -L "$ROOT$DATA" ]]; then
    fail "$DATA must be a folder or a mount, not a symlink"
fi
mkdir -p -- "$ROOT$DATA"
# `stat` of the folder itself (no -L: a symlink is not followed).
owner="$(stat -c '%u:%g' -- "$ROOT$DATA")"
if [[ "$owner" != "$PUID:$PGID" ]]; then
    echo "manualhive entrypoint: $DATA belongs to $owner; handing it to $PUID:$PGID"
    # -xdev: stay on the /data file system (no other mounts below it).
    # -execdir with chown -h: every change is made from inside the entry's
    # own directory, reached without following symlinks, and changes a
    # symlink itself, never its target; nothing outside /data is touched
    # even if entries are swapped while this runs. Files with more than one
    # hard link are skipped: another name of the same file may live outside
    # /data (Manual Hive never creates hard links).
    find "$ROOT$DATA" -xdev \( ! -user "$PUID" -o ! -group "$PGID" \) \
        \( -type d -o -links 1 \) -execdir chown -h -- "$PUID:$PGID" {} +
    linked="$(find "$ROOT$DATA" -xdev ! -type d -links +1 \( ! -user "$PUID" -o ! -group "$PGID" \) -print | wc -l)"
    if ((linked > 0)); then
        echo "manualhive entrypoint: warning: left $linked hard-linked file(s) in $DATA as they were; give them to $PUID:$PGID yourself if the server needs them" >&2
    fi
    chmod 0700 -- "$ROOT$DATA"
fi

# The server's HOME: its data folder, not root's.
export HOME="$DATA"

if command -v setpriv >/dev/null 2>&1; then
    exec setpriv --reuid="$PUID" --regid="$PGID" --clear-groups --no-new-privs -- "$BIN" "$@"
elif command -v su-exec >/dev/null 2>&1; then
    exec su-exec "$PUID:$PGID" "$BIN" "$@"
fi
fail "neither setpriv nor su-exec is installed; cannot drop privileges"
