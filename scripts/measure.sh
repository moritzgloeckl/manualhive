#!/usr/bin/env bash
# Idle memory of the server after real work. Starts the release binary
# on a fresh data directory, creates the admin and signs in (argon2 runs
# twice), imports the e2e fixture PDFs through the API, waits until they are
# processed (PDFium, OCR) and searchable, runs a few searches, lets the
# server settle, then prints its resident set size (VmRSS from /proc).
# The background tasks run throughout: the notification scheduler
# and the e-mail poller always do; the watch folder and the source watch
# are switched on, and one fixture arrives through the watch folder.
# With MEASURE_AI=1 it also configures AI as a household would:
# every AI feature on, with a chat, an image and an embedding model on a
# local fake model server (Node: deterministic vectors, schema-valid JSON
# answers, a streamed Ask answer; no real model). It waits until the
# background queue has read and embedded every page, runs a few hybrid
# searches and one Ask question, then measures the idle RSS with AI still
# configured and on (the same limit applies).
# Exits non-zero when it is at or above the limit. The server is stopped on
# any exit.
#
# Usage: scripts/measure.sh [path/to/manualhive]  (default: target/release/manualhive,
#        brought up to date with `cargo build --release` first)
# Environment: MEASURE_LIMIT_MB (default 130 for the plain run, which peaks
#              at about 70 MiB; 150 with MEASURE_SLIM, MEASURE_RECALL or
#              MEASURE_LARGE), MEASURE_SETTLE_S (default 20),
#              MEASURE_AI (default 0), MEASURE_AI_ROUNDS (rounds of hybrid
#              searches, default 1), MEASURE_MCP (default 0: 1 first
#              settles and records the idle RSS and thread count with MCP
#              off, then turns the MCP server on, calls each of its tools,
#              settles again and prints both, off vs on), MEASURE_SLIM
#              (default 0: 1 also imports the 300-page multilingual
#              manual and two image-heavy scanned manuals (incompressible
#              pictures, generated here: about 30 MiB, just under the slim
#              edition's 32 MiB source cap, and about 90 MiB, over it),
#              links them to one device with pinned pages in each,
#              settles, resets the peak (VmHWM via clear_refs), makes the
#              slim edition (English and German, safety pages left
#              out; the 90 MiB scan is left out as too large, the 30 MiB
#              one is imported) and prints the peak RSS during the slim
#              edition; it must stay below the limit). It then makes two
#              more, each with its own peak: two 15 MiB manuals whose pages
#              share one picture, with 12 pins alternating between them,
#              and a 31 MiB manual whose pages all name all its pictures,
#              with one pin (each source must be imported once).
#              MEASURE_RECALL (default 0: 1 starts a local fake CPSC and
#              Safety Gate before the server, with more data than the real
#              ones send: 9 CPSC windows of 350 notices and 52 weekly
#              reports of 120; adds 200 devices, 20 of them named in the
#              notices (about 180 suggestions), turns the recall check on
#              once the fixtures are processed, resets the peak, runs
#              "Check now" and prints the peak RSS of the recall check,
#              which must stay below the limit).
#              MEASURE_LARGE (default 0: 1 is the large import,
#              best run alone: writes a corpus of 20 manuals, 3,000 pages
#              (60 scanned, two with a picture on every other page, about
#              70 MiB; generated here, removed afterwards), starts the
#              server in a memory cgroup of MEASURE_CGROUP_MB (default
#              512, no swap: the share of a 2 GB Raspberry Pi we budget for
#              Manual Hive and its OCR processes, the rest being the
#              system, other services and the page cache; when no writable memory
#              cgroup exists the limit is checked by the server's peak RSS
#              only and a note says so), sets the household languages to
#              English, German and French, imports the corpus through the
#              API, waits until every page is processed and searchable and
#              prints the import time and the peak RSS of the server (must
#              stay below MEASURE_LIMIT_MB) and of the cgroup (server and
#              tesseract, anonymous memory; no OOM kill allowed); then runs
#              up to MEASURE_LOOKUPS (default 200; 178 exist) lookups (codes, scanned
#              error codes, model numbers, phrases): the search, then the
#              top hit's word boxes and thumbnail, as the reader does, and
#              prints their p50/p95/max times and how many codes found
#              their page first; it fails when the p95 of a whole lookup
#              reaches MEASURE_LOOKUP_P95_MS (default 1000) or a code is
#              not found on its page first, or when the server reports
#              other than 3,000 pages. Needs jq. Takes about 3 minutes on 4
#              cores, build included).
# Every run prints the server's thread count next to its idle RSS.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BIN="${1:-$ROOT/target/release/manualhive}"
if [[ "${MEASURE_SLIM:-0}" == "1" || "${MEASURE_RECALL:-0}" == "1" || "${MEASURE_LARGE:-0}" == "1" ]]; then
  LIMIT_MB="${MEASURE_LIMIT_MB:-150}"
else
  LIMIT_MB="${MEASURE_LIMIT_MB:-130}"
fi
SETTLE_S="${MEASURE_SETTLE_S:-20}"
WORK="$(mktemp -d)"
PID=""
FAKE_PID=""
RECALL_PID=""
CG=""
CG_SAMPLER=""

cleanup() {
  if [[ -n "$CG_SAMPLER" ]]; then kill "$CG_SAMPLER" 2>/dev/null || true; fi
  if [[ -n "$FAKE_PID" ]]; then kill "$FAKE_PID" 2>/dev/null || true; fi
  if [[ -n "$RECALL_PID" ]]; then kill "$RECALL_PID" 2>/dev/null || true; fi
  if [[ -n "$PID" ]] && kill -0 "$PID" 2>/dev/null; then
    kill "$PID" 2>/dev/null || true
    for _ in $(seq 1 100); do kill -0 "$PID" 2>/dev/null || break; sleep 0.1; done
    kill -9 "$PID" 2>/dev/null || true
    wait "$PID" 2>/dev/null || true
  fi
  if [[ -n "$CG" && -d "$CG" ]]; then
    # Leftover OCR processes, then the group itself.
    while read -r p; do kill -9 "$p" 2>/dev/null || true; done <"$CG/cgroup.procs" 2>/dev/null || true
    for _ in $(seq 1 50); do rmdir "$CG" 2>/dev/null && break; sleep 0.1; done
  fi
  rm -rf "$WORK"
}
trap cleanup EXIT
trap 'exit 130' INT TERM

