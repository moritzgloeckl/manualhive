# ADR 0002 — License and dependency policy

- **Status:** Accepted
- **Date:** 2026-12-29

## Context

Manual Hive is MIT-licensed so that anyone can use and embed it. Some distribution channels (Unraid Community Apps, YunoHost)
require OSI or free-software licenses. Several attractive building blocks are copyleft or
restricted (poppler, Ghostscript, MuPDF, some model weights).

## Decision

1. **Project license:** MIT for all code in this repository.
2. **Default container image:** what Manual Hive builds, links or adds on purpose
   contains **no GPL- or AGPL-licensed binaries or libraries**. This does not cover the
   Debian base system the image starts from (bash, coreutils and so on, partly GPL),
   whose licences are in `/usr/share/doc/*/copyright` inside the image. LGPL and MPL-2.0 components are allowed when shipped unmodified and
   (for LGPL) as separately replaceable libraries or binaries.
3. **Allowed licenses for dependencies:** MIT, BSD-2/3, Apache-2.0, ISC, Zlib, MPL-2.0,
   public domain/Unlicense, CC0. LGPL needs case-by-case review (see rule 2).
4. **Banned in the default image and core code:**

   | Component | License / reason |
   |---|---|
   | poppler (`pdftotext`, `pdftoppm`) | GPL-2.0 |
   | Ghostscript | AGPL-3.0 |
   | MuPDF, PyMuPDF, go-fitz, mupdf-rs | AGPL-3.0 |
   | unipdf | AGPL or commercial |
   | x265 (e.g. via OCRmyPDF's `heic` extra) | GPL-2.0 |
   | Typesense, Manticore | GPL-3.0 |
   | Meilisearch Enterprise Edition code | BUSL-1.1 |
   | EmbedPDF's CloudPDF server | Fair Core License |
   | fastText `lid.176` model | CC-BY-SA-3.0 (share-alike) |

5. **Models are never bundled.** Users download them into their own model server. Models
   that ManualHive **recommends or ships presets for** must be Apache-2.0 or MIT (for
   example Qwen3/3.5, Gemma 4, EmbeddingGemma 2, Qwen3-Embedding, bge-m3,
   multilingual-e5, Qwen3-Reranker, MiniCPM-V 4.6/4.7).
   - **Not recommended:** jina-embeddings v3/v4/v5 (non-commercial or research licenses),
     the original EmbeddingGemma-300m (gated Gemma terms), Marker/Surya weights
     (revenue-limited OpenRAIL-M) and Moondream 3 (custom license).
6. **Optional add-ons** (for example a separate `-full` image with OCRmyPDF, or a Python
   worker with Docling) must also comply with rules 2–4. Anything that cannot comply is
   documented as "bring your own" and is never built or published by the project.
7. **Enforcement:**
   - `cargo deny check` (licenses, bans, sources, advisories; `deny.toml`) and an npm
     license checker (`npm run licenses` in `web/`) run on every PR.
   - The licence texts of PDFium, pdf.js, the Rust crates and the web UI's npm
     packages are included in the image and the release tarballs under `/licenses`; Tesseract's is with its Debian package.
   - No SBOM is generated yet.
8. **Contributions:** inbound = outbound (MIT), with a DCO sign-off (`Signed-off-by`).
   There is no CLA.

## Consequences

- Some convenient tools (poppler utils, Ghostscript) are replaced with PDFium and our own
  code.
- The license check becomes part of the release checklist and of the "trust"
  story at launch.
