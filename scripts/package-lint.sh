#!/usr/bin/env bash
# Lints the app-store packages with each store's own tooling. Nothing
# is submitted or published anywhere; the tools are only downloaded (public
# Git repositories at pinned commits) and run locally.
#
#   scripts/package-lint.sh [ha] [umbrel] [yunohost] [unraid]   (default: all)
#
#   ha        Home Assistant app linter (frenck/action-addon-linter, the
#             checks the Supervisor applies) on deploy/home-assistant/manualhive
#             and on the app repository scripts/ha-addon-repo.sh lays out
#   umbrel    the umbrel-apps linter (.tools/lint-apps.mjs) on
#             deploy/umbrel/manualhive, inside a copy of the App Store
#             repository (port conflicts are checked against every app);
#             images are not pulled (the release image does not exist yet)
#   yunohost  YunoHost package_linter on deploy/yunohost (the catalog checks,
#             which fail until the app is in the catalog, are reported but do
#             not fail the run) and the manifest/tests against YunoHost's
#             JSON schemas
#   unraid    xmllint on deploy/unraid/manualhive.xml (Community Applications
#             has no public linter; its required fields are checked by
#             crates/server/tests/distribution.rs)
#
# Needs git, python3 (3.12+), node 22 with npm, xmllint (libxml2-utils).
# Tools are kept in $MANUALHIVE_LINT_CACHE (default
# ~/.cache/manualhive-package-lint); delete it to start over.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
CACHE="${MANUALHIVE_LINT_CACHE:-${XDG_CACHE_HOME:-$HOME/.cache}/manualhive-package-lint}"

# Pinned tool versions (bump deliberately).
HA_LINTER_REPO=https://github.com/frenck/action-addon-linter.git
HA_LINTER_COMMIT=37159a318f70bf883696bcff110cb0804ee39632
UMBREL_REPO=https://github.com/getumbrel/umbrel-apps.git
UMBREL_COMMIT=b5c2a997b7593b2b4cd2468884a0716fc50beafe
YNH_LINTER_REPO=https://github.com/YunoHost/package_linter.git
YNH_LINTER_COMMIT=8d711afdad74f9af0b6a8ae55192475dcf596557
YNH_APPS_REPO=https://github.com/YunoHost/apps.git
YNH_APPS_COMMIT=69716defc8d386f0993f8e834db3e33b8d68a0b1

note() { printf 'package-lint: %s\n' "$*" >&2; }
fail() {
    note "FAILED: $*"
    exit 1
}

