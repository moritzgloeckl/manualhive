#!/bin/bash
# Removes the native Manual Hive install (see install.sh). Run as root:
#
#   sudo /opt/manualhive/uninstall.sh [--purge]
#
# Without --purge the library data and the settings in /etc/manualhive are
# kept (a later install.sh picks them up again). With --purge the data
# folder, the settings and the manualhive user are removed too; a watch
# folder is never removed (it holds your files).
#
# Options:
#   --purge     also delete the data folder, settings and system user
#   --dry-run   print the commands instead of running them and change
#               nothing outside --root (without --root: nothing at all;
#               the settings are read from the real system)
#   --root DIR  with --dry-run: a directory standing in for / (files are
#               removed below it)
#   -h, --help  this help
set -euo pipefail

# The MANUALHIVE_TEST_* overrides exist only for the tests.
PREFIX="${MANUALHIVE_TEST_PREFIX:-/opt/manualhive}"
ETC_DIR="${MANUALHIVE_TEST_ETC_DIR:-/etc/manualhive}"
ENV_FILE=$ETC_DIR/manualhive.env
UNIT_FILE="${MANUALHIVE_TEST_UNIT_DIR:-/etc/systemd/system}/manualhive.service"
USER_NAME=manualhive

DRY_RUN=0
ROOT=""
PURGE=0

say() { printf 'manualhive uninstall: %s\n' "$*"; }
die() {
    printf 'manualhive uninstall: error: %s\n' "$*" >&2
    exit 1
}
usage() { sed -n '2,/^set -euo/{/^set -euo/d;s/^# \{0,1\}//;p}' "${BASH_SOURCE[0]}"; }

run() {
    printf '+'
    printf ' %q' "$@"
    printf '\n'
    if ((DRY_RUN == 0)); then
        "$@"
    fi
}

# A file removal: printed, and run unless this is a dry run without --root
# (a dry run never changes anything outside its root).
fs() {
    printf '+'
    printf ' %q' "$@"
    printf '\n'
    if ((DRY_RUN == 0)) || [[ -n "$ROOT" ]]; then
        "$@"
    fi
}

p() { printf '%s%s' "$ROOT" "$1"; }

file_value() {
    local line
    line="$(grep -m1 -E "^${2}=" "$1" 2>/dev/null || true)"
    printf '%s' "${line#*=}"
}

# The whole script is one function, parsed before it runs: it deletes the
# folder it may be started from.
main() {
    while (($#)); do
        case "$1" in
            --purge) PURGE=1 ;;
            --dry-run) DRY_RUN=1 ;;
            --root) ROOT="${2:?--root needs a directory}"; shift ;;
            --root=*) ROOT="${1#*=}" ;;
            -h | --help) usage; exit 0 ;;
            *) die "unknown option $1 (see --help)" ;;
        esac
        shift
    done
    if [[ -n "$ROOT" ]]; then
        ((DRY_RUN)) || die "--root is only for --dry-run"
        [[ -d "$ROOT" ]] || die "--root $ROOT is not a directory"
        ROOT="$(cd -- "$ROOT" && pwd)"
        [[ "$ROOT" != / ]] || die "--root / is not a dry run; leave out --dry-run to uninstall"
    fi
    if ((DRY_RUN)); then
        say "dry run: ${ROOT:+files are removed below $ROOT only; }nothing else is changed"
    fi
    if ((DRY_RUN == 0)) && [[ "$(id -u)" != 0 ]]; then
        die "run as root (sudo $0)"
    fi

    local data
    data="$(file_value "$(p "$ENV_FILE")" MANUALHIVE_DATA)"

    if [[ -f "$(p "$UNIT_FILE")" ]]; then
        if ((DRY_RUN)) || [[ -d /run/systemd/system ]]; then
            run systemctl disable --now manualhive.service
        fi
        fs rm -f "$(p "$UNIT_FILE")"
        if ((DRY_RUN)) || [[ -d /run/systemd/system ]]; then
            run systemctl daemon-reload
        fi
    fi
    fs rm -rf "$(p "$PREFIX")"

    # A dry run reports what a real run would do.
    local did=removed kept=kept was=was
    if ((DRY_RUN)); then
        did="would remove" kept="would keep" was="would be"
    fi
    if ((PURGE == 0)); then
        say "$did the program; $kept the data${data:+ in $data} and the settings in $ETC_DIR"
        say "(run again with --purge to delete them)"
        return 0
    fi

    local data_removed=0
    if [[ -n "$data" ]]; then
        # Only a folder that is clearly Manual Hive's: absolute, plain
        # characters, named for it, not a symlink.
        if [[ "$data" =~ ^(/[A-Za-z0-9._@+-]+)+$ && "/$data/" != */../* && "$(basename -- "$data")" == *manualhive* && ! -L "$(p "$data")" ]]; then
            fs rm -rf "$(p "$data")"
            data_removed=1
        else
            say "not deleting the data folder $data (a symlink, or its name does not say manualhive); remove it yourself"
        fi
    fi
    fs rm -rf "$(p "$ETC_DIR")"
    if ((DRY_RUN)) || getent passwd "$USER_NAME" >/dev/null; then
        run userdel "$USER_NAME"
    fi
    if ((data_removed)); then
        say "$did Manual Hive, its data ($data) and settings"
    elif [[ -n "$data" ]]; then
        say "$did Manual Hive and its settings; the data in $data $was kept"
    else
        say "$did Manual Hive and its settings (no data folder was recorded)"
    fi
}

main "$@"
