-- -------------------------------------------- AI figures and photos ----
-- AI ingest finds the figures of a page (image objects of born-digital
-- PDFs, regions with little text on scanned pages, the whole picture of a
-- photo or scanned note uploaded as a document) and has a vision model
-- describe each one: a short factual description, the labels and callouts
-- it can read, and the meaning of control-panel symbols ("snowflake" →
-- "Super freeze"). The box is stored with the figure, normalized to 0..1 of
-- the page as displayed (origin top-left, like the word boxes of `pages`),
-- so a search hit can highlight it. `ocr_text` is the figure's own OCR
-- (tesseract on the crop), which grounds the labels with the page text.
--
-- A row exists from detection on; `model` is NULL until the figure is
-- described (or `failed` when its answer was unusable). Review works as for
-- `ai_page_texts` (migration 0021): `edited` and `approved` rows are never
-- overwritten by a background run, `hidden` rows are never searched, and a
-- re-run writes a `proposal` that replaces the text only once accepted.
--
-- Readers and guests see no AI-written figure text until an editor
-- approves or edits it: of a `draft` figure they get only its box
-- and the labels in `printed` (found verbatim in the page text, its OCR or
-- the figure's own OCR). The one rule is `ai_figures::READER_VISIBLE_SQL`
-- with `READER_TEXT_SQL`; everything readers can search, embed or be shown
-- goes through `ai_figures::INDEX_FIGURE_ROWS_SQL`. A row that is not
-- `approved` or `edited` is never reader text, whatever was stored before.

CREATE TABLE ai_figures (
    id              INTEGER PRIMARY KEY,
    page_id         INTEGER NOT NULL REFERENCES pages(id) ON DELETE CASCADE,
    document_id     INTEGER NOT NULL REFERENCES documents(id) ON DELETE CASCADE,
    page_no         INTEGER NOT NULL CHECK (page_no >= 1),
    -- Position among the page's figures (reading order).
    ord             INTEGER NOT NULL CHECK (ord >= 0),
    -- `image`: an image object of the PDF; `region`: an area of a scanned
    -- page with little text; `photo`: a photo or scanned note (the whole
    -- picture).
    kind            TEXT    NOT NULL CHECK (kind IN ('image', 'region', 'photo')),
    x0              REAL    NOT NULL,
    y0              REAL    NOT NULL,
    x1              REAL    NOT NULL,
    y1              REAL    NOT NULL,
    ocr_text        TEXT    NOT NULL DEFAULT '' CHECK (length(ocr_text) <= 4000),
    -- The language the description is written in (a household language).
    lang            TEXT    CHECK (lang IS NULL OR length(lang) BETWEEN 2 AND 8),
    description     TEXT    NOT NULL DEFAULT '' CHECK (length(description) <= 2000),
    -- Labels and callouts as printed: `["Küche", "Bad"]`.
    labels          TEXT    NOT NULL DEFAULT '[]'
                    CHECK (json_valid(labels) AND json_type(labels) = 'array'),
    -- Symbols and what they mean: `[{"symbol": "snowflake", "meaning": "Super freeze"}]`.
    legend          TEXT    NOT NULL DEFAULT '[]'
                    CHECK (json_valid(legend) AND json_type(legend) = 'array'),
    -- The labels above found verbatim (case, spacing and hyphenation
    -- aside) in the page text/OCR or the figure's OCR when the answer was
    -- stored: printed text, not an AI claim, so readers see these at
    -- once. Always a subset of `labels`.
    printed         TEXT    NOT NULL DEFAULT '[]'
                    CHECK (json_valid(printed) AND json_type(printed) = 'array'),
    -- What the classifier (`ai/held.rs`) would have an editor check most
    -- carefully: description sentences, labels and legend entries with a
    -- negation or an instruction, as `{"description", "labels", "legend"}`
    -- (a copy of items above, which hold all the text); NULL when none.
    -- Only orders and marks the review queue; never a visibility rule.
    risky           TEXT    CHECK (risky IS NULL OR (json_valid(risky) AND json_type(risky) = 'object')),
    status          TEXT    NOT NULL DEFAULT 'draft'
                    CHECK (status IN ('draft', 'approved', 'hidden', 'edited')),
    model           TEXT    CHECK (model IS NULL OR length(model) BETWEEN 1 AND 300),
    prompt_version  INTEGER,
    generated_at    INTEGER,
    dropped         INTEGER NOT NULL DEFAULT 0 CHECK (dropped >= 0),
    failed          INTEGER NOT NULL DEFAULT 0 CHECK (failed IN (0, 1)),
    edited_by       INTEGER REFERENCES users(id) ON DELETE SET NULL,
    edited_at       INTEGER,
    proposal        TEXT    CHECK (proposal IS NULL OR json_valid(proposal)),
    created_at      INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER)),
    updated_at      INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER)),
    CHECK (x0 >= 0 AND x0 < x1 AND x1 <= 1 AND y0 >= 0 AND y0 < y1 AND y1 <= 1),
    CHECK ((model IS NULL) = (generated_at IS NULL)),
    UNIQUE (page_id, ord)
);
CREATE INDEX ai_figures_document ON ai_figures(document_id, page_no);