fail() { echo "measure: FAIL: $*" >&2; exit 1; }

if [[ $# -eq 0 ]]; then
  # Never measure a stale binary (cargo only rebuilds what changed).
  echo "measure: building the release binary"
  (cd "$ROOT" && cargo build --release --quiet --bin manualhive)
fi
[[ -x "$BIN" ]] || fail "$BIN not found"
[[ -r /proc/self/status ]] || fail "needs Linux /proc"

echo "measure: writing the fixture PDFs"
HEAVY=()
if [[ "${MEASURE_SLIM:-0}" == "1" ]]; then HEAVY=(--heavy); fi
(cd "$ROOT" && cargo run --release --quiet -p manualhive-ingest --example e2e_fixture -- "$WORK/fixtures" "${HEAVY[@]}")

RECALL_ENV=()
if [[ "${MEASURE_RECALL:-0}" == "1" ]]; then
  command -v node >/dev/null || fail "MEASURE_RECALL=1 needs node for the fake recall sources"
  # Fake CPSC and Safety Gate, deterministic, larger than the real feeds.
  node -e '
    const http = require("node:http");
    const fs = require("node:fs");
    const pad = (n) => String(n).padStart(2, "0");
    const iso = (d) => d.toISOString().slice(0, 10);
    const eu = (d, s) => [pad(d.getUTCDate()), pad(d.getUTCMonth() + 1), d.getUTCFullYear()].join(s);
    const day = (k) => new Date(Date.now() - k * 86400000);
    const words = "the recalled product can overheat posing a fire and burn hazard to consumers ".repeat(6);
    const cpsc = (start) => {
      const out = [];
      for (let i = 0; i < 350; i++) {
        const id = start * 1000 + i;
        out.push({
          RecallID: id, RecallNumber: String(id), RecallDate: iso(day(i % 90)) + "T00:00:00",
          Title: "Brand" + (i % 40) + " Recalls Heaters Model HX" + id + " Due to Fire Hazard",
          Description: "This recall involves models HX" + id + " and HX" + (id + 1) +
            (i < 20 ? " and HX" + (1000 + i) : "") + ". " + words,
          URL: "https://www.cpsc.gov/Recalls/x/" + id,
          Products: [{ Name: "Brand" + (i % 40) + " HX" + id + " heaters", Model: "", Description: words }],
          Manufacturers: [{ Name: "Brand" + (i % 40) + " Inc." }], Importers: [], Distributors: [],
          ProductUPCs: [], Hazards: [{ Name: words }], Remedies: [{ Name: words }],
          Images: [{ URL: "https://www.cpsc.gov/x.jpg", Caption: words }]
        });
      }
      return JSON.stringify(out);
    };
    const list = () => {
      let x = "<?xml version=\"1.0\"?><Safety-Gate>";
      for (let w = 0; w < 1000; w++) {
        const id = 20000 + w;
        x += "<weeklyReport><reference>Report-" + w + "</reference><publicationDate>" + eu(day(w * 7 + 1), "/") +
          "</publicationDate><URL>https://ec.europa.eu/x/detail/xml/" + id + "?language=en</URL></weeklyReport>";
      }
      return x + "</Safety-Gate>";
    };
    const detail = (id) => {
      let x = "<?xml version=\"1.0\"?><Safety-Gate>";
      for (let i = 0; i < 120; i++) {
        x += "<notifications><caseNumber>SR/" + id + "/" + i + "</caseNumber><publicationDate>" + eu(day(3), "-") +
          "</publicationDate><reference>https://ec.europa.eu/alert/" + id + i + "</reference><product>Toy</product>" +
          "<brand>Brand" + (i % 40) + "</brand><name>Toy " + i + "</name><type_numberOfModel>TY" + id + i +
          "</type_numberOfModel><barcode>5390946202602</barcode><riskType>Choking</riskType><danger><![CDATA[" + words +
          "]]></danger><measures><![CDATA[Category of measure(s): Recall of the product from end users]]></measures>" +
          "<description><![CDATA[" + words + "]]></description><pictures><picture>https://ec.europa.eu/i/1</picture>" +
          "</pictures></notifications>";
      }
      return x + "</Safety-Gate>";
    };
    const s = http.createServer((req, res) => {
      const u = new URL(req.url, "http://x");
      let body = null, type = "application/xml";
      if (u.pathname === "/cpsc") {
        body = cpsc(Math.floor(Date.parse(u.searchParams.get("LastPublishDateStart")) / 86400000) % 997);
        type = "application/json";
      } else if (u.pathname === "/sg/list/xml/en") body = list();
      else if (u.pathname.startsWith("/sg/detail/xml/")) body = detail(u.pathname.split("/").pop());
      res.writeHead(body ? 200 : 404, { "content-type": type });
      res.end(body || "");
    });
    s.listen(0, "127.0.0.1", () => fs.writeFileSync(process.argv[1], String(s.address().port)));
  ' "$WORK/recall-port" &
  RECALL_PID=$!
  for _ in $(seq 1 100); do [[ -s "$WORK/recall-port" ]] && break; sleep 0.1; done
  [[ -s "$WORK/recall-port" ]] || fail "the fake recall sources did not start"
  RECALL_PORT="$(cat "$WORK/recall-port")"
  RECALL_ENV=(
    "MANUALHIVE_RECALL_CPSC_URL=http://127.0.0.1:$RECALL_PORT/cpsc"
    "MANUALHIVE_RECALL_SAFETY_GATE_URL=http://127.0.0.1:$RECALL_PORT/sg"
  )
fi

LAUNCH=()
if [[ "${MEASURE_LARGE:-0}" == "1" ]]; then
  # Queries are URL-encoded with jq (codes and phrases with non-ASCII letters).
  command -v jq >/dev/null || fail "MEASURE_LARGE=1 needs jq"
  echo "measure: writing the large corpus (20 manuals, 3,000 pages)"
  (cd "$ROOT" && cargo run --release --quiet -p manualhive-ingest --example large_corpus -- "$WORK/large")
  CG_MB="${MEASURE_CGROUP_MB:-512}"
  # A memory cgroup without swap: cgroup v1 (memory controller mounted
  # writable) or v2 (memory delegated to the root's children).
  if [[ -w /sys/fs/cgroup/memory && -f /sys/fs/cgroup/memory/memory.limit_in_bytes ]] \
    && mkdir "/sys/fs/cgroup/memory/manualhive-measure-$$" 2>/dev/null; then
    CG="/sys/fs/cgroup/memory/manualhive-measure-$$"
    echo $(( CG_MB << 20 )) >"$CG/memory.limit_in_bytes"
    echo $(( CG_MB << 20 )) >"$CG/memory.memsw.limit_in_bytes" 2>/dev/null || true
    CG_ANON="total_rss"
  elif [[ -f /sys/fs/cgroup/cgroup.subtree_control ]] \
    && grep -qw memory /sys/fs/cgroup/cgroup.subtree_control \
    && mkdir "/sys/fs/cgroup/manualhive-measure-$$" 2>/dev/null; then
    CG="/sys/fs/cgroup/manualhive-measure-$$"
    echo $(( CG_MB << 20 )) >"$CG/memory.max"
    echo 0 >"$CG/memory.swap.max" 2>/dev/null || true
    CG_ANON="anon"
  fi
  if [[ -n "$CG" ]]; then
    echo "measure: memory cgroup $CG: limit ${CG_MB} MiB, no swap"
    # The shell joins the group, then becomes the server (same PID).
    # shellcheck disable=SC2016 # expanded by that shell
    LAUNCH=(sh -c 'echo $$ >"$0/cgroup.procs" && exec "$@"' "$CG")
  else
    echo "measure: note: no writable memory cgroup here; the limit is checked by the server's peak RSS only"
  fi
fi

# Run from the repository root so a dev checkout's PDFium in .deps/ is found.
cd "$ROOT"
env "${RECALL_ENV[@]}" MANUALHIVE_PORT=0 MANUALHIVE_BIND=127.0.0.1 MANUALHIVE_DATA="$WORK/data" RUST_LOG=warn \
  "${LAUNCH[@]}" "$BIN" serve >"$WORK/stdout" 2>"$WORK/stderr" &
PID=$!
for _ in $(seq 1 100); do
  grep -q 'listening on' "$WORK/stdout" 2>/dev/null && break
  kill -0 "$PID" 2>/dev/null || fail "server exited: $(cat "$WORK/stderr")"
  sleep 0.1
done
ADDR="$(sed -n 's/^manualhive listening on //p' "$WORK/stdout")"
[[ -n "$ADDR" ]] || fail "server did not start"
BASE="http://$ADDR"
JAR="$WORK/cookies"
api() { curl -sf -b "$JAR" -c "$JAR" -H 'X-ManualHive-CSRF: 1' "$@"; }
rss_kb() { awk '/^VmRSS:/ {print $2}' "/proc/$PID/status"; }
hwm_kb() { awk '/^VmHWM:/ {print $2}' "/proc/$PID/status"; }
threads() { awk '/^Threads:/ {print $2}' "/proc/$PID/status"; }
mib() { awk -v k="$1" 'BEGIN { printf "%.1f", k / 1024 }'; }

echo "measure: server pid $PID at $BASE, RSS at start $(( $(rss_kb) / 1024 )) MiB"

# First run, then a real sign-in (argon2: ~19 MiB per hash).
api -H 'Content-Type: application/json' \
  -d '{"username":"admin","password":"measure password 1","languages":["en"]}' \
  "$BASE/api/setup" >/dev/null || fail "setup"
api -X POST "$BASE/api/auth/logout" >/dev/null || fail "logout"
api -H 'Content-Type: application/json' \
  -d '{"username":"admin","password":"measure password 1"}' \
  "$BASE/api/auth/login" >/dev/null || fail "login"

# Switch on the watch folder (default: <data>/inbox-drop, polled every
# 10 s) and the source watch's scheduler, next to the always-running
# notification scheduler and e-mail poller.
api -X PUT -H 'Content-Type: application/json' -d '{"enabled":true,"config":{}}' \
  "$BASE/api/import/sources/watch" >/dev/null || fail "watch folder"
api -X PUT -H 'Content-Type: application/json' -d '{"features":{"link_check":true}}' \
  "$BASE/api/settings/outbound" >/dev/null || fail "source watch switch"

fixtures=("$WORK"/fixtures/*.pdf)
watched="${fixtures[-1]}"
for f in "${fixtures[@]:0:${#fixtures[@]}-1}"; do
  out="$(api -F "file=@$f;type=application/pdf" "$BASE/api/documents")" || fail "upload $f"
  id="$(grep -o '"id":[0-9]*' <<<"$out" | head -n1 | cut -d: -f2)"
  [[ -n "$id" ]] || fail "no document id in $out"
done
# The last fixture goes through the watch folder.
mkdir -p "$WORK/data/inbox-drop"
cp "$watched" "$WORK/data/inbox-drop/.measure.tmp"
mv "$WORK/data/inbox-drop/.measure.tmp" "$WORK/data/inbox-drop/$(basename "$watched")"
for _ in $(seq 1 300); do
  [[ -e "$WORK/data/inbox-drop/processed/$(basename "$watched")" ]] && break
  sleep 0.2
done
[[ -e "$WORK/data/inbox-drop/processed/$(basename "$watched")" ]] \
  || fail "the watch folder did not import $(basename "$watched")"
mapfile -t ids < <(api "$BASE/api/documents" | grep -o '"id":[0-9]*,"space_id"' | grep -o '[0-9]*')
(( ${#ids[@]} == ${#fixtures[@]} )) || fail "expected ${#fixtures[@]} documents, found ${#ids[@]}"
echo "measure: imported ${#ids[@]} documents (${ids[*]}), one through the watch folder"

for id in "${ids[@]}"; do
  for _ in $(seq 1 600); do
    st="$(api "$BASE/api/documents/$id/status")"
    grep -q '"status":"ready"' <<<"$st" && break
    grep -q '"status":"failed"' <<<"$st" && fail "document $id failed: $st"
    sleep 0.2
  done
  grep -q '"status":"ready"' <<<"$st" || fail "document $id not processed in time: $st"
  grep -q '"pdfium_available":true' <<<"$st" || fail "PDFium is not available to the server"
done
# Searchable, including the OCR'd scan page (F05) and the error table (E2).
for q in descale F05 E2; do
  for _ in $(seq 1 300); do
    r="$(api "$BASE/api/search?q=$q")"
    grep -q '"indexing":false' <<<"$r" && grep -q '"page":' <<<"$r" && break
    sleep 0.2
  done
  grep -q '"page":' <<<"$r" || fail "search for $q found nothing: $r"
done
echo "measure: processed and indexed; RSS $(( $(rss_kb) / 1024 )) MiB"

if [[ "${MEASURE_AI:-0}" == "1" ]]; then
  command -v node >/dev/null || fail "MEASURE_AI=1 needs node for the fake model server"
  sleep "$SETTLE_S"
  echo "measure: idle RSS before AI: $(awk -v k="$(rss_kb)" 'BEGIN { printf "%.1f", k / 1024 }') MiB"
  # A fake OpenAI-compatible model server: deterministic embeddings and
  # schema-valid, empty-ish JSON answers for every background feature (so
  # the queue drains), a streamed one-sentence answer for Ask.
  node -e '
    const http = require("node:http");
    const fs = require("node:fs");
    const vec = (t) => {
      const v = new Array(768).fill(0);
      for (const w of t.toLowerCase().split(/[^a-z0-9]+/)) {
        if (!w) continue;
        let h = 7;
        for (const c of w) h = (h * 31 + c.charCodeAt(0)) % 1000003;
        v[h % 768] += 1;
      }
      return v;
    };
    const answer = (p) => {
      const f = p.response_format && p.response_format.json_schema;
      const name = f && f.name;
      if (name === "page_text") {
        const langs = f.schema.properties.languages.items.properties.lang.enum;
        return { languages: langs.map((lang) => ({ lang, summary: "About this page.", keywords: [], questions: [] })) };
      }
      if (name === "document_outline") return { sections: [] };
      if (name === "figure_text") return { description: "A picture.", labels: [], legend: [] };
      if (name === "document_fields") return { brand: "", model: "", device_type: "", doc_type: "" };
      if (name === "nameplate_fields") return { brand: "", model: "", device_type: "", serial: "" };
      if (name === "structured_items") return { codes: [], tasks: [], parts: [] };
      if (name === "cheat_sheet_functions") return { functions: [] };
      return "OK";
    };
    const s = http.createServer((req, res) => {
      let b = "";
      req.on("data", (c) => (b += c));
      req.on("end", () => {
        const p = JSON.parse(b || "{}");
        const json = (v) => {
          res.writeHead(200, { "content-type": "application/json" });
          res.end(JSON.stringify(v));
        };
        if (req.url === "/v1/models") {
          return json({ object: "list", data: [{ id: "fake-4b", object: "model" }, { id: "fake-768", object: "model" }] });
        }
        if (req.url === "/v1/chat/completions" && p.stream) {
          res.writeHead(200, { "content-type": "text/event-stream" });
          const send = (v) => res.write("data: " + JSON.stringify(v) + "\n\n");
          send({ model: p.model, choices: [{ index: 0, delta: { content: "See the manual [1]." } }] });
          send({ model: p.model, choices: [{ index: 0, delta: {}, finish_reason: "stop" }] });
          return res.end("data: [DONE]\n\n");
        }
        if (req.url === "/v1/chat/completions") {
          const a = answer(p);
          return json({ id: "c", object: "chat.completion", model: p.model,
            choices: [{ index: 0, finish_reason: "stop",
              message: { role: "assistant", content: typeof a === "string" ? a : JSON.stringify(a) } }],
            usage: { prompt_tokens: 10, completion_tokens: 5 } });
        }
        const input = p.input || [];
        json({ object: "list", model: p.model,
          data: input.map((t, index) => ({ object: "embedding", index, embedding: vec(t) })),
          usage: { prompt_tokens: 1 } });
      });
    });
    s.listen(0, "127.0.0.1", () => fs.writeFileSync(process.argv[1], String(s.address().port)));
  ' "$WORK/fake.port" &
  FAKE_PID=$!
  for _ in $(seq 1 50); do [[ -s "$WORK/fake.port" ]] && break; sleep 0.1; done
  [[ -s "$WORK/fake.port" ]] || fail "the fake model server did not start"
  out="$(api -H 'Content-Type: application/json' \
    -d "{\"kind\":\"openai\",\"name\":\"Fake\",\"base_url\":\"http://127.0.0.1:$(cat "$WORK/fake.port")\"}" \
    "$BASE/api/ai/providers")" || fail "AI provider"
  pid_ai="$(grep -o '"id":[0-9]*' <<<"$out" | head -n1 | cut -d: -f2)"
  # AI configured as a household would: every feature on, a chat, an image
  # and an embedding model.
  features='{"ingest":true,"embeddings":true,"ask":true,"smart_import":true,"extraction":true,"cheat_sheets":true}'
  roles="{\"chat\":{\"provider_id\":$pid_ai,\"model\":\"fake-4b\"},\"vision\":{\"provider_id\":$pid_ai,\"model\":\"fake-4b\"},\"embedding\":{\"provider_id\":$pid_ai,\"model\":\"fake-768\"}}"
  api -X PUT -H 'Content-Type: application/json' \
    -d "{\"enabled\":true,\"features\":$features,\"roles\":$roles}" \
    "$BASE/api/settings/ai" >/dev/null || fail "AI settings"
  # Wait until the background queue has read and embedded everything: every
  # page embedded, no job queued or running.
  for _ in $(seq 1 900); do
    q="$(api "$BASE/api/ai/queue")"
    chunks="$(grep -o '"chunks":[0-9]*' <<<"$q" | cut -d: -f2)"
    embedded="$(grep -o '"embedded":[0-9]*' <<<"$q" | cut -d: -f2)"
    queued="$(grep -o '"queued":[0-9]*' <<<"$q" | head -n1 | cut -d: -f2)"
    running="$(grep -o '"running":[0-9]*' <<<"$q" | head -n1 | cut -d: -f2)"
    done_jobs="$(grep -o '"done":[0-9]*' <<<"$q" | head -n1 | cut -d: -f2)"
    [[ -n "$chunks" && "$chunks" -gt 0 && "$chunks" == "$embedded" \
      && "$queued" == 0 && "$running" == 0 && "${done_jobs:-0}" -gt 0 ]] && break
    sleep 0.2
  done
  [[ -n "$chunks" && "$chunks" -gt 0 && "$chunks" == "$embedded" && "$queued" == 0 \
    && "$running" == 0 ]] || fail "the AI queue did not finish: $q"
  # Hybrid searches (no digits, so not text-only); a word made of
  # letters from the round number keeps them out of the query cache.
  for i in $(seq 1 "${MEASURE_AI_ROUNDS:-1}"); do
    w="$(printf '%x' "$i" | tr 0-9 g-p)"
    for q in "water+does+not+drain" "how+to+clean+the+filter" descale; do
      api "$BASE/api/search?q=$q+$w" >/dev/null || fail "hybrid search $q"
    done
  done
  # One Ask question, read to the end of its stream.
  api -N -H 'Content-Type: application/json' -d '{"question":"How do I clean the filter?"}' \
    "$BASE/api/ask" | grep -q '^event: done' || fail "Ask did not answer"
  echo "measure: AI read ${done_jobs} jobs, embedded $embedded passages (768 dims), searched and answered; RSS $(( $(rss_kb) / 1024 )) MiB"
  echo "measure: AI stays configured and on; now idle"
fi

if [[ "${MEASURE_MCP:-0}" == "1" ]]; then
  # Idle with MCP off (the default): the baseline for "MCP costs nothing
  # while off" (no task, no allocation beyond the route itself).
  echo "measure: settling for ${SETTLE_S}s with MCP off"
  sleep "$SETTLE_S"
  OFF_RSS_KB="$(rss_kb)"
  OFF_THREADS="$(threads)"
  echo "measure: idle with MCP off: RSS $(mib "$OFF_RSS_KB") MiB, $OFF_THREADS threads"
  # The MCP server on, with an MCP token and one call of each tool.
  api -X PUT -H 'Content-Type: application/json' -d '{"enabled":true,"lan_no_auth":false}' \
    "$BASE/api/settings/mcp" >/dev/null || fail "could not turn MCP on"
  MCP_TOKEN="$(api -H 'Content-Type: application/json' -d '{"name":"measure","scope":"mcp"}' \
    "$BASE/api/tokens" | sed -E 's/.*"token":"([^"]+)".*/\1/')"
  mcp() {
    curl -sf -H "Authorization: Bearer $MCP_TOKEN" -H 'Content-Type: application/json' \
      -H 'Accept: application/json, text/event-stream' \
      -d "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"$1\",\"params\":$2}" "$BASE/mcp"
  }
  mcp tools/list '{}' | grep -q '"lookup_code"' || fail "MCP tools/list"
  for call in '"search_manuals","arguments":{"query":"descale"}' \
              '"lookup_code","arguments":{"code":"E24"}' \
              '"list_devices","arguments":{}' \
              '"device_facts","arguments":{"device":"1"}'; do
    mcp tools/call "{\"name\":$call}" | grep -q '"result"' || fail "MCP call $call"
  done
  echo "measure: MCP on, every tool called; RSS $(( $(rss_kb) / 1024 )) MiB"
fi

PRE_HWM_KB=0
if [[ "${MEASURE_SLIM:-0}" == "1" ]]; then
  api -X PUT -H 'Content-Type: application/json' -d '{"languages":["en","de"]}' \
    "$BASE/api/settings/languages" >/dev/null || fail "household languages"
  # Imports slim fixture $1 as a manual titled $2; prints its id.
  slim_import() {
    local pdf="$WORK/fixtures/slim/$1" out doc st
    [[ -s "$pdf" ]] || fail "the slim fixture $1 is missing"
    out="$(api -F "file=@$pdf;type=application/pdf" "$BASE/api/documents")" || fail "upload $1"
    doc="$(grep -o '"id":[0-9]*' <<<"$out" | head -n1 | cut -d: -f2)"
    for _ in $(seq 1 1500); do
      st="$(api "$BASE/api/documents/$doc/status")"
      grep -q '"status":"ready"' <<<"$st" && break
      grep -q '"status":"failed"' <<<"$st" && fail "$1 failed: $st"
      sleep 0.2
    done
    grep -q '"status":"ready"' <<<"$st" || fail "$1 not processed in time: $st"
    api -X PUT -H 'Content-Type: application/json' \
      -d "{\"title\":\"$2\",\"doc_type\":\"manual\"}" \
      "$BASE/api/documents/$doc" >/dev/null || fail "type of $1"
    echo "$doc"
  }
  # Makes the slim edition of device $1 with options $2, downloads it and
  # checks the peak RSS (reset first, so it covers this slim edition
  # only); leaves the final status in $st, prints what $3 names it.
  slim_run() {
    local out job hwm
    # Reset the peak (Linux >= 4.0) so it covers the slim edition only.
    echo 5 >"/proc/$PID/clear_refs" || fail "cannot reset the peak RSS"
    out="$(api -H 'Content-Type: application/json' -d "$2" \
      "$BASE/api/devices/$1/slim")" || fail "start the slim edition ($3)"
    job="$(sed -E 's/.*"id":"([0-9a-f]+)".*/\1/' <<<"$out")"
    for _ in $(seq 1 600); do
      st="$(api "$BASE/api/slim/$job")"
      grep -q '"state":"running"' <<<"$st" || break
      sleep 0.1
    done
    grep -q '"state":"done"' <<<"$st" || fail "slim edition ($3): $st"
    api -o "$WORK/slim.pdf" "$BASE/api/slim/$job/file" || fail "download the slim edition ($3)"
    hwm="$(hwm_kb)"
    echo "measure: slim edition ($3): $(grep -o '"total_pages":[0-9]*' <<<"$st" | cut -d: -f2) pages," \
      "$(( $(stat -c %s "$WORK/slim.pdf") / 1024 )) KiB"
    echo "measure: peak RSS during the slim edition ($3) $(mib "$hwm") MiB (limit ${LIMIT_MB} MiB)"
    if (( hwm >= LIMIT_MB * 1024 )); then
      fail "peak RSS during the slim edition ($3) $(mib "$hwm") MiB is not below ${LIMIT_MB} MiB"
    fi
  }
  # Makes device $1 with documents $2 (ids) and pins $3 (doc:page); prints its id.
  slim_device() {
    local out dev doc pin
    out="$(api -H 'Content-Type: application/json' -d "{\"name\":\"$1\"}" \
      "$BASE/api/devices")" || fail "slim device $1"
    dev="$(grep -o '"id":[0-9]*' <<<"$out" | head -n1 | cut -d: -f2)"
    for doc in $2; do
      api -X PUT "$BASE/api/devices/$dev/documents/$doc" >/dev/null || fail "link document $doc"
    done
    for pin in $3; do
      api -H 'Content-Type: application/json' \
        -d "{\"document_id\":${pin%%:*},\"page_no\":${pin##*:},\"title\":\"Page ${pin##*:}\"}" \
        "$BASE/api/devices/$dev/pins" >/dev/null || fail "pin $pin"
    done
    echo "$dev"
  }
  slim_doc="$(slim_import wm-3000-multilingual.pdf "WM-3000 manual")"
  near_doc="$(slim_import scan-near-cap.pdf "Scanned manual (30 MiB)")"
  over_doc="$(slim_import scan-over-cap.pdf "Scanned manual (90 MiB)")"
  shared_a="$(slim_import shared-a.pdf "Dryer manual (shared picture)")"
  shared_b="$(slim_import shared-b.pdf "Condenser manual (shared picture)")"
  shared_all="$(slim_import shared-all.pdf "Dishwasher manual (shared pictures)")"
  slim_dev="$(slim_device "Washing machine" "$slim_doc $near_doc $over_doc" \
    "$slim_doc:150 $slim_doc:30 $slim_doc:5 $near_doc:4 $over_doc:3")"
  # Twelve pins alternating between two documents that share a picture
  # across their pages: each document must be imported once, not per pin.
  alternating=""
  for n in 1 2 3 4 5 6; do alternating+=" $shared_a:$((2 * n)) $shared_b:$((2 * n - 1))"; done
  shared_dev="$(slim_device "Tumble dryer" "$shared_a $shared_b" "$alternating")"
  all_dev="$(slim_device "Dishwasher" "$shared_all" "$shared_all:7")"
  near_mib=$(( $(stat -c %s "$WORK/fixtures/slim/scan-near-cap.pdf") >> 20 ))
  over_mib=$(( $(stat -c %s "$WORK/fixtures/slim/scan-over-cap.pdf") >> 20 ))
  echo "measure: slim fixtures imported (300 pages; scans of $near_mib and $over_mib MiB;" \
    "two 15 MiB and one 31 MiB with shared pictures); settling for ${SETTLE_S}s"
  sleep "$SETTLE_S"
  PRE_HWM_KB="$(hwm_kb)"
  echo "measure: idle RSS before the slim edition $(mib "$(rss_kb)") MiB (peak so far $(mib "$PRE_HWM_KB") MiB)"
  slim_run "$slim_dev" '{"leave_out_safety":true}' "300 pages, 30 MiB scan, 90 MiB left out"
  # (serde_json writes keys in alphabetical order)
  grep -q "\"document_id\":$over_doc,\"pinned_pages\":1,\"reason\":\"too_large\"" <<<"$st" \
    || fail "the 90 MiB scan was not left out as too large: $st"
  grep -q "\"document_id\":$near_doc,\"kept\":10," <<<"$st" \
    || fail "the 30 MiB scan is not in the slim edition: $st"
  slim_run "$shared_dev" '{}' "two 15 MiB shared-picture manuals, 12 alternating pins"
  for doc in "$shared_a" "$shared_b"; do
    grep -q "\"document_id\":$doc,\"kept\":12," <<<"$st" \
      || fail "shared-picture manual $doc is not whole in the slim edition: $st"
  done
  slim_run "$all_dev" '{}' "31 MiB manual sharing its pictures, one pin"
  grep -q "\"document_id\":$shared_all,\"kept\":10," <<<"$st" \
    || fail "the 31 MiB manual is not whole in the slim edition: $st"
fi

if [[ "${MEASURE_RECALL:-0}" == "1" ]]; then
  for n in $(seq 1 200); do
    api -H 'Content-Type: application/json' \
      -d "{\"name\":\"Device $n\",\"brand\":\"Brand$(( n % 40 ))\",\"model\":\"HX$(( 1000 + n % 200 ))\"}" \
      "$BASE/api/devices" >/dev/null || fail "device $n"
  done
  sleep "$SETTLE_S"
  RECALL_PRE_KB="$(hwm_kb)"
  echo "measure: idle RSS before the recall check $(mib "$(rss_kb)") MiB (200 devices)"
  api -X PUT -H 'Content-Type: application/json' \
    -d '{"features":{"recall":true}}' \
    "$BASE/api/settings/outbound" >/dev/null || fail "recall switch"
  echo 5 >"/proc/$PID/clear_refs" || fail "cannot reset the peak RSS"
  api -X POST "$BASE/api/recalls/check" >/dev/null || fail "check for recalls"
  for _ in $(seq 1 1800); do
    st="$(api "$BASE/api/settings/recalls")"
    grep -q '"running":false' <<<"$st" && grep -q '"last_run_at":[0-9]' <<<"$st" && break
    sleep 0.2
  done
  grep -q '"last_run_at":[0-9]' <<<"$st" || fail "the recall check did not finish: $st"
  grep -q '"available":false' <<<"$st" && fail "a recall source failed: $st"
  hwm="$(hwm_kb)"
  echo "measure: recall check: $(grep -o '"stored":[0-9]*' <<<"$st" | cut -d: -f2) notices stored," \
    "$(grep -o '"open_suggestions":[0-9]*' <<<"$st" | cut -d: -f2) suggestions"
  echo "measure: peak RSS during the recall check $(mib "$hwm") MiB (limit ${LIMIT_MB} MiB)"
  if (( hwm >= LIMIT_MB * 1024 )); then
    fail "peak RSS during the recall check $(mib "$hwm") MiB is not below ${LIMIT_MB} MiB"
  fi
  if (( RECALL_PRE_KB > PRE_HWM_KB )); then PRE_HWM_KB="$RECALL_PRE_KB"; fi
fi

if [[ "${MEASURE_LARGE:-0}" == "1" ]]; then
  api -X PUT -H 'Content-Type: application/json' -d '{"languages":["en","de","fr"]}' \
    "$BASE/api/settings/languages" >/dev/null || fail "household languages"
  sleep 5
  echo 5 >"/proc/$PID/clear_refs" || fail "cannot reset the peak RSS"
  if [[ -n "$CG" ]]; then
    # The cgroup's anonymous memory (server and tesseract), sampled.
    (
      max=0
      while :; do
        v="$(awk -v k="$CG_ANON" '$1 == k {print $2}' "$CG/memory.stat" 2>/dev/null)"
        if [[ -n "$v" ]] && (( v > max )); then max="$v"; echo "$max" >"$WORK/cg-peak"; fi
        sleep 0.2
      done
    ) &
    CG_SAMPLER=$!
  fi
  large_start="$(date +%s.%N)"
  declare -A large_doc=()
  large_ids=()
  for f in "$WORK"/large/*.pdf; do
    out="$(api -F "file=@$f;type=application/pdf" "$BASE/api/documents")" || fail "upload $f"
    id="$(grep -o '"id":[0-9]*' <<<"$out" | head -n1 | cut -d: -f2)"
    [[ -n "$id" ]] || fail "no document id in $out"
    large_doc["$(basename "$f")"]="$id"
    large_ids+=("$id")
  done
  uploaded="$(date +%s.%N)"
  echo "measure: uploaded ${#large_ids[@]} manuals in $(awk -v a="$large_start" -v b="$uploaded" 'BEGIN { printf "%.0f", b - a }') s; processing"
  last_note=0
  for _ in $(seq 1 1800); do
    ready=0
    for id in "${large_ids[@]}"; do
      st="$(api "$BASE/api/documents/$id/status")"
      grep -q '"status":"failed"' <<<"$st" && fail "document $id failed: $st"
      grep -q '"status":"ready"' <<<"$st" && ready=$(( ready + 1 ))
    done
    (( ready == ${#large_ids[@]} )) && break
    now="$(date +%s)"
    if (( now - last_note >= 60 )); then
      echo "measure: $ready of ${#large_ids[@]} manuals processed; RSS $(mib "$(rss_kb)") MiB, peak $(mib "$(hwm_kb)") MiB"
      last_note="$now"
    fi
    kill -0 "$PID" 2>/dev/null || fail "server died while importing"
    sleep 1
  done
  (( ready == ${#large_ids[@]} )) || fail "the large corpus was not processed in time"
  for _ in $(seq 1 600); do
    r="$(api "$BASE/api/search?q=SMV4000")"
    grep -q '"indexing":false' <<<"$r" && grep -q '"page":' <<<"$r" && break
    sleep 0.5
  done
  grep -q '"indexing":false' <<<"$r" || fail "the large corpus is not searchable: $r"
  large_end="$(date +%s.%N)"
  large_s="$(awk -v a="$large_start" -v b="$large_end" 'BEGIN { printf "%.0f", b - a }')"
  pages=0
  for id in "${large_ids[@]}"; do
    n="$(api "$BASE/api/documents/$id/status" | grep -o '"page_count":[0-9]*' | cut -d: -f2)"
    pages=$(( pages + ${n:-0} ))
  done
  (( pages == 3000 )) || fail "expected 3000 pages in the large corpus, the server reports $pages"
  large_hwm="$(hwm_kb)"
  echo "measure: large import: ${#large_ids[@]} manuals, $pages pages processed and searchable in ${large_s} s" \
    "($(awk -v p="$pages" -v s="$large_s" 'BEGIN { printf "%.0f", p * 60 / s }') pages/min)"
  echo "measure: peak RSS during the large import $(mib "$large_hwm") MiB (limit ${LIMIT_MB} MiB)"
  if [[ -n "$CG" ]]; then
    kill "$CG_SAMPLER" 2>/dev/null || true
    CG_SAMPLER=""
    cg_peak="$(cat "$WORK/cg-peak" 2>/dev/null || echo 0)"
    if [[ -f "$CG/memory.oom_control" ]]; then
      ooms="$(awk '$1 == "oom_kill" {print $2}' "$CG/memory.oom_control")"
    else
      ooms="$(awk '$1 == "oom_kill" {print $2}' "$CG/memory.events")"
    fi
    echo "measure: cgroup (server and OCR processes): peak anonymous memory $(mib $(( cg_peak / 1024 ))) MiB" \
      "of ${CG_MB} MiB, OOM kills ${ooms:-0}"
    (( ${ooms:-0} == 0 )) || fail "the cgroup killed a process for lack of memory"
  fi
  if (( large_hwm >= LIMIT_MB * 1024 )); then
    fail "peak RSS during the large import $(mib "$large_hwm") MiB is not below ${LIMIT_MB} MiB"
  fi
  if (( large_hwm > PRE_HWM_KB )); then PRE_HWM_KB="$large_hwm"; fi

  # Lookups: every model number, every scanned code, other codes evenly
  # spread, then phrases; the search, then the top hit's word boxes and
  # thumbnail (what the reader loads to show the highlighted page).
  want="${MEASURE_LOOKUPS:-200}"
  {
    grep -P '\t(model|scanned-code)$' "$WORK/large/lookups.tsv"
    grep -P '\tcode$' "$WORK/large/lookups.tsv" | awk 'NR % 4 == 1'
    for q in "drain filter" "detergent drawer" "door stays locked" "hard water" \
      "Flusensieb reinigen" "Waschmittel" "Trommel" "tambour" "lessive" "programme" \
      "Error codes" "Fehlercodes" "Instructions for use" "display shows the time" \
      "selector" "linge" "Wäsche" "filtre de vidange" "left compartment" "remaining time"; do
      printf '%s\t\t0\tphrase\n' "$q"
    done
  } | head -n "$want" >"$WORK/lookups"
  : >"$WORK/search.ms"
  : >"$WORK/lookup.ms"
  found=0
  codes=0
  while IFS=$'\t' read -r q file page kind; do
    enc="$(printf '%s' "$q" | jq -sRr @uri)" || fail "cannot encode $q"
    t0="$(date +%s%N)"
    r="$(api "$BASE/api/search?q=$enc")" || fail "search $q"
    t1="$(date +%s%N)"
    hit="$(grep -o '"hits":\[{"document":{"id":[0-9]*' <<<"$r" | grep -o '[0-9]*$')"
    hpage="$(sed -n 's/^.*"hits":\[{"document":{[^}]*},"devices":\[[^]]*\],"page":\([0-9]*\).*$/\1/p' <<<"$r")"
    if [[ -n "$hit" && -n "$hpage" ]]; then
      api -o /dev/null "$BASE/api/documents/$hit/pages/$hpage/matches?q=$enc" || fail "matches $q"
      api -o /dev/null "$BASE/api/documents/$hit/pages/$hpage/thumb" || fail "thumbnail $q"
    elif [[ "$kind" != "phrase" ]]; then
      fail "lookup $q found nothing: $r"
    fi
    t2="$(date +%s%N)"
    echo $(( (t1 - t0) / 1000 )) >>"$WORK/search.ms"
    echo $(( (t2 - t0) / 1000 )) >>"$WORK/lookup.ms"
    if [[ "$kind" == *code ]]; then
      codes=$(( codes + 1 ))
      [[ "$hit" == "${large_doc[$file]}" && "$hpage" == "$page" ]] && found=$(( found + 1 ))
    fi
  done <"$WORK/lookups"
  pct() { sort -n "$1" | awk -v p="$2" '{ v[NR] = $1 } END { i = int(NR * p / 100); if (i < NR * p / 100) i++; if (i < 1) i = 1; printf "%.1f", v[i] / 1000 }'; }
  echo "measure: $(wc -l <"$WORK/lookups") lookups on the large corpus (times in ms on the server, curl included):"
  echo "measure:   search alone: p50 $(pct "$WORK/search.ms" 50), p95 $(pct "$WORK/search.ms" 95), max $(pct "$WORK/search.ms" 100)"
  echo "measure:   search + word boxes + thumbnail: p50 $(pct "$WORK/lookup.ms" 50), p95 $(pct "$WORK/lookup.ms" 95), max $(pct "$WORK/lookup.ms" 100)"
  echo "measure:   error codes on their page first: $found of $codes"
  p95="$(pct "$WORK/lookup.ms" 95)"
  awk -v p="$p95" -v l="${MEASURE_LOOKUP_P95_MS:-1000}" 'BEGIN { exit !(p < l) }' \
    || fail "lookup p95 ${p95} ms is not below ${MEASURE_LOOKUP_P95_MS:-1000} ms"
  (( found == codes )) || fail "$(( codes - found )) error codes were not found on their page first"
fi

echo "measure: settling for ${SETTLE_S}s"
sleep "$SETTLE_S"
kill -0 "$PID" 2>/dev/null || fail "server died"
RSS_KB="$(rss_kb)"
HWM_KB="$(hwm_kb)"
if (( PRE_HWM_KB > HWM_KB )); then HWM_KB="$PRE_HWM_KB"; fi
RSS_MB="$(awk -v k="$RSS_KB" 'BEGIN { printf "%.1f", k / 1024 }')"
HWM_MB="$(awk -v k="$HWM_KB" 'BEGIN { printf "%.1f", k / 1024 }')"
THREADS="$(threads)"
echo "measure: peak RSS while working ${HWM_MB} MiB"
echo "measure: idle RSS after importing the fixtures: ${RSS_MB} MiB (limit ${LIMIT_MB} MiB), $THREADS threads"
if [[ "${MEASURE_MCP:-0}" == "1" ]]; then
  echo "measure: MCP idle cost: off $(mib "$OFF_RSS_KB") MiB / $OFF_THREADS threads," \
    "on $(mib "$RSS_KB") MiB / $THREADS threads," \
    "difference $(mib $(( RSS_KB - OFF_RSS_KB ))) MiB / $(( THREADS - OFF_THREADS )) threads"
fi
if (( RSS_KB >= LIMIT_MB * 1024 )); then
  fail "idle RSS ${RSS_MB} MiB is not below ${LIMIT_MB} MiB"
fi
echo "measure: OK"
