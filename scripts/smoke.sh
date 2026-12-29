#!/usr/bin/env bash
# Starts the manualhive binary on a free port with a temp data dir and checks the
# HTTP surface: health JSON, SPA shell, SPA fallback, JSON 404 under /api,
# security headers and the OpenAPI document.
# Usage: scripts/smoke.sh [path/to/manualhive]   (default: target/debug/manualhive)
#        SMOKE_URL=http://host:port scripts/smoke.sh   (check a running server)
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BIN="${1:-$ROOT/target/debug/manualhive}"
DATA="$(mktemp -d)"
if [[ -n "${SMOKE_URL:-}" ]]; then
  trap 'rm -rf "$DATA"' EXIT
  BASE="${SMOKE_URL%/}"
else
  [[ -x "$BIN" ]] || { echo "smoke: $BIN not found (run cargo build first)" >&2; exit 1; }
  OUT="$DATA/stdout"
  MANUALHIVE_PORT=0 MANUALHIVE_BIND=127.0.0.1 MANUALHIVE_DATA="$DATA/data" RUST_LOG=warn \
    "$BIN" >"$OUT" &
  PID=$!
  trap 'kill $PID 2>/dev/null || true; wait $PID 2>/dev/null || true; rm -rf "$DATA"' EXIT
  for _ in $(seq 1 100); do
    grep -q 'listening on' "$OUT" 2>/dev/null && break
    sleep 0.1
  done
  ADDR="$(sed -n 's/^manualhive listening on //p' "$OUT")"
  [[ -n "$ADDR" ]] || { echo "smoke: server did not start" >&2; exit 1; }
  BASE="http://localhost:${ADDR##*:}"
fi
echo "smoke: server at $BASE"

fail() { echo "smoke: FAIL: $*" >&2; exit 1; }

health="$(curl -sf "$BASE/api/health")" || fail "/api/health"
grep -q '"status":"ok"' <<<"$health" || fail "health status: $health"
grep -q '"version":"' <<<"$health" || fail "health version: $health"
echo "smoke: /api/health -> $health"

root="$(curl -sf "$BASE/")" || fail "/"
grep -qi '<!doctype html>' <<<"$root" || fail "/ is not HTML"
echo "smoke: / -> SPA HTML"

deep="$(curl -sf "$BASE/some/client/route")" || fail "/some/client/route"
grep -qi '<!doctype html>' <<<"$deep" || fail "fallback is not HTML"
echo "smoke: /some/client/route -> SPA HTML"

code="$(curl -s -o "$DATA/nope" -w '%{http_code}' "$BASE/api/nope")"
[[ "$code" == "404" ]] || fail "/api/nope returned $code"
grep -q '"error":"not_found"' "$DATA/nope" || fail "/api/nope body is not JSON: $(cat "$DATA/nope")"
echo "smoke: /api/nope -> 404 JSON"

headers="$(curl -sfI "$BASE/")" || fail "HEAD /"
grep -qi '^content-security-policy:.*frame-ancestors' <<<"$headers" || fail "/ has no CSP"
grep -qi '^x-content-type-options: nosniff' <<<"$headers" || fail "/ has no nosniff"
echo "smoke: security headers present"

curl -sf -o "$DATA/openapi.json" "$BASE/api/openapi.json" || fail "/api/openapi.json"
paths="$(grep -o '"/api/[^"]*":' "$DATA/openapi.json" | sort -u | wc -l)"
(( paths > 50 )) || fail "/api/openapi.json documents only $paths API paths"
echo "smoke: /api/openapi.json documents $paths API paths"

if [[ -n "${SMOKE_URL:-}" || -f "$ROOT/web/build/index.html" ]]; then
  grep -q '"./_app/' <<<"$root" || fail "/ does not use relative asset paths"
  grep -q '"../../_app/' <<<"$deep" || fail "fallback paths not adjusted for depth"
  asset="$(grep -o '"\./_app/immutable/[^"]*\.js"' <<<"$root" | head -n1 | tr -d '"' | sed 's#^\./##')"
  curl -sf -o /dev/null "$BASE/$asset" || fail "asset $asset not served"
  curl -sf -o /dev/null "$BASE/sw.js" || fail "service worker not served"
  curl -sf -o /dev/null "$BASE/manifest.webmanifest" || fail "manifest not served"
  echo "smoke: embedded assets served ($asset, sw.js, manifest.webmanifest)"
fi
echo "smoke: OK"
