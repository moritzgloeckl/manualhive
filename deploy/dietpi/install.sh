#!/bin/bash
# Manual Hive native installer for DietPi and Debian (bookworm, trixie) on
# amd64 and arm64. Run it from the unpacked release tarball as root:
#
#   sudo ./install.sh [options]
#
# Re-running it upgrades in place: the binary and PDFium are replaced, the
# systemd unit is rewritten, the library data and your settings are kept.
#
# Options:
#   --langs "eng deu"   OCR languages (tesseract-ocr-<lang> packages; default:
#                       eng plus the system locale's language when known)
#   --data-dir DIR      library data folder (default: the previous one, else
#                       /mnt/dietpi_userdata/manualhive on DietPi, else
#                       /var/lib/manualhive)
#   --watch-dir DIR     watch folder for automatic imports (writable for the
#                       service); "none" removes it
#   --port N            TCP port (default: the previous one, else 8080)
#   --low-memory | --no-low-memory
#                       force the low-memory settings on or off for a new
#                       settings file (default: on below 2 GiB of RAM)
#   --adopt-data-dir    use an existing, non-empty --data-dir that does not
#                       belong to the manualhive user (it is handed over)
#   --no-start          install, but do not (re)start the service
#   --skip-os-check     install on an untested Debian derivative
#   --dry-run           change nothing on the system: print the commands
#                       (apt-get, useradd, chown, systemctl) instead of
#                       running them, and lay the files out below --root, or
#                       below a new temporary folder (printed) without it
#   --root DIR          with --dry-run: a directory standing in for / (the
#                       system files read, e.g. /etc/os-release,
#                       /proc/meminfo and /mnt/dietpi_userdata, come from it;
#                       without --root they are read from the real system)
#   -h, --help          this help
set -euo pipefail
umask 022

SRC="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
USER_NAME=manualhive
# The MANUALHIVE_TEST_* overrides exist only for the installer's tests
# (they check that a dry run never touches the real locations).
PREFIX="${MANUALHIVE_TEST_PREFIX:-/opt/manualhive}"
ETC_DIR="${MANUALHIVE_TEST_ETC_DIR:-/etc/manualhive}"
ENV_FILE=$ETC_DIR/manualhive.env
UNIT_DIR="${MANUALHIVE_TEST_UNIT_DIR:-/etc/systemd/system}"
UNIT_FILE=$UNIT_DIR/manualhive.service
DEFAULT_PORT=8080
# Below this much RAM (MemTotal, KiB) the low-memory settings are written:
# boards sold as 1 GB and 2 GB both report less than 2 GiB.
LOW_MEMORY_KIB=2097152

DRY_RUN=0
# Files are written below ROOT (empty: /) and system files are read below
# READ_ROOT. A dry run always has a ROOT.
ROOT=""
READ_ROOT=""
ADOPT=0
LANGS=""
DATA_OPT=""
WATCH_OPT=""
PORT_OPT=""
LOW_MEMORY_OPT=""
START=1
SKIP_OS=0

say() { printf 'manualhive install: %s\n' "$*"; }
die() {
    printf 'manualhive install: error: %s\n' "$*" >&2
    exit 1
}
usage() { sed -n '2,/^set -euo/{/^set -euo/d;s/^# \{0,1\}//;p}' "${BASH_SOURCE[0]}"; }

# A system-changing command: printed, and run unless --dry-run.
run() {
    printf '+'
    printf ' %q' "$@"
    printf '\n'
    if ((DRY_RUN == 0)); then
        "$@"
    fi
}

# A file-layout command (below $ROOT): printed and run. A dry run without a
# root to write into never gets here (checked again, to be sure).
fs() {
    if ((DRY_RUN)) && [[ -z "$ROOT" ]]; then
        die "internal error: a dry run must not change /"
    fi
    printf '+'
    printf ' %q' "$@"
    printf '\n'
    "$@"
}

# A system path below the (fake) root.
p() { printf '%s%s' "$ROOT" "$1"; }
# A system path to read (the fake root's with --root).
r() { printf '%s%s' "$READ_ROOT" "$1"; }