# fetch <repo> <commit> <dir> [<sparse path>...]: a shallow checkout of one commit.
fetch() {
    local repo=$1 commit=$2 dir=$3
    shift 3
    if [[ "$(git -C "$dir" rev-parse HEAD 2>/dev/null || true)" == "$commit" ]]; then
        return 0
    fi
    rm -rf "$dir"
    mkdir -p "$dir"
    git -C "$dir" init -q
    if (($#)); then
        git -C "$dir" sparse-checkout set --no-cone "$@"
    fi
    git -C "$dir" fetch -q --depth 1 "$repo" "$commit"
    git -C "$dir" checkout -q FETCH_HEAD
}

# venv <dir> <pip args...>: a virtual environment with the given packages.
venv() {
    local dir=$1
    shift
    if [[ ! -x "$dir/bin/python" ]]; then
        python3 -m venv "$dir"
        "$dir/bin/pip" install -q --disable-pip-version-check "$@"
    fi
}

lint_ha() {
    note "Home Assistant app linter"
    fetch "$HA_LINTER_REPO" "$HA_LINTER_COMMIT" "$CACHE/ha-linter"
    venv "$CACHE/ha-venv" "$CACHE/ha-linter"
    "$CACHE/ha-venv/bin/app-linter" --format text "$ROOT/deploy/home-assistant/manualhive" \
        || fail "deploy/home-assistant/manualhive"
    local repo
    repo="$(mktemp -d)"
    rmdir "$repo"
    "$ROOT/scripts/ha-addon-repo.sh" moritzgloeckl "$repo" >/dev/null
    "$CACHE/ha-venv/bin/app-linter" --format text "$repo/manualhive" \
        || fail "the app repository made by scripts/ha-addon-repo.sh"
    rm -rf "$repo"
}

lint_umbrel() {
    note "Umbrel App Store linter"
    fetch "$UMBREL_REPO" "$UMBREL_COMMIT" "$CACHE/umbrel-apps"
    if [[ ! -d "$CACHE/umbrel-apps/node_modules" ]]; then
        (cd "$CACHE/umbrel-apps" && npm ci --ignore-scripts --silent)
    fi
    local store
    store="$(mktemp -d)"
    # The linter checks one app against the whole store (port conflicts).
    cp -R "$CACHE/umbrel-apps/." "$store/"
    rm -rf "$store/manualhive"
    cp -R "$ROOT/deploy/umbrel/manualhive" "$store/manualhive"
    node "$store/.tools/lint-apps.mjs" --root "$store" manualhive || fail "deploy/umbrel/manualhive"
    rm -rf "$store"
}

lint_yunohost() {
    note "YunoHost package_linter"
    fetch "$YNH_LINTER_REPO" "$YNH_LINTER_COMMIT" "$CACHE/package_linter"
    # (A checkout from before categories.toml was fetched is made again.)
    [[ -f "$CACHE/ynh-apps/categories.toml" ]] || rm -rf "$CACHE/ynh-apps"
    fetch "$YNH_APPS_REPO" "$YNH_APPS_COMMIT" "$CACHE/ynh-apps" schemas categories.toml
    venv "$CACHE/ynh-venv" -r "$CACHE/package_linter/requirements.txt"
    local pkg
    pkg="$(mktemp -d)/manualhive_ynh"
    cp -R "$ROOT/deploy/yunohost" "$pkg"
    # The text report (it exits non-zero for the catalog checks alone).
    (cd "$CACHE/package_linter" && { "$CACHE/ynh-venv/bin/python" package_linter.py "$pkg" || true; })
    # Errors other than the catalog's (the app is not in the catalog until
    # it is submitted) fail the run.
    (cd "$CACHE/package_linter" && "$CACHE/ynh-venv/bin/python" package_linter.py --json "$pkg" 2>/dev/null) \
        | "$CACHE/ynh-venv/bin/python" -I -c '
import json, sys
report = json.load(sys.stdin)
bad = [k for level in ("error", "critical") for k in report.get(level, [])
       if not k.startswith("AppCatalog.")]
if bad:
    sys.exit("package_linter: " + ", ".join(bad))
print("package_linter: no errors apart from the catalog checks")
' || fail "deploy/yunohost (package_linter)"
    "$CACHE/ynh-venv/bin/python" -I - "$CACHE/ynh-apps" "$ROOT/deploy/yunohost" <<'PY' || fail "deploy/yunohost (schemas)"
import json, sys, tomllib
from pathlib import Path
import jsonschema
apps, pkg = Path(sys.argv[1]), Path(sys.argv[2])
schemas = apps / "schemas"
failed = False
for schema, file in (("manifest.v2.schema.json", pkg / "manifest.toml"),
                     ("tests.v1.schema.json", pkg / "tests.toml"),
                     ("apps.toml.schema.json", pkg.parent / "yunohost-catalog-entry.toml")):
    s = json.loads((schemas / schema).read_text())
    data = tomllib.loads(file.read_text())
    file = file.name
    errors = list(jsonschema.validators.validator_for(s)(s).iter_errors(data))
    for e in errors:
        print(f"{file}: {'/'.join(map(str, e.path))}: {e.message}")
    failed |= bool(errors)
    print(f"{file}: {'invalid' if errors else 'valid'} ({schema})")
# The catalog entry's category is one of the catalog's categories.
categories = tomllib.loads((apps / "categories.toml").read_text())
entry = tomllib.loads((pkg.parent / "yunohost-catalog-entry.toml").read_text())["manualhive"]
if entry["category"] not in categories:
    print(f"yunohost-catalog-entry.toml: unknown category {entry['category']}")
    failed = True
else:
    print(f"yunohost-catalog-entry.toml: category {entry['category']} exists in categories.toml")
sys.exit(1 if failed else 0)
PY
    rm -rf "$(dirname "$pkg")"
}

lint_unraid() {
    note "Unraid template (xmllint)"
    xmllint --noout "$ROOT/deploy/unraid/manualhive.xml" || fail "deploy/unraid/manualhive.xml"
}

parts=("$@")
((${#parts[@]})) || parts=(ha umbrel yunohost unraid)
mkdir -p "$CACHE"
for part in "${parts[@]}"; do
    case "$part" in
        ha) lint_ha ;;
        umbrel) lint_umbrel ;;
        yunohost) lint_yunohost ;;
        unraid) lint_unraid ;;
        *) fail "unknown part $part (ha, umbrel, yunohost, unraid)" ;;
    esac
done
note "OK: ${parts[*]}"