-- Pages whose figures were looked for (with how many were found): a
-- born-digital page of text alone is recorded with none, and never sent.
CREATE TABLE ai_figure_scans (
    page_id         INTEGER PRIMARY KEY REFERENCES pages(id) ON DELETE CASCADE,
    document_id     INTEGER NOT NULL REFERENCES documents(id) ON DELETE CASCADE,
    figures         INTEGER NOT NULL DEFAULT 0 CHECK (figures >= 0),
    at              INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER))
);
CREATE INDEX ai_figure_scans_document ON ai_figure_scans(document_id);

-- When a reprocess changes what detection looked at (the page's words,
-- whether it has a text layer or was OCR'd), its figures are looked for
-- again: the scan goes, with the figures nobody described yet (also those
-- that failed) and unreviewed drafts without a proposal, as for page text
-- (migration 0021). Reviewed, edited and hidden figures and pending
-- proposals stay; detection does not add them twice.
--
-- The startup clean of stored text (`pages::clean_stored`, once per
-- `TEXT_CLEAN_VERSION`) rewrites the words' text library-wide but never
-- their boxes, which is all detection looks at: it holds the one row of
-- `pages_cleaning` inside each of its transactions, and the trigger leaves
-- the figures alone meanwhile (no drafts lost, no vision budget spent
-- again).
CREATE TABLE pages_cleaning (
    id INTEGER PRIMARY KEY CHECK (id = 1)
);

CREATE TRIGGER ai_figures_page_changed
AFTER UPDATE OF words, has_text_layer, ocr ON pages
WHEN (old.words IS NOT new.words OR old.has_text_layer IS NOT new.has_text_layer
      OR old.ocr IS NOT new.ocr)
     AND NOT EXISTS (SELECT 1 FROM pages_cleaning)
BEGIN
    DELETE FROM ai_figures
     WHERE page_id = new.id
       AND (model IS NULL OR (status = 'draft' AND proposal IS NULL));
    DELETE FROM ai_figure_scans WHERE page_id = new.id;
END;

-- The search index and the page's meaning-search chunk follow the figure
-- text and its review status (a proposal is not searched).
CREATE TRIGGER search_queue_ai_figure_insert AFTER INSERT ON ai_figures
WHEN NEW.model IS NOT NULL BEGIN
    DELETE FROM search_queue WHERE document_id = NEW.document_id AND page_no = NEW.page_no;
    INSERT INTO search_queue (document_id, page_no) VALUES (NEW.document_id, NEW.page_no);
    DELETE FROM ai_chunks WHERE page_id = NEW.page_id AND kind = 'ai';
END;

CREATE TRIGGER search_queue_ai_figure_update
AFTER UPDATE OF description, labels, legend, printed, status, model ON ai_figures BEGIN
    DELETE FROM search_queue WHERE document_id = NEW.document_id AND page_no = NEW.page_no;
    INSERT INTO search_queue (document_id, page_no) VALUES (NEW.document_id, NEW.page_no);
    DELETE FROM ai_chunks WHERE page_id = NEW.page_id AND kind = 'ai';
END;

CREATE TRIGGER search_queue_ai_figure_delete AFTER DELETE ON ai_figures
WHEN OLD.model IS NOT NULL BEGIN
    DELETE FROM search_queue WHERE document_id = OLD.document_id AND page_no = OLD.page_no;
    INSERT INTO search_queue (document_id, page_no) VALUES (OLD.document_id, OLD.page_no);
    DELETE FROM ai_chunks WHERE page_id = OLD.page_id AND kind = 'ai';
END;
