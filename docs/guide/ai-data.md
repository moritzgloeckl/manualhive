[← Documentation index](../README.md)

# What each AI feature sends

AI is **off by default**. Nothing on this page applies until an admin switches on the
`ai` internet-access switch, configures a provider and picks a model in Manage › AI.
Every feature also has its own switch. Setting it up: [AI (optional)](ai.md).

## The complete list

Every payload below goes only to the provider of the role named, only
while the `ai` switch **and** the named feature switch are on (the
connection test, model list and probe need the `ai` switch only). The
"what is sent" column is complete: these are the only things that leave
the server for a model.

**Receipts, warranty papers and links are never sent to any model**.
One rule decides which documents any AI feature may read
(`manualhive_db::ai_text::AI_READABLE`: stored files that are not
receipts or warranty papers; `ELIGIBLE` adds "finished" for the
background features): embeddings never chunk or embed them, Ask leaves
them out of its retrieval entirely (they are neither listed among its
pages nor put in a prompt), the reranker never gets their passages (they
keep their place in the result list), and ingest, figures, smart import,
extraction and cheat sheets skip them. A document retyped to a receipt
or warranty paper loses its chunks, vectors, AI text, figures,
suggestions and key functions at once (approved and edited AI text and
figure text go too, for good, and the edit dialog and the Inbox warn
first), and Ask log answers that cited it lose their sentences; cheat
sheet edits lose the AI text they kept and their approval (migration
0030). Retyped back to a manual, it is read again by itself (the jobs'
dedupe keys count the retypes). A model answer still on
its way when the type changes is dropped: every job checks before each
page or figure and again in the transaction that stores the answer, and
migration 0029 makes the database ignore any AI row for such a document
whatever wrote it; an Ask answer whose source changed type while it
streamed is not kept ("sources changed"), and a follow-up never shows
the model an earlier turn given from such a page, nor any turn after it.
The plain text search still finds them for signed-in users; no model is
involved. The rule goes by the document type: a new upload starts as
type "Other" and is read like any document until someone sets its type
to receipt or warranty (so a receipt uploaded to the Inbox and not yet
typed can reach smart import and the other features); receipts and
warranty cards added on a device page ("Add receipt") are device
attachments, which no AI feature reads.

