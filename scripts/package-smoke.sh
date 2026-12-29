#!/usr/bin/env bash
# Smoke tests of the app-store packages on a local Docker daemon:
# each package is started the way its platform starts it, as far as that can
# be reproduced without the platform itself, and checked for a working
# server, a non-root process, a private data folder, the first-run setup rule
# and data that survives a restart. Nothing is pushed or published.
#
#   scripts/package-smoke.sh [--image TAG] [ha] [unraid] [umbrel] [yunohost]
#
#   --image TAG  the Manual Hive image to test (e.g. one built with
#                `docker build -t manualhive:ci .`). Default: build
#                manualhive:package-smoke from this checkout's release binary
#                (cargo build --release), PDFium (.deps/) and the Dockerfile's
#                runtime stage.
#   ha        the Home Assistant app image (deploy/home-assistant, built FROM
#             the image) on a network laid out like the Supervisor's
#             (172.30.32.0/23, Ingress proxy 172.30.32.2), with options.json,
#             /config and /share mounted and Docker's init
#   unraid    the image started from the settings in deploy/unraid/manualhive.xml
#             (ports, paths, variables, extra parameters), with PUID 99 / PGID 100
#   umbrel    deploy/umbrel/manualhive/docker-compose.yml under Docker Compose,
#             with ${APP_DATA_DIR} set and a stub app_proxy (nginx) in place of
#             umbrelOS's proxy
#   yunohost  the release binary as the systemd unit in deploy/yunohost/conf
#             configures it (environment, loopback port) behind nginx with
#             deploy/yunohost/conf/nginx.conf and a stand-in for SSOwat
#             (adds its Authorization header when the manifest leaves
#             auth_header on), plus the package's own functions: admin
#             account at install, database copy for backup (server running
#             and stopped; no root-owned files, nothing left in the data
#             folder) and its use at restore. Needs the release binary; runs
#             nginx in a container on the host network. Not YunoHost itself.
#
# Default: all four. Needs docker (with compose), curl, python3, strip.
# Leaves no containers, networks or folders behind; the images it built are
# removed unless KEEP_IMAGES=1.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
IMAGE=""
PARTS=()
while (($#)); do
    case "$1" in
        --image) IMAGE="${2:?--image needs a tag}"; shift ;;
        ha | unraid | umbrel | yunohost) PARTS+=("$1") ;;
        -h | --help) sed -n '2,/^set -euo/{/^set -euo/d;s/^# \{0,1\}//;p}' "$0"; exit 0 ;;
        *) echo "package-smoke: unknown argument $1" >&2; exit 2 ;;
    esac
    shift
