#!/bin/bash
# Home Assistant App start script: app options → Manual Hive environment,
# folder set-up, then the server as the unprivileged manualhive user.
#
# Ownership is only ever changed on the two folders themselves (never
# recursively): the data folder and the watch folder, which must be a real
# subfolder of /share or /config (not /share, /config, /data or the data
# folder, also not after resolving `.`, `..` and symlinks).
set -euo pipefail

# Tests run the script against a temporary tree: every container path is
# below this prefix (empty in the app).
ROOT="${MANUALHIVE_APP_ROOT:-}"
OPTIONS="$ROOT/data/options.json"
DEFAULT_WATCH=/share/manualhive/inbox

opt() {
    # $1: key, $2: default
    if [[ -r "$OPTIONS" ]]; then
        # Not `//`: it would replace a `false` with the default.
        jq -r --arg k "$1" --arg d "$2" 'if .[$k] == null then $d else .[$k] end | tostring' "$OPTIONS"
    else
        printf '%s\n' "$2"
    fi
}

fail() {
    echo "Manual Hive: $*" >&2
    exit 1
}

LOG_LEVEL="$(opt log_level info)"
WATCH_OPTION="$(opt watch_folder "$DEFAULT_WATCH")"
AUTO_LOGIN="$(opt ha_auto_login false)"
AUTO_PROVISION="$(opt ha_auto_provision false)"
ASSIST="$(opt assist_discovery false)"

case "$LOG_LEVEL" in
    trace | debug | info | warn | error) ;;
    *) LOG_LEVEL=info ;;
esac
case "$AUTO_LOGIN" in true) ;; *) AUTO_LOGIN=false ;; esac
case "$AUTO_PROVISION" in true) ;; *) AUTO_PROVISION=false ;; esac
case "$ASSIST" in true) ;; *) ASSIST=false ;; esac

DATA="${MANUALHIVE_DATA:-/config/data}"
case "$DATA" in
    /config/?*) ;;
    *) fail "the data folder must be below /config, not $DATA" ;;
esac

# The real path (`.`, `..` and symlinks of existing parts resolved; missing
# parts are fine) of a container path, as a container path.
resolve() {
    local real
    real="$(realpath -m -- "$ROOT$1")" || return 1
    if [[ -n "$ROOT" ]]; then
        local root_real
        root_real="$(realpath -m -- "$ROOT")"
        case "$real" in
            "$root_real") real=/ ;;
            "$root_real"/*) real="${real#"$root_real"}" ;;
            *) real="/outside$real" ;; # a symlink out of the test tree
        esac
    fi
    printf '%s\n' "$real"
}

DATA_REAL="$(resolve "$DATA")"
case "$DATA_REAL" in
    /config/?*) ;;
    *) fail "the data folder $DATA resolves to $DATA_REAL, which is not below /config" ;;
esac

case "$WATCH_OPTION" in
    /share/* | /config/*) ;;
    *) fail "watch_folder must be a folder below /share or /config, not \"$WATCH_OPTION\"" ;;
esac
WATCH="$(resolve "$WATCH_OPTION")"
case "$WATCH" in
    /share/?* | /config/?*) ;;
    *) fail "watch_folder \"$WATCH_OPTION\" resolves to $WATCH; it must be a subfolder of /share or /config" ;;
esac
case "$WATCH/" in
    "$DATA_REAL"/*) fail "watch_folder \"$WATCH_OPTION\" must not be inside the data folder $DATA_REAL" ;;
esac
case "$DATA_REAL/" in
    "$WATCH"/*) fail "watch_folder \"$WATCH_OPTION\" must not contain the data folder $DATA_REAL" ;;
esac

export RUST_LOG="$LOG_LEVEL"
export MANUALHIVE_DATA="$DATA_REAL"
export MANUALHIVE_PORT="${MANUALHIVE_PORT:-8099}"
export MANUALHIVE_BIND=0.0.0.0
# Only the Supervisor's Ingress proxy is trusted (X-Forwarded-For and, with
# ha_auto_login, the X-Remote-User-* headers it sets).
export MANUALHIVE_TRUSTED_PROXIES=172.30.32.2
export MANUALHIVE_WATCH_DIR="$WATCH"
export MANUALHIVE_HA_INGRESS_LOGIN="$AUTO_LOGIN"
export MANUALHIVE_HA_AUTO_PROVISION="$AUTO_PROVISION"
# Assist (off by default): offer the MCP server to Home Assistant through
# the Supervisor's discovery. While the admin MCP switch is off, /mcp then
# answers exactly one address, 172.30.32.1, and only with the app's own
# read-only `mcp` token, on the same port (no new port). 172.30.32.1 is the
# hassio network's gateway: Home Assistant Core runs on the host network
# and reaches apps from there. Not the whole internal network: other apps
# and the Ingress proxy (172.30.32.2, refused as a trusted proxy anyway)
# are left out. Traffic to the optional direct port can also arrive from
# the gateway (Docker's userland proxy, hairpin NAT); the server accepts no
# token but the app's own from it. Off: the server withdraws an earlier
# discovery and revokes that token; nothing else happens.
export MANUALHIVE_HA_MCP_DISCOVERY="$ASSIST"
if [[ "$ASSIST" == true ]]; then
    # The app's host name on that network, e.g. local-manualhive.
    APP_HOST="${HOSTNAME:-}"
    if [[ ! "$APP_HOST" =~ ^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$ ]]; then
        echo "Manual Hive: unexpected app host name \"$APP_HOST\"; Assist discovery stays off" >&2
        ASSIST=false
        export MANUALHIVE_HA_MCP_DISCOVERY=false
    fi
fi
if [[ "$ASSIST" == true ]]; then
    export MANUALHIVE_MCP_NETWORKS=172.30.32.1
    export MANUALHIVE_HA_MCP_URL="http://$APP_HOST:$MANUALHIVE_PORT/mcp"
else
    unset MANUALHIVE_MCP_NETWORKS MANUALHIVE_HA_MCP_URL
fi

mkdir -p -- "$ROOT$DATA_REAL" "$ROOT$WATCH"
# Resolve both again now that they exist: a symlink planted between the
# checks above and mkdir (or a folder swapped for one) must not redirect
# the ownership change below.
[[ "$(resolve "$DATA")" == "$DATA_REAL" ]] \
    || fail "the data folder $DATA changed while starting; refusing to continue"
[[ "$(resolve "$WATCH")" == "$WATCH" ]] \
    || fail "watch_folder \"$WATCH_OPTION\" changed while starting; refusing to continue"
[[ -d "$ROOT$DATA_REAL" && ! -L "$ROOT$DATA_REAL" && -d "$ROOT$WATCH" && ! -L "$ROOT$WATCH" ]] \
    || fail "the data folder and watch_folder must be real folders, not symlinks"
# The two folders themselves (not their contents) belong to the server's
# user; the server writes everything inside the data folder itself. `-h`:
# never follow a symlink.
chown -h -- manualhive:manualhive "$ROOT$DATA_REAL" "$ROOT$WATCH"
chmod 0700 "$ROOT$DATA_REAL"

echo "Manual Hive: data in $DATA_REAL, watch folder $WATCH, log level $LOG_LEVEL," \
    "Home Assistant sign-in $AUTO_LOGIN (create accounts: $AUTO_PROVISION)," \
    "Assist discovery $ASSIST"
exec setpriv --reuid=manualhive --regid=manualhive --init-groups \
    /usr/local/bin/manualhive serve
