#!/bin/bash

#=================================================
# COMMON VARIABLES AND CUSTOM HELPERS
#=================================================
# Plain functions only (no YunoHost helpers), so that the repository's
# scripts/package-smoke.sh can run them against a real Manual Hive server.

# manualhive_set_permissions <install_dir> <data_dir> <user>
# The program belongs to root (the service cannot change its own binary);
# the data folder belongs to the service user and nobody else can read it.
manualhive_set_permissions() {
    local install_dir=$1 data_dir=$2 user=$3
    chown -R root:root "$install_dir"
    chmod -R u=rwX,go=rX "$install_dir"
    chown "$user:$user" "$data_dir"
    chmod 0700 "$data_dir"
}

# manualhive_wait_ready <port>: waits up to 60 s for /api/health.
manualhive_wait_ready() {
    local port=$1 i
    for ((i = 0; i < 60; i++)); do
        if curl -fsS --max-time 2 "http://127.0.0.1:$port/api/health" >/dev/null 2>&1; then
            return 0
        fi
        sleep 1
    done
    return 1
}

# manualhive_create_admin <port> <username> <password>
# Creates the first Manual Hive account (admin) through the first-run setup
# API on the loopback address, so the setup page is never left open to the
# first visitor. The password goes through the environment of one process
# and standard input, never a command line. Prints the server's answer and
# fails unless the account was created.
manualhive_create_admin() {
    local port=$1 user=$2 password=$3 answer status
    local json='import json, os, sys; print(json.dumps({"username": sys.argv[1], "password": os.environ["MH_SETUP_PASSWORD"]}))'
    answer="$(MH_SETUP_PASSWORD="$password" python3 -I -c "$json" "$user" \
        | curl -sS --max-time 60 -w '\n%{http_code}' -X POST \
            -H 'Content-Type: application/json' -H 'x-manualhive-csrf: 1' --data-binary @- \
            "http://127.0.0.1:$port/api/setup")" || return 1
    status="${answer##*$'\n'}"
    if [[ "$status" != 201 ]]; then
        echo "Manual Hive refused the admin account (HTTP $status): ${answer%$'\n'*}" >&2
        return 1
    fi
}

# manualhive_snapshot_db <data_dir> <user> <dest>
# A consistent copy of the database (SQLite online backup), made while the
# server runs or not, written to <dest> (owned by root, 0600). The backup
# script writes it into its own working folder, which YunoHost puts in the
# archive and removes afterwards: no copy stays behind in the data folder.
# SQLite runs as the service user <user>, as defence in depth: opening the
# database may create its -wal/-shm files, which must stay the service's.
# (SQLite itself already gives new -wal/-shm files the owner of the database
# file when it runs as root, so root ownership was a smaller risk than first
# thought; running as the service user keeps every file it touches the
# service's without relying on that.)
manualhive_snapshot_db() {
    local data_dir=$1 user=$2 dest=$3 tmp group rc=0
    group="$(id -g "$user")" || return 1
    tmp="$(mktemp -d)" || return 1
    chown "$user:$group" "$tmp" && chmod 0700 "$tmp" || rc=1
    if ((rc == 0)) && ! (cd / && exec setpriv --reuid="$user" --regid="$group" --clear-groups \
        python3 -I - "$data_dir/manualhive.db" "$tmp/manualhive.db") <<'PY'
import pathlib, sqlite3, sys
src = sqlite3.connect(pathlib.Path(sys.argv[1]).resolve().as_uri() + "?mode=ro", uri=True)
dst = sqlite3.connect(sys.argv[2])
src.backup(dst)
ok = dst.execute("PRAGMA quick_check").fetchone()[0]
dst.close()
src.close()
if ok != "ok":
    sys.exit("the database copy failed its check: " + ok)
PY
    then
        rc=1
    fi
    if ((rc == 0)); then
        rm -f "$dest.part"
        cp "$tmp/manualhive.db" "$dest.part" && chmod 0600 "$dest.part" \
            && mv -f "$dest.part" "$dest" || rc=1
    fi
    rm -rf "$tmp"
    return "$rc"
}

# manualhive_use_snapshot <data_dir> <snapshot>
# After a restore: the consistent copy replaces the database files that were
# copied from the data folder (possibly while the server was running).
manualhive_use_snapshot() {
    local data_dir=$1 snapshot=$2
    manualhive_clean_leftovers "$data_dir"
    [[ -f "$snapshot" ]] || return 0
    rm -f "$data_dir/manualhive.db-wal" "$data_dir/manualhive.db-shm"
    cp -f "$snapshot" "$data_dir/manualhive.db"
}

# manualhive_clean_leftovers <data_dir>
# The package's first draft kept its database copy in <data_dir>/ynh-backup
# after each backup; restore and upgrade remove such a leftover.
manualhive_clean_leftovers() {
    rm -rf "${1:?}/ynh-backup"
}