done
((${#PARTS[@]})) || PARTS=(ha unraid umbrel yunohost)

# Pinned by tag and (multi-arch index) digest.
CURL_IMAGE=curlimages/curl:8.17.0@sha256:935d9100e9ba842cdb060de42472c7ca90cfe9a7c96e4dacb55e79e560b3ff40
NGINX_IMAGE=nginx:1.29-alpine@sha256:5616878291a2eed594aee8db4dade5878cf7edcb475e59193904b198d9b830de
PASSWORD=package-smoke-password
WORK="$(mktemp -d)"
# The YunoHost part runs the server as nobody from below this folder.
chmod 0755 "$WORK"
BUILT=()
CONTAINERS=()
NETWORKS=()
COMPOSE=()
PIDS=()

note() { printf 'package-smoke: %s\n' "$*" >&2; }
fail() {
    note "FAILED: $*"
    exit 1
}
check() {
    # check <description> <command...>
    local what=$1
    shift
    if "$@"; then
        note "  ok: $what"
    else
        fail "$what"
    fi
}

cleanup() {
    local c
    for c in "${PIDS[@]}"; do kill "$c" 2>/dev/null || true; done
    for c in "${COMPOSE[@]}"; do eval "$c" >/dev/null 2>&1 || true; done
    for c in "${CONTAINERS[@]}"; do docker rm -f "$c" >/dev/null 2>&1 || true; done
    for c in "${NETWORKS[@]}"; do docker network rm "$c" >/dev/null 2>&1 || true; done
    # Folders owned by the containers' users: removed from inside a container.
    if ! rm -rf "$WORK" 2>/dev/null; then
        docker run --rm --user 0:0 --entrypoint /bin/rm -v "$WORK:/work" "${IMAGE:-$NGINX_IMAGE}" \
            -rf /work/ha /work/unraid /work/umbrel /work/yunohost >/dev/null 2>&1 || true
        rm -rf "$WORK" 2>/dev/null || true
    fi
    if [[ "${KEEP_IMAGES:-0}" != 1 ]]; then
        for c in "${BUILT[@]}"; do docker rmi -f "$c" >/dev/null 2>&1 || true; done
    fi
}
trap cleanup EXIT

release_bin() {
    local bin="$ROOT/target/release/manualhive"
    [[ -x "$bin" ]] || fail "no release binary: cargo build --release --bin manualhive"
    printf '%s\n' "$bin"
}

build_image() {
    [[ -n "$IMAGE" ]] && return 0
    local bin ctx="$WORK/image"
    bin="$(release_bin)"
    note "building manualhive:package-smoke from $bin"
    mkdir -p "$ctx/server/usr/local/bin" "$ctx/server/usr/local/share" \
        "$ctx/pdfium/src/.deps/pdfium/lib" "$ctx/web/src/web/node_modules/pdfjs-dist" "$ctx/web/src/web/build"
    strip -o "$ctx/server/usr/local/bin/manualhive" "$bin"
    "$ROOT/scripts/third-party-licenses.sh" --out "$ctx/server/usr/local/share/THIRD_PARTY_LICENSES" >/dev/null 2>&1
    cp "$ROOT/.deps/pdfium/lib/libpdfium.so" "$ctx/pdfium/src/.deps/pdfium/lib/"
    cp "$ROOT/.deps/pdfium/LICENSE" "$ctx/pdfium/src/.deps/pdfium/"
    cp "$ROOT/web/node_modules/pdfjs-dist/LICENSE" "$ctx/web/src/web/node_modules/pdfjs-dist/"
    cp "$ROOT/web/build/THIRD_PARTY_LICENSES.txt" "$ctx/web/src/web/build/"
    IMAGE=manualhive:package-smoke
    docker build --quiet -t "$IMAGE" --build-context server="$ctx/server" \
        --build-context pdfium="$ctx/pdfium" --build-context web="$ctx/web" "$ROOT" >/dev/null
    BUILT+=("$IMAGE")
}

# post_json <url> <host> <json> [curl args...]: prints "<status> <body>".
post_json() {
    local url=$1 host=$2 body=$3
    shift 3
    curl -sS --max-time 30 -o "$WORK/body" -w '%{http_code}' -X POST -H "Host: $host" \
        -H 'Content-Type: application/json' -H 'x-manualhive-csrf: 1' --data-binary "$body" "$@" "$url"
    printf ' %s\n' "$(cat "$WORK/body")"
}

# The same through a curl container on a Docker network, from a given address.
post_json_net() {
    local net=$1 ip=$2 url=$3 host=$4 body=$5
    docker run --rm --network "$net" --ip "$ip" "$CURL_IMAGE" -sS --max-time 30 \
        -w ' %{http_code}' -X POST -H "Host: $host" -H 'Content-Type: application/json' \
        -H 'x-manualhive-csrf: 1' --data-binary "$body" "$url" \
        | awk '{ status = $NF; $NF = ""; print status " " $0 }'
}

wait_http() {
    # wait_http <url> [seconds]
    local i
    for ((i = 0; i < ${2:-60}; i++)); do
        curl -fsS --max-time 2 "$1" >/dev/null 2>&1 && return 0
        sleep 1
    done
    return 1
}

wait_net() {
    # wait_net <network> <url>
    local i
    for ((i = 0; i < 60; i++)); do
        docker run --rm --network "$1" "$CURL_IMAGE" -fsS --max-time 2 "$2" >/dev/null 2>&1 && return 0
        sleep 1
    done
    return 1
}

status_is() { [[ "${1%% *}" == "$2" ]] || { note "  got: $1"; return 1; }; }
mode_is() { [[ "$(stat -c '%u:%g %a' "$1")" == "$2" ]] || { note "  $1: $(stat -c '%u:%g %a' "$1")"; return 1; }; }
pid1_uid_is() {
    local uid
    uid="$(docker exec "$1" awk '/^Uid:/ {print $2}' /proc/1/status 2>/dev/null || true)"
    # With Docker's init, PID 1 is the init: look at the server instead.
    if [[ "$uid" == 0 ]]; then
        uid="$(docker top "$1" -eo pid,uid,args | awk '/manualhive serve/ && !/awk/ {print $2; exit}')"
    fi
    [[ "$uid" == "$2" ]] || { note "  server runs as uid $uid"; return 1; }
}
server_caps_zero() {
    local pid
    pid="$(docker top "$1" -eo pid,args | awk '/manualhive serve/ && !/awk/ {print $1; exit}')"
    [[ "$(awk '/^CapEff:/ {print $2}' "/proc/$pid/status")" == 0000000000000000 ]]
}

not_grep() { ! grep -q "$@"; }
no_root_files() {
    local found
    found="$(find "$1" -user 0 -print)"
    [[ -z "$found" ]] || { note "  owned by root: $found"; return 1; }
}

# get_status <url> <host> [curl args...]: prints the HTTP status of a GET.
get_status() {
    local url=$1 host=$2
    shift 2
    curl -sS --max-time 30 -o /dev/null -w '%{http_code}' -H "Host: $host" "$@" "$url"
}

setup_body() { printf '{"username":"admin","password":"%s"}' "$PASSWORD"; }
login_body() { setup_body; }

# --- Home Assistant app ---------------------------------------------------------
smoke_ha() {
    note "Home Assistant app"
    local net=mh-pkg-hassio c=mh-pkg-ha dir="$WORK/ha" ha_image=manualhive-ha:package-smoke
    docker build --quiet -t "$ha_image" --build-arg BUILD_FROM="$IMAGE" --build-arg BUILD_ARCH=amd64 \
        "$ROOT/deploy/home-assistant/manualhive" >/dev/null
    BUILT+=("$ha_image")
    mkdir -p "$dir/data" "$dir/config" "$dir/share"
    cat >"$dir/data/options.json" <<'EOF'
{"log_level":"info","watch_folder":"/share/manualhive/inbox","ha_auto_login":false,"ha_auto_provision":false,"assist_discovery":false}
EOF
    NETWORKS+=("$net")
    docker network create --subnet 172.30.32.0/23 --gateway 172.30.32.1 "$net" >/dev/null
    CONTAINERS+=("$c")
    # As the Supervisor runs an app: its own host name, Docker's init
    # (`init` is not turned off in config.yaml), the mapped folders, no
    # privileges and no published port (the direct port is off by default).
    docker run -d --name "$c" --init --hostname local-manualhive --network "$net" --ip 172.30.33.10 \
        -v "$dir/data:/data" -v "$dir/config:/config" -v "$dir/share:/share" "$ha_image" >/dev/null
    local url=http://172.30.33.10:8099
    check "the app answers on the Ingress port" wait_net "$net" "$url/api/health"
    check "the server runs as the image's manualhive user" pid1_uid_is "$c" 1000
    check "the data folder is /config/data, 0700" mode_is "$dir/config/data" "1000:1000 700"
    check "the watch folder was created in /share" mode_is "$dir/share/manualhive/inbox" "1000:1000 755"
    check "setup from another app under a foreign name is refused (403)" \
        status_is "$(post_json_net "$net" 172.30.32.50 "$url/api/setup" rebind.attacker.example "$(setup_body)")" 403
    check "setup through the Ingress proxy (172.30.32.2) works" \
        status_is "$(post_json_net "$net" 172.30.32.2 "$url/api/setup" homeassistant.example.org "$(setup_body)")" 201
    docker restart "$c" >/dev/null
    check "the app comes back after a restart" wait_net "$net" "$url/api/health"
    check "the account survived the restart" \
        status_is "$(post_json_net "$net" 172.30.32.2 "$url/api/auth/login" homeassistant.local "$(login_body)")" 200
    docker rm -f "$c" >/dev/null
}

# --- Unraid -----------------------------------------------------------------------
smoke_unraid() {
    note "Unraid template"
    local c=mh-pkg-unraid dir="$WORK/unraid" args
    mkdir -p "$dir/appdata" "$dir/watch"
    # Unraid's appdata folder exists before the first start (root, 0755);
    # the watch share belongs to nobody:users.
    chmod 0755 "$dir/appdata"
    chown 99:100 "$dir/watch"
    # docker run arguments from the template, the way Unraid's Docker
    # manager builds them (host paths given for Path settings).
    mapfile -t args < <(python3 -I - "$ROOT/deploy/unraid/manualhive.xml" "$dir" <<'PY'
import shlex, sys
import xml.etree.ElementTree as ET
c = ET.parse(sys.argv[1]).getroot()
work = sys.argv[2]
assert c.findtext("Privileged") == "false"
print("--network=" + c.findtext("Network"))
for arg in shlex.split(c.findtext("ExtraParams") or ""):
    print(arg)
host_paths = {"/data": f"{work}/appdata", "/watch": f"{work}/watch"}
for cfg in c.findall("Config"):
    kind, target, value = cfg.get("Type"), cfg.get("Target"), (cfg.text or cfg.get("Default") or "")
    if kind == "Port":
        print(f"--publish=127.0.0.1:18080:{target}/{cfg.get('Mode')}")
    elif kind == "Path":
        print(f"--volume={host_paths[target]}:{target}:{cfg.get('Mode')}")
    elif kind == "Variable":
        print(f"--env={target}={value}")
PY
    )
    CONTAINERS+=("$c")
    docker run -d --name "$c" "${args[@]}" "$IMAGE" >/dev/null
    local url=http://127.0.0.1:18080
    check "the web UI port answers" wait_http "$url/api/health"
    check "the server runs as PUID 99" pid1_uid_is "$c" 99
    check "the server has no capabilities left" server_caps_zero "$c"
    check "appdata was handed to 99:100 and made private" mode_is "$dir/appdata" "99:100 700"
    check "the watch share's ownership is unchanged" mode_is "$dir/watch" "99:100 755"
    check "setup under the server's LAN address works" \
        status_is "$(post_json "$url/api/setup" 192.168.1.10:8080 "$(setup_body)")" 201
    docker restart "$c" >/dev/null
    check "the container comes back after a restart" wait_http "$url/api/health"
    check "the account survived the restart" \
        status_is "$(post_json "$url/api/auth/login" 192.168.1.10:8080 "$(login_body)")" 200
    check "the image's health check passes" wait_healthy "$c"
    docker rm -f "$c" >/dev/null
}

wait_healthy() {
    local i
    for ((i = 0; i < 90; i++)); do
        [[ "$(docker inspect -f '{{.State.Health.Status}}' "$1")" == healthy ]] && return 0
        sleep 1
    done
    return 1
}

# --- Umbrel ----------------------------------------------------------------------
smoke_umbrel() {
    note "Umbrel app"
    local dir="$WORK/umbrel" app port
    app="$dir/app-data/manualhive"
    mkdir -p "$dir/app-data"
    # umbrelOS copies the package into app-data, drops .gitkeep files and
    # owns everything as 1000:1000.
    cp -R "$ROOT/deploy/umbrel/manualhive" "$app"
    find "$app" -name .gitkeep -delete
    chown -R 1000:1000 "$app"
    port="$(awk '/^port:/ {print $2}' "$app/umbrel-app.yml")"
    # The release image stands in for the pinned one.
    sed -i -E "s|^(\s*image:) ghcr.io/.*|\1 $IMAGE|" "$app/docker-compose.yml"
    grep -q "image: $IMAGE" "$app/docker-compose.yml" || fail "could not replace the image"
    # umbrelOS's app_proxy, reduced to what it does for the app: forward the
    # app's port to APP_HOST:APP_PORT (Umbrel's login is not reproduced).
    mkdir -p "$dir/proxy"
    cat >"$dir/proxy/default.conf.template" <<'EOF'
server {
    listen ${APP_PROXY_PORT};
    location / {
        proxy_pass http://${APP_HOST}:${APP_PORT};
        proxy_set_header Host $http_host;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
    }
}
EOF
    cat >"$dir/override.yml" <<EOF
services:
  app_proxy:
    image: $NGINX_IMAGE
    environment:
      APP_PROXY_PORT: "$port"
    volumes:
      - $dir/proxy:/etc/nginx/templates:ro
    ports:
      - "127.0.0.1:$port:$port"
    depends_on:
      - web
  web:
    # umbrelOS injects this name (APP_HOST).
    container_name: manualhive_web_1
EOF
    local compose=(docker compose -p mh-pkg-umbrel -f "$app/docker-compose.yml" -f "$dir/override.yml")
    COMPOSE+=("APP_DATA_DIR='$app' ${compose[*]} down -v")
    APP_DATA_DIR="$app" "${compose[@]}" up -d --quiet-pull >/dev/null 2>&1 || fail "docker compose up"
    local url="http://127.0.0.1:$port"
    check "the app answers through the proxy on port $port" wait_http "$url/api/health"
    check "the server runs as 1000" pid1_uid_is manualhive_web_1 1000
    check "the server has no capabilities" server_caps_zero manualhive_web_1
    check "the server created its library folder 0700" mode_is "$app/data/manualhive/library" "1000:1000 700"
    check "setup under umbrel.local works" \
        status_is "$(post_json "$url/api/setup" "umbrel.local:$port" "$(setup_body)")" 201
    APP_DATA_DIR="$app" "${compose[@]}" restart >/dev/null 2>&1
    check "the app comes back after a restart" wait_http "$url/api/health"
    check "the account survived the restart" \
        status_is "$(post_json "$url/api/auth/login" "umbrel.local:$port" "$(login_body)")" 200
    APP_DATA_DIR="$app" "${compose[@]}" down -v >/dev/null 2>&1
}

# --- YunoHost --------------------------------------------------------------------
smoke_yunohost() {
    note "YunoHost package (service and nginx configuration, package functions)"
    local bin dir="$WORK/yunohost" port=18095 front=18096 sso=18097 sso_header=18098
    local app=manualhive-smoke unit
    bin="$(release_bin)"
    mkdir -p "$dir/install/bin" "$dir/install/lib" "$dir/data" "$dir/log"
    cp "$bin" "$dir/install/bin/manualhive"
    cp "$ROOT/.deps/pdfium/lib/libpdfium.so" "$dir/install/lib/"
    # shellcheck disable=SC1091  # plain functions, checked on their own
    source "$ROOT/deploy/yunohost/scripts/_common.sh"
    chown 65534:65534 "$dir/data"
    manualhive_set_permissions "$dir/install" "$dir/data" 65534
    check "the program belongs to root" mode_is "$dir/install/bin/manualhive" "0:0 755"
    check "the data folder is private to the service user" mode_is "$dir/data" "65534:65534 700"
    # The unit as ynh_config_add_systemd renders it.
    unit="$(sed -e "s|__APP__|$app|g" -e "s|__INSTALL_DIR__|$dir/install|g" \
        -e "s|__DATA_DIR__|$dir/data|g" -e "s|__PORT__|$port|g" "$ROOT/deploy/yunohost/conf/systemd.service")"
    local env=() line
    while IFS= read -r line; do
        env+=("${line#Environment=}")
    done < <(grep '^Environment=' <<<"$unit")
    grep -q "^User=$app$" <<<"$unit" || fail "the unit runs as the app's user"
    start_server() {
        (cd "$dir/data" && exec setpriv --reuid=65534 --regid=65534 --clear-groups \
            env -i PATH=/usr/bin:/bin "${env[@]}" "$dir/install/bin/manualhive" serve) \
            >>"$dir/log/$app.log" 2>&1 &
        PIDS+=("$!")
    }
    stop_server() {
        kill "${PIDS[-1]}" 2>/dev/null || true
        wait "${PIDS[-1]}" 2>/dev/null || true
    }
    start_server
    check "the service listens on its loopback port" wait_http "http://127.0.0.1:$port/api/health"
    check "the log shows the line install waits for" grep -q "manualhive listening on" "$dir/log/$app.log"
    check "the log file has no colour codes" not_grep $'\e' "$dir/log/$app.log"
    # nginx as YunoHost includes the app's location block in the domain's
    # server block. SSOwat sits in front of it (in YunoHost, Lua in the same
    # nginx): the stand-in is a first proxy hop that adds what SSOwat adds
    # for a signed-in YunoHost user when the permission's auth_header is on
    # (`Authorization: Basic base64(<user>:-)`). The "sso" front follows the
    # package's manifest; the "sso-header" front always adds the header and
    # shows why the manifest turns it off.
    local auth_header basic
    auth_header="$(python3 -I -c '
import sys, tomllib
m = tomllib.load(open(sys.argv[1], "rb"))
print(str(m["resources"]["permissions"].get("main", {}).get("auth_header", True)).lower())
' "$ROOT/deploy/yunohost/manifest.toml")"
    basic="Basic $(printf 'admin:-' | base64)"
    mkdir -p "$dir/nginx"
    sed -e "s|__PATH__/|/|g" -e "s|__PATH__|/|g" -e "s|__PORT__|$port|g" \
        "$ROOT/deploy/yunohost/conf/nginx.conf" >"$dir/nginx/app.inc"
    sso_server() {
        # sso_server <listen port> <add the header: true|false>
        printf 'server {\n    listen 127.0.0.1:%s;\n    location / {\n' "$1"
        # shellcheck disable=SC2016  # nginx variables
        printf '        proxy_pass http://127.0.0.1:%s;\n        proxy_set_header Host $host;\n' "$front"
        [[ "$2" == true ]] && printf '        proxy_set_header Authorization "%s";\n' "$basic"
        printf '        client_max_body_size 512M;\n    }\n}\n'
    }
    {
        cat <<NGINX
server {
    listen 127.0.0.1:$front;
    server_name manuals.example.org;
    include /etc/nginx/conf.d/app.inc;
}
NGINX
        sso_server "$sso" "$auth_header"
        sso_server "$sso_header" true
    } >"$dir/nginx/default.conf"
    CONTAINERS+=(mh-pkg-ynh-nginx)
    docker run -d --name mh-pkg-ynh-nginx --network host -v "$dir/nginx:/etc/nginx/conf.d:ro" \
        "$NGINX_IMAGE" >/dev/null
    check "nginx accepts the configuration" docker exec mh-pkg-ynh-nginx nginx -t -q
    local front_url="http://127.0.0.1:$front" sso_url="http://127.0.0.1:$sso"
    check "the app answers through nginx" wait_http "$front_url/api/health"
    check "the app answers through the SSOwat stand-in" wait_http "$sso_url/api/health"
    # The install script's admin account, then nobody else can run setup.
    check "install creates the admin account" manualhive_create_admin "$port" admin "$PASSWORD"
    check "setup is closed afterwards (409)" \
        status_is "$(post_json "$front_url/api/setup" manuals.example.org "$(setup_body)")" 409
    check "sign-in through nginx under the domain name works" \
        status_is "$(post_json "$front_url/api/auth/login" manuals.example.org "$(login_body)")" 200
    check "the manifest turns SSOwat's Authorization header off" test "$auth_header" = false
    check "sign-in behind SSOwat works" \
        status_is "$(post_json "$sso_url/api/auth/login" manuals.example.org "$(login_body)" -c "$WORK/jar")" 200
    check "the signed-in user is recognised behind SSOwat" \
        status_is "$(get_status "$sso_url/api/me" manuals.example.org -b "$WORK/jar")" 200
    check "with SSOwat's header on, the same session would be refused (401)" \
        status_is "$(get_status "http://127.0.0.1:$sso_header/api/me" manuals.example.org -b "$WORK/jar")" 401
    # Backup while the server runs: the copy goes into the backup script's
    # working folder, nothing is left in the data folder and every file
    # there still belongs to the service.
    mkdir -p "$dir/backup"
    check "backup makes a consistent database copy (server running)" \
        manualhive_snapshot_db "$dir/data" 65534 "$dir/backup/manualhive-db.sqlite"
    check "the copy is private" mode_is "$dir/backup/manualhive-db.sqlite" "0:0 600"
    check "no copy is left in the data folder" test ! -e "$dir/data/ynh-backup"
    check "the data folder holds no root-owned files" no_root_files "$dir/data"
    stop_server
    # Backup with the server stopped (YunoHost stops nothing, but an admin
    # may have): SQLite creates -wal/-shm, which must not belong to root.
    # (SQLite gives them the database file's owner even when run as root, so
    # this check guards the outcome, not the setpriv step on its own.)
    rm -f "$dir/backup/manualhive-db.sqlite"
    check "backup makes a consistent database copy (server stopped)" \
        manualhive_snapshot_db "$dir/data" 65534 "$dir/backup/manualhive-db.sqlite"
    check "the data folder holds no root-owned files after it" no_root_files "$dir/data"
    start_server
    check "the service starts again after that backup" wait_http "http://127.0.0.1:$port/api/health"
    check "and signs in" \
        status_is "$(post_json "$sso_url/api/auth/login" manuals.example.org "$(login_body)")" 200
    stop_server
    # Restore from the copy (with a leftover of the package's first draft).
    cp -a "$dir/data" "$dir/restored"
    mkdir -p "$dir/restored/ynh-backup"
    check "restore puts the copy in place" \
        manualhive_use_snapshot "$dir/restored" "$dir/backup/manualhive-db.sqlite"
    check "restore removes an old ynh-backup folder" test ! -e "$dir/restored/ynh-backup"
    chown -R 65534:65534 "$dir/restored"
    check "the restored search index is rebuilt" setpriv --reuid=65534 --regid=65534 --clear-groups \
        env -i PATH=/usr/bin:/bin "$dir/install/bin/manualhive" reindex --data "$dir/restored"
    rm -rf "$dir/data"
    mv "$dir/restored" "$dir/data"
    start_server
    check "the restored service starts" wait_http "http://127.0.0.1:$port/api/health"
    check "the account is in the restored library" \
        status_is "$(post_json "$front_url/api/auth/login" manuals.example.org "$(login_body)")" 200
    stop_server
    docker rm -f mh-pkg-ynh-nginx >/dev/null
}

build_image
for part in "${PARTS[@]}"; do
    "smoke_$part"
done
note "OK: ${PARTS[*]}"
