[← Documentation index](../README.md)

# Development

Requirements: Rust 1.89 or newer, Node.js 22, `curl`, and `tesseract` for OCR (with the
traineddata of your household languages, e.g. `tesseract-ocr-deu`, `tesseract-ocr-fra`).

```sh
scripts/dev-setup.sh                 # PDFium into .deps/pdfium/, checks tesseract
(cd web && npm ci && npm run build)  # web UI, embedded into the binary at compile time
cargo run                            # http://localhost:8080 (MANUALHIVE_PORT, MANUALHIVE_DATA)
```

Gates: `cargo fmt --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace`
and in `web/`: `npm run check && npm run lint && npm test && npm run build`.
`scripts/smoke.sh` starts the binary and checks the HTTP surface.
`cd web && npm run test:e2e` runs the Playwright browser tests against a real `manualhive`
(it builds the UI and the binary first; needs PDFium from `scripts/dev-setup.sh` and a
Playwright Chromium, or set `MANUALHIVE_E2E_CHROMIUM` to a Chromium executable).
With `MANUALHIVE_E2E_SKIP_BUILD=1` the e2e tests use the last built binary as is: the UI
is embedded at compile time, so rebuild both (`npm run build`, `cargo build`) after
changing either. `journeys-v1.spec.ts` is the 1.0 journey across every part (first
run, import, a code on the keypad, a slim edition, spaces and a reader, a share link
and a technician pass, recall alerts against local stand-ins for the recall sources,
MCP and Home Assistant tokens, a backup restored with its links revoked, the offline
copy opened from `file://`). `journeys.spec.ts` drives the main journeys (first run, the
blinking appliance) and writes the measured times to `web/e2e/results/journeys.md`.
The household journeys live with their features: nameplate photos → devices → finder →
import (`nameplates.spec.ts`), the keypad → code card → page (`codes.spec.ts`), a
reminder from a manual → its page → done (`maintenance.spec.ts`), an offline favorite
(`home-network.spec.ts`) and the share target (`links.spec.ts`). Every spec runs at
1440 and 390 px and talks only to local fake servers. The AI journeys (AI setup
wizard → a German question finds an English page, the snowflake icon outlined after an
editor approves the pictures, Ask on a device with citations and a refusal, a printed
cheat sheet, and AI switched off again) are in `journeys-ai.spec.ts`, against a fake
model server; every other spec starts a fresh server, where AI is off, so the whole
suite also checks that nothing depends on AI.
`scripts/measure.sh` imports the fixture PDFs into a release build (one of them through
the watch folder, with the source watch switched on) and prints the server's idle
memory (fails at 130 MiB or more; at 150 MiB with `MEASURE_LARGE`, `MEASURE_SLIM` or
`MEASURE_RECALL`). `MEASURE_AI=1 scripts/measure.sh` also configures AI
with every feature on against a local fake model server, waits until the background
queue has read and embedded every page, searches and asks once, and measures again
with AI configured but idle. Idle memory is about 45 MiB with AI off and 50 MiB
with every AI feature on; the peak while the fixtures are imported, read and embedded
is about 68 MiB. `MEASURE_LARGE=1` imports 3,000 pages in a memory cgroup and measures
lookup times; see [Performance](../performance.md).

Contributions are welcome: see [CONTRIBUTING.md](../../CONTRIBUTING.md) (DCO sign-off, no CLA)
and [SECURITY.md](../../SECURITY.md) for reporting vulnerabilities.