# Absolute paths without spaces, quotes or other characters that systemd
# or a shell would read specially; no "." or ".." components.
check_path() {
    local what=$1 path=$2
    [[ "$path" =~ ^(/[A-Za-z0-9._@+-]+)+$ ]] || die "$what must be an absolute path of letters, digits and ._@+- (got \"$path\")"
    [[ "/$path/" != */./* && "/$path/" != */../* ]] || die "$what must not contain . or .. (got \"$path\")"
    case "$path" in
        /bin | /boot | /dev | /etc | /home | /lib | /lib64 | /media | /mnt | /opt | /proc | /root | /run | /sbin | /srv | /sys | /tmp | /usr | /var | /var/lib | /mnt/dietpi_userdata | "$PREFIX" | "$PREFIX"/* | /etc/* | /usr/* | /proc/* | /sys/* | /dev/* | /run/* | /boot/*)
            die "$what must be a folder of its own, not $path"
            ;;
    esac
}

# The value of KEY in an os-release style file (quotes removed).
file_value() {
    local file=$1 key=$2 line
    line="$(grep -m1 -E "^${key}=" "$file" 2>/dev/null || true)"
    line="${line#*=}"
    line="${line%\"}"
    line="${line#\"}"
    line="${line%\'}"
    line="${line#\'}"
    printf '%s' "$line"
}

# The tesseract language package suffix for a locale such as de_DE.UTF-8.
locale_lang() {
    case "${1%%[_.@]*}" in
        de) echo deu ;; fr) echo fra ;; it) echo ita ;; es) echo spa ;;
        nl) echo nld ;; pt) echo por ;; pl) echo pol ;; sv) echo swe ;;
        da) echo dan ;; fi) echo fin ;; nb | nn | no) echo nor ;;
        cs) echo ces ;; sk) echo slk ;; hu) echo hun ;; ro) echo ron ;;
        tr) echo tur ;; el) echo ell ;; ru) echo rus ;; uk) echo ukr ;;
        ja) echo jpn ;; ko) echo kor ;; zh) echo chi-sim ;;
        *) ;;
    esac
}

main() {
    while (($#)); do
        case "$1" in
            --dry-run) DRY_RUN=1 ;;
            --root) ROOT="${2:?--root needs a directory}"; shift ;;
            --root=*) ROOT="${1#*=}" ;;
            --langs) LANGS="${2:?--langs needs a list}"; shift ;;
            --langs=*) LANGS="${1#*=}" ;;
            --data-dir) DATA_OPT="${2:?--data-dir needs a folder}"; shift ;;
            --data-dir=*) DATA_OPT="${1#*=}" ;;
            --watch-dir) WATCH_OPT="${2:?--watch-dir needs a folder}"; shift ;;
            --watch-dir=*) WATCH_OPT="${1#*=}" ;;
            --port) PORT_OPT="${2:?--port needs a number}"; shift ;;
            --port=*) PORT_OPT="${1#*=}" ;;
            --low-memory) LOW_MEMORY_OPT=1 ;;
            --no-low-memory) LOW_MEMORY_OPT=0 ;;
            --adopt-data-dir) ADOPT=1 ;;
            --no-start) START=0 ;;
            --skip-os-check) SKIP_OS=1 ;;
            -h | --help) usage; exit 0 ;;
            *) die "unknown option $1 (see --help)" ;;
        esac
        shift
    done

    if [[ -n "$ROOT" ]]; then
        ((DRY_RUN)) || die "--root is only for --dry-run"
        [[ -d "$ROOT" ]] || die "--root $ROOT is not a directory"
        ROOT="$(cd -- "$ROOT" && pwd)"
        [[ "$ROOT" != / ]] || die "--root / is not a dry run; leave out --dry-run to install"
        READ_ROOT="$ROOT"
    elif ((DRY_RUN)); then
        # System files are read from the real system, files are written to a
        # fresh folder: a dry run never changes anything outside it.
        ROOT="$(mktemp -d "${TMPDIR:-/tmp}/manualhive-dry-run.XXXXXX")"
    fi
    if ((DRY_RUN)); then
        say "dry run: nothing is installed; files go below $ROOT"
    elif [[ "$(id -u)" != 0 ]]; then
        die "run as root (sudo ./install.sh)"
    fi

    for f in bin/manualhive lib/libpdfium.so manualhive.service.in uninstall.sh ARCH VERSION; do
        [[ -f "$SRC/$f" ]] || die "$SRC/$f is missing; run install.sh from the unpacked release tarball"
    done
    local version tar_arch machine
    version="$(tr -cd 'A-Za-z0-9.+~-' <"$SRC/VERSION")"
    tar_arch="$(tr -cd 'a-z0-9' <"$SRC/ARCH")"

    # --- architecture ----------------------------------------------------
    if command -v dpkg >/dev/null 2>&1; then
        machine="$(dpkg --print-architecture)"
    else
        case "$(uname -m)" in
            x86_64) machine=amd64 ;;
            aarch64 | arm64) machine=arm64 ;;
            armv7l | armv6l) machine=armhf ;;
            *) machine="$(uname -m)" ;;
        esac
    fi
    case "$machine" in
        armhf | armel | i386) die "this system is 32-bit ($machine); Manual Hive needs a 64-bit system (amd64 or arm64)" ;;
    esac
    [[ "$machine" == "$tar_arch" ]] || die "this tarball is for $tar_arch, the system is $machine; download manualhive-$version-linux-$machine.tar.gz"

    # --- operating system ------------------------------------------------
    local os_release id id_like codename
    os_release="$(r /etc/os-release)"
    [[ -r "$os_release" ]] || os_release="$(r /usr/lib/os-release)"
    id="$(file_value "$os_release" ID)"
    id_like="$(file_value "$os_release" ID_LIKE)"
    codename="$(file_value "$os_release" VERSION_CODENAME)"
    if [[ "$id" != debian && " $id_like " != *" debian "* ]] || [[ "$codename" != bookworm && "$codename" != trixie ]]; then
        if ((SKIP_OS)); then
            say "warning: ${id:-unknown} ${codename:-unknown} is untested (Debian bookworm or trixie expected)"
        else
            die "Debian bookworm or trixie (DietPi, Raspberry Pi OS 64-bit) is needed, found ${id:-unknown} ${codename:-unknown}; --skip-os-check to try anyway"
        fi
    fi
    local dietpi=0
    if [[ -d "$(r /mnt/dietpi_userdata)" ]]; then
        dietpi=1
    fi

    # --- previous settings (upgrade) --------------------------------------
    local env_path old_data old_watch old_port
    env_path="$(r "$ENV_FILE")"
    old_data="$(file_value "$env_path" MANUALHIVE_DATA)"
    old_watch="$(file_value "$env_path" MANUALHIVE_WATCH_DIR)"
    old_port="$(file_value "$env_path" MANUALHIVE_PORT)"

    local data watch port
    if [[ -n "$DATA_OPT" ]]; then
        data="${DATA_OPT%/}"
    elif [[ -n "$old_data" ]]; then
        data="$old_data"
    elif ((dietpi)); then
        data=/mnt/dietpi_userdata/manualhive
    else
        data=/var/lib/manualhive
    fi
    check_path "the data folder" "$data"
    if [[ "$WATCH_OPT" == none ]]; then
        watch=""
    elif [[ -n "$WATCH_OPT" ]]; then
        watch="${WATCH_OPT%/}"
    else
        watch="$old_watch"
    fi
    if [[ -n "$watch" ]]; then
        check_path "the watch folder" "$watch"
        case "$watch/" in "$data"/*) die "the watch folder must not be inside the data folder $data" ;; esac
        case "$data/" in "$watch"/*) die "the watch folder must not contain the data folder $data" ;; esac
    fi
    # An existing folder that is not ours is only taken over on request.
    local data_now
    data_now="$(r "$data")"
    if [[ -L "$data_now" ]]; then
        die "the data folder $data is a symlink; give the real folder with --data-dir"
    fi
    # The same for the watch folder, before anything is laid out.
    if [[ -n "$watch" && -L "$(r "$watch")" ]]; then
        die "the watch folder $watch is a symlink; give the real folder with --watch-dir"
    fi
    local adopt_contents=0
    if [[ "$data" != "$old_data" && -d "$data_now" && -n "$(ls -A -- "$data_now" 2>/dev/null || true)" ]]; then
        local data_owner
        data_owner="$(stat -c %U -- "$data_now")"
        if [[ "$data_owner" != "$USER_NAME" ]]; then
            if ((ADOPT == 0)); then
                die "the data folder $data already exists, is not empty and belongs to $data_owner, not $USER_NAME; choose another --data-dir, or pass --adopt-data-dir to hand it and its contents to $USER_NAME"
            fi
            adopt_contents=1
        fi
    fi
    port="${PORT_OPT:-${old_port:-$DEFAULT_PORT}}"
    if ! [[ "$port" =~ ^[0-9]{1,5}$ ]] || ((10#$port < 1 || 10#$port > 65535)); then
        die "--port must be 1..65535 (got \"$port\")"
    fi
    port=$((10#$port))
    if ((port < 1024)); then
        die "--port $port: ports below 1024 need privileges the service does not have; use a port from 1024 up and a reverse proxy (e.g. Caddy or nginx) for 80/443"
    fi

    # --- memory ------------------------------------------------------------
    local mem_kib low_memory
    mem_kib="$(awk '/^MemTotal:/ {print $2; exit}' "$(r /proc/meminfo)" 2>/dev/null || true)"
    [[ "$mem_kib" =~ ^[0-9]+$ ]] || mem_kib=0
    if [[ -n "$LOW_MEMORY_OPT" ]]; then
        low_memory=$LOW_MEMORY_OPT
    elif ((mem_kib > 0 && mem_kib < LOW_MEMORY_KIB)); then
        low_memory=1
    else
        low_memory=0
    fi

    # --- OCR languages -----------------------------------------------------
    if [[ -z "$LANGS" ]]; then
        local locale extra
        locale="$(file_value "$(r /etc/default/locale)" LANG)"
        [[ -n "$locale" ]] || locale="${LANG:-}"
        extra="$(locale_lang "$locale")"
        LANGS="eng${extra:+ $extra}"
    fi
    local packages=(ca-certificates tesseract-ocr) lang
    for lang in $LANGS; do
        [[ "$lang" =~ ^[a-z]{3}([_-][a-z]+)*$ ]] || die "--langs: \"$lang\" is not a tesseract language (e.g. eng, deu, chi-sim)"
        packages+=("tesseract-ocr-$lang")
    done

    say "Manual Hive $version ($tar_arch) → $PREFIX"
    say "data folder: $data${watch:+, watch folder: $watch}, port $port"
    local mem_note=""
    if ((low_memory)); then
        mem_note=" (low-memory settings)"
    fi
    say "memory: $((mem_kib / 1024)) MiB$mem_note"
    say "OCR languages: $LANGS"

    # --- packages ----------------------------------------------------------
    run apt-get update
    run env DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends "${packages[@]}"

    # --- system user -------------------------------------------------------
    if ((DRY_RUN)) || ! getent passwd "$USER_NAME" >/dev/null; then
        run useradd --system --user-group --home-dir "$data" --no-create-home \
            --shell /usr/sbin/nologin --comment "Manual Hive" "$USER_NAME"
    fi

    # --- program files (replaced by rename: a running server keeps its
    # files until the restart below) -------------------------------------
    fs mkdir -p "$(p "$PREFIX/bin")" "$(p "$PREFIX/lib")" "$(p "$ETC_DIR")" "$(p "$UNIT_DIR")"
    fs install -m 0755 "$SRC/bin/manualhive" "$(p "$PREFIX/bin/manualhive.new")"
    fs mv -f "$(p "$PREFIX/bin/manualhive.new")" "$(p "$PREFIX/bin/manualhive")"
    fs install -m 0644 "$SRC/lib/libpdfium.so" "$(p "$PREFIX/lib/libpdfium.so.new")"
    fs mv -f "$(p "$PREFIX/lib/libpdfium.so.new")" "$(p "$PREFIX/lib/libpdfium.so")"
    fs install -m 0755 "$SRC/uninstall.sh" "$(p "$PREFIX/uninstall.sh")"
    fs install -m 0644 "$SRC/VERSION" "$(p "$PREFIX/VERSION")"
    fs rm -rf "$(p "$PREFIX/licenses")"
    fs mkdir -p "$(p "$PREFIX/licenses")"
    local f
    for f in LICENSE NOTICE; do
        if [[ -f "$SRC/$f" ]]; then
            fs install -m 0644 "$SRC/$f" "$(p "$PREFIX/licenses/$f")"
        fi
    done
    if [[ -d "$SRC/licenses" ]]; then
        fs cp -R "$SRC/licenses/." "$(p "$PREFIX/licenses/")"
    fi

    # --- data and watch folders --------------------------------------------
    local created_watch=0
    fs mkdir -p "$(p "$data")"
    # Checked after mkdir, right before the folder is changed: a symlink
    # (planted or swapped in) is never followed by chown or chmod.
    if [[ -L "$(p "$data")" || ! -d "$(p "$data")" ]]; then
        die "the data folder $data must be a real folder, not a symlink"
    fi
    if [[ -n "$watch" && ! -d "$(p "$watch")" ]]; then
        fs mkdir -p "$(p "$watch")"
        created_watch=1
    fi
    if [[ -n "$watch" && -L "$(p "$watch")" ]]; then
        die "the watch folder $watch must be a real folder, not a symlink"
    fi
    # Only the data folder itself (the server owns what it creates inside)
    # and a watch folder created here; -h: never follow a symlink.
    run chown -h "$USER_NAME:$USER_NAME" "$(p "$data")"
    if ((adopt_contents)); then
        # --adopt-data-dir: the contents too, without following symlinks,
        # leaving the file system or touching hard-linked files.
        run find "$(p "$data")" -xdev -mindepth 1 \( -type d -o -links 1 \) \
            -execdir chown -h "$USER_NAME:$USER_NAME" {} +
    fi
    fs chmod 0700 "$(p "$data")"
    if ((created_watch)); then
        run chown -h "$USER_NAME:$USER_NAME" "$(p "$watch")"
    elif [[ -n "$watch" ]]; then
        say "the watch folder $watch exists: make sure user $USER_NAME can read and write it"
    fi

    # --- settings ------------------------------------------------------------
    local tmp_env
    tmp_env="$(mktemp "$(p "$ETC_DIR")/.manualhive.env.XXXXXX")"
    {
        echo "# Manual Hive settings, read by manualhive.service. After a change:"
        echo "#   systemctl restart manualhive"
        echo "# Managed by install.sh (re-run it with --data-dir, --watch-dir or --port"
        echo "# to change these):"
        echo "MANUALHIVE_DATA=$data"
        echo "MANUALHIVE_PORT=$port"
        echo "MANUALHIVE_PDFIUM=$PREFIX/lib/libpdfium.so"
        if [[ -n "$watch" ]]; then
            echo "MANUALHIVE_WATCH_DIR=$watch"
        fi
        echo "# Your settings (kept on upgrade; see \`$PREFIX/bin/manualhive --help\`):"
        if [[ -f "$env_path" ]]; then
            awk '
                /^# Your settings/ { mine = 1; next }
                mine && !/^(MANUALHIVE_DATA|MANUALHIVE_PORT|MANUALHIVE_PDFIUM|MANUALHIVE_WATCH_DIR)=/
            ' "$env_path"
        else
            echo "MANUALHIVE_BIND=0.0.0.0"
            if ((low_memory)); then
                echo "# Low-memory board (less than 2 GiB of RAM): one OCR run, one web-page"
                echo "# sanitiser with 256 MiB and one page render at a time."
                echo "MANUALHIVE_INGEST_WORKERS=1"
                echo "MANUALHIVE_SANITIZE_CHILDREN=1"
                echo "MANUALHIVE_SANITIZE_MEMORY_MB=256"
                echo "MANUALHIVE_RENDER_CONCURRENCY=1"
            fi
        fi
    } >"$tmp_env"
    fs chmod 0640 "$tmp_env"
    run chown root:"$USER_NAME" "$tmp_env"
    fs mv -f "$tmp_env" "$(p "$ENV_FILE")"

    # --- systemd unit ----------------------------------------------------
    local protect_home=yes rw="$data"
    if [[ -n "$watch" ]]; then
        rw="$data $watch"
    fi
    case "$data/ $watch/" in
        */home/* | */root/*) protect_home=read-only ;;
    esac
    local tmp_unit
    tmp_unit="$(mktemp "$(p "$UNIT_DIR")/.manualhive.service.XXXXXX")"
    # Folders on mounted drives (USB disks, network shares under /mnt or
    # /media): start only once they are mounted.
    local mounts="" dir
    for dir in "$data" "$watch"; do
        case "$dir" in
            /mnt/?* | /media/?*) mounts="${mounts:+$mounts }$dir" ;;
        esac
    done
    local mounts_edit="s|@REQUIRES_MOUNTS@|$mounts|g"
    if [[ -z "$mounts" ]]; then
        mounts_edit='/@REQUIRES_MOUNTS@/d'
    fi
    sed -e "s|@DATA_DIR@|$data|g" \
        -e "s|@READ_WRITE_PATHS@|$rw|g" \
        -e "s|@PROTECT_HOME@|$protect_home|g" \
        -e "$mounts_edit" \
        "$SRC/manualhive.service.in" >"$tmp_unit"
    fs chmod 0644 "$tmp_unit"
    fs mv -f "$tmp_unit" "$(p "$UNIT_FILE")"

    if ((DRY_RUN == 0)) && [[ ! -d /run/systemd/system ]]; then
        say "systemd is not running: start the server with $PREFIX/bin/manualhive serve (as $USER_NAME, with $ENV_FILE)"
        return 0
    fi
    run systemctl daemon-reload
    run systemctl enable manualhive.service
    if ((START)); then
        run systemctl restart manualhive.service
    fi
    if ((DRY_RUN)); then
        # Nothing was installed: say what a real run would do.
        if ((START)); then
            say "would install and start Manual Hive $version on port $port"
        else
            say "would install Manual Hive $version; start it with: systemctl start manualhive"
        fi
    elif ((START)); then
        local ip
        ip="$(hostname -I 2>/dev/null | awk '{print $1}')"
        say "Manual Hive $version runs at http://${ip:-<this machine>}:$port/"
    else
        say "installed; start it with: systemctl start manualhive"
    fi
    say "update: unpack a newer tarball and run its install.sh (data and settings are kept)"
    say "uninstall: $PREFIX/uninstall.sh (keeps the data unless --purge)"
}

main "$@"