| Surface (switch, role) | Who triggers it | What is sent to the provider | Where the output goes |
|---|---|---|---|
| Test connection, model list, test job, setup check (`ai`; Manage › AI) | admin | a fixed "Reply with the single word OK." prompt, or the test prompt the admin typed (≤ 2,000 characters); `GET /v1/models` or `/api/tags`; the setup check's fixed built-in dishwasher-page prompt | shown to the admin only |
| Reading new manuals, page text (`ingest`, text model) | queue, for new or changed documents (never receipts, warranty papers or links) | per page: the manual's title, the page number, the page's text or OCR (≤ 6,000 characters) and the names of the household languages; per document (outline): the title and one line per page (its AI summary, or its first 160 characters; ≤ 400 pages) | `ai_page_texts`, `ai_document_texts`; searchable, labelled "AI text"; never shown to guests |
| Figures, icons, photos and scanned notes (`ingest`, image model) | queue (never receipts, warranty papers or links) | one picture per call: a crop of the rendered page (a picture of the PDF, an icon with the words beside it, a picture region of a scanned page) **or, for a document uploaded as a photo or a scanned note, the whole uploaded photo or note** — every picture re-encoded as a JPEG no larger than `vision_max_px` (default 1,024 px) with EXIF/GPS, XMP, IPTC and ICC stripped. Whatever is in the frame goes with it (a person, a room, handwriting). Plus the manual's title, the page number, the page text (≤ 3,000 characters) and the text OCR read in the picture (≤ 1,500 characters) | `ai_figures`; readers and guests see AI-written figure text only after an editor approves it |
| Meaning-based search, pages (`embeddings`, embedding model) | queue (never receipts, warranty papers or links) | the text of every page of every finished manual, in chunks; the AI page text and figure text readers may see | `ai_chunks`, `ai_vectors` |
| Meaning-based search, queries (`embeddings`, embedding model) | **every signed-in search**, and the search behind every Ask question, unless a word holds a digit (codes and model numbers stay text-only) | the search words or the question (for a follow-up, the previous question and the new one together) | result order only; guests never use it |
| Reranker (`embeddings`, optional reranker) | signed-in searches and Ask questions (a follow-up sends the previous question and the new one together) | the search words or question and up to 20 result passages (≤ 1,500 characters each, from documents the searcher can see; never receipts, warranty papers or links) | result order only |
| Ask your manuals (`ask`, text model) | signed-in readers, editors, admins | the question (≤ 500 characters), the 4 best pages the asker can see (title, page number, text cut to 8 KiB; never receipts, warranty papers or links, which Ask leaves out entirely) with their reader-visible AI notes, and up to 3 earlier questions and answers of the conversation | streamed to the asker after the post-check; logged in `ai_answers` |
| Smart import, Inbox documents (`smart_import`, text model, or the image model without one) | queue, editors' Inbox documents not linked to a device (never receipts, warranty papers or links) | the file name, the title and the text of the first 3 pages (≤ 8,000 characters) | `ai_import_suggestions`; nothing applied until an editor accepts |
| Smart import, nameplate photos (`smart_import`, image model; text model without one) | queue, after OCR of an uploaded nameplate photo | **the whole nameplate photo** (re-encoded JPEG, downscaled to `vision_max_px`, metadata stripped; it shows the serial number and anything else in the frame) and its OCR text; with only a text model, the OCR text alone | `ai_import_suggestions`; nothing applied until an editor accepts |
| Structured extraction (`extraction`, text model) | queue (never receipts, warranty papers or links) | per page that may hold codes, intervals or part numbers: the manual's title, the page number and the page text (≤ 6,000 characters) | `ai_extractions`; becomes a card, task or part only when an editor accepts |
| Cheat sheet key functions (`cheat_sheets`, text model) | an editor's request on one device | the device's name and up to 6 of its control-panel pages (manual title, page number, text ≤ 2,500 characters each; never receipts, warranty papers or links) | `ai_cheat_functions`; readers see a line only after approval, and only while AI and the feature are on |

**Ask over MCP**: the MCP tool `ask_manuals` is offered only
while Ask is available, and only to callers with an `mcp` token (never
to home-network guests). It runs the same Ask code as the app, as the
token's owner at reader level: the same payload as the Ask row above,
the same per-person limit, daily caps and post-check, the same
`ai_answers` log and ledger entries (feature `ai`). Its answer sentences
and page passages go back to the assistant wrapped in
`<untrusted_document_text>` delimiters and marked `"untrusted": true`.
The other MCP tools call no model (search over MCP is text-only).

Nothing else calls a model. Never sent to any model: receipts, warranty
papers and links (see above), device photos (the picture on a device
page), settings, passwords and sign-in data, user names, the activity
and audit logs, and the API key of one provider to another.

## What leaves your network

* Each provider is classified when saved: `leaves_home` is decided from
  the address (IP literals by `fetch::is_home_ip`; `localhost`,
  `.local`, `.lan`, single label names stay home; anything else leaves). Manage › AI flags cloud
  providers with "Leaves your home network".
* Every AI request is recorded in the internet activity log
  (`outbound_requests`, feature `ai`) and in `ai_usage` (feature, model,
  host, tokens, duration, outcome; **never the prompt or the answer**).
* The `ai` switch is the master switch: off means no AI request at all,
  and the queue stops.
* Search queries of signed-in users (and Ask questions) go to the
  embedding provider while meaning-based search is on, unless a word holds
  a digit; the feature's help text in Manage › AI says so.
* Pictures go to the image model only as JPEGs re-encoded from raw
  pixels (no EXIF/GPS, XMP, IPTC or ICC), downscaled to `vision_max_px`.
  They are not always crops: a document uploaded as a photo or a scanned
  note is described from the **whole** picture, and smart import sends the
  **whole** nameplate photo (serial number included). Whatever is in the
  frame leaves with it, so with a cloud image model, upload photos framed
  on the appliance.
* Guests on the home network (no sign-in) never trigger an AI call: Ask
  and AI routes require a real sign-in, guest searches are text-only and
  carry no AI text, guest cheat sheets carry no AI lines.
