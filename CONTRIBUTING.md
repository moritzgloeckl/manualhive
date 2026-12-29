# Contributing to Manual Hive

Thank you for helping. Bug reports, manuals that search badly, translations, docs and
code are all welcome.

## Ground rules

- **License:** Manual Hive is MIT. Contributions are accepted under the same license
  (inbound = outbound). There is no CLA.
- **Developer Certificate of Origin:** every commit must be signed off, certifying the
  [DCO 1.1](https://developercertificate.org/): that you wrote the change or otherwise
  have the right to submit it under the project's license. Use `git commit -s`, which
  adds a line like

  ```
  Signed-off-by: Your Name <you@example.com>
  ```

  with the name and email of your git configuration. Commits without it are not
  merged; `git rebase --signoff main` fixes a branch after the fact.
- **Dependencies** must follow [ADR 0002](docs/adr/0002-license-policy.md): permissive
  licenses only (MIT, Apache-2.0, BSD, ISC, Zlib, MPL-2.0 for unmodified files, …), no
  GPL/AGPL/LGPL dependencies. `cargo deny check` and `npm run licenses` (in `web/`)
  enforce this in CI.
- **Manual aggregator sites** (ManualsLib and similar): URL import may fetch the single
  link a user pasted (on by default, admins can switch it off), but nothing more. Please
  do not add scrapers, crawlers or code that follows links in fetched pages.
- **AI-assisted contributions** are fine, under the same rules as any other: you are
  responsible for the change, you have reviewed and tested it, and you sign it off.

## Workflow

1. Open an issue first for larger changes, so we can agree on the approach.
2. Set up: see [Development](docs/guide/development.md) (`scripts/dev-setup.sh`, Node 22,
   Rust 1.89+).
3. Make the change with tests that exercise real behaviour (real SQLite, real search
   index, real PDFs generated in the test, real HTTP requests against the router). UI
   changes need a Playwright test when they change a user flow, and must keep working
   under a path prefix (Home Assistant Ingress) and on a 390 px wide phone screen.
4. Run the gates before pushing:

   ```sh
   cargo fmt --check
   cargo clippy --workspace --all-targets -- -D warnings
   cargo test --workspace
   (cd web && npm run check && npm run lint && npm test && npm run build && npm run test:e2e)
   ```

5. Open a pull request describing what changed and why; add a line to
   [CHANGELOG.md](CHANGELOG.md) under *Unreleased* for user-visible changes.

## Code layout

| Path | What |
|---|---|
| `crates/core` | Configuration, shared types, store paths |
| `crates/db` | SQLite schema, migrations and queries |
| `crates/ingest` | Processing pipeline: PDFium text and word boxes, OCR, codes, thumbnails |
| `crates/search` | Tantivy page index, query parsing, highlighting |
| `crates/server` | The `manualhive` binary: HTTP API, auth, import, ownership (mirror, export, backup) |
| `web/` | SvelteKit single-page app (embedded into the binary), service worker in `web/sw/` |
| `docs/` | Guides, performance, licence policy |

The HTTP API is documented at `/api/openapi.json`; every route is registered through
`api::spec::Routes`, so a new endpoint needs a summary and its access level there.
