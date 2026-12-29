[← Documentation index](../README.md)

# Slim edition

A multilingual manual of 300 pages often has 40 in your language. On a device page,
open **Slim edition**, tick the languages (the household's from *Manage → Settings*
are ticked) and, if you like, **Leave out generic safety pages**, then press
*Make the slim edition*. It is made in the background; when it is ready, download it. The file is
kept for an hour and only the person who made it (and admins) can download it.

- **What goes in:** the device's pinned pages first, in their pinned order (always,
  whatever their language), then the pages of each manual, quick guide, installation
  guide, service manual and safety document in the chosen languages. Pages are copied
  from the original PDF unchanged (text, vectors and pictures stay as they were).
- **What stays out:** receipts and warranty papers (never, not even a pinned page),
  other document types, web links and documents that are not processed yet; with
  *Leave out generic safety pages*, also safety documents and the pages the safety
  detection recognises as boilerplate (the same detection the AI reading uses).
- **Pages without much text** (diagrams, part lists, a scan that could not be read)
  stay unless the nearest pages before and after them with a known language are both
  in a language you did not choose. A document with no page in the chosen languages
  is left out whole.
- **Cover and page map:** the first pages name the device, brand and model, the date,
  the languages, each document with the page ranges taken, and everything left out
  with the reason; then a page map ("Slim pages 4–9 · Manual · Original pages 1–6").
  The same map is returned by the API (`GET /api/slim/{id}`, field `result`).
- **Who:** anyone who can see the device, readers included; only documents they can
  see in their spaces are used. Not in the read-only home-network mode or on share
  links. One background job runs at a time (shared with the house binder and handover
  bundles); while another runs, try again in a minute. Everyone but admins can start
  at most 6 slim editions an hour, so no one keeps the shared job slot to themselves.
- **Size limit:** one slim edition copies pages from at most 32 MB of stored PDFs
  (counted whole, pinned pages' documents first). The pages are copied in memory
  before the file is written, at about twice their size, so this keeps the server
  under its 150 MB memory target on small hosts. A document that does not fit (a
  large scanned manual, say) is left out with its pinned pages and listed on the
  cover with its size; smaller documents still go in. If nothing fits, the slim
  edition is just the cover saying so. Measured (`MEASURE_SLIM=1 scripts/measure.sh`):
  peak about 109 MiB while slimming a 300-page manual plus a 30 MB scanned manual, with a
  90 MB scan left out.
- **Known limits:** the cover and page map use the PDF base fonts, like the house
  binder: characters outside Western European ones (Chinese, Japanese, Greek, Cyrillic
  device or document names, for example) print as "?". The copied manual pages
  themselves are unchanged.
