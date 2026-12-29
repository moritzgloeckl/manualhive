-- -------------------------------------------- smart import ----
-- What the AI read on an Inbox document (its first pages) or a nameplate
-- photo: brand, model, device type, document type (documents) and serial
-- (nameplates). One row per target, replaced when the AI reads it again.
-- Nothing here is ever applied by itself: the Inbox and the nameplate
-- review show it next to the rule-based suggestions, labelled as AI, and a
-- user decides. `flags` (JSON object field → reason) marks values the
-- check refused to offer as a fill, e.g. a model number the AI claims that
-- is not in the photo's OCR or the document's text ("not_in_text").
-- `source_hash` names the text/photo it was read from, so a changed OCR
-- result or reprocessed document is read again.
CREATE TABLE ai_import_suggestions (
    id              INTEGER PRIMARY KEY,
    document_id     INTEGER REFERENCES documents(id) ON DELETE CASCADE,
    nameplate_id    INTEGER REFERENCES nameplate_drafts(id) ON DELETE CASCADE,
    brand           TEXT    CHECK (brand IS NULL OR length(brand) <= 200),
    model           TEXT    CHECK (model IS NULL OR length(model) <= 200),
    serial          TEXT    CHECK (serial IS NULL OR length(serial) <= 200),
    device_type     TEXT    CHECK (device_type IS NULL OR length(device_type) <= 200),
    doc_type        TEXT    CHECK (doc_type IS NULL OR length(doc_type) <= 40),
    flags           TEXT    NOT NULL DEFAULT '{}',
    source_hash     TEXT    NOT NULL,
    model_id        TEXT    NOT NULL,
    prompt_version  INTEGER NOT NULL,
    generated_at    INTEGER NOT NULL,
    CHECK ((document_id IS NULL) <> (nameplate_id IS NULL))
);
CREATE UNIQUE INDEX ai_import_suggestions_document
    ON ai_import_suggestions(document_id) WHERE document_id IS NOT NULL;
CREATE UNIQUE INDEX ai_import_suggestions_nameplate
    ON ai_import_suggestions(nameplate_id) WHERE nameplate_id IS NOT NULL;

-- ---------------------------------- structured extraction ----
-- Error codes (cards), maintenance intervals (tasks) and parts
-- or consumables the AI found on a page, each with the verbatim
-- quote of the page it rests on (checked: the quote stands on the page
-- inside one line, and every code and number of the item is in it).
-- Suggestions only: readers never see them. An editor accepts one (it
-- becomes a confirmed card, a task or a consumable, with the text the
-- editor accepted; `result_id` names it) or dismisses it. A new run
-- replaces only the open suggestions of a page; decided ones stay, and
-- their `key` keeps the same item from being suggested again.
-- `fields` (JSON) by kind:
--   code: {code, meaning, remedy}
--   task: {title, every, unit, usage}
--   part: {name, part_number}
CREATE TABLE ai_extractions (
    id              INTEGER PRIMARY KEY,
    document_id     INTEGER NOT NULL REFERENCES documents(id) ON DELETE CASCADE,
    page_no         INTEGER NOT NULL CHECK (page_no >= 1),
    kind            TEXT    NOT NULL CHECK (kind IN ('code', 'task', 'part')),
    key             TEXT    NOT NULL CHECK (length(key) BETWEEN 1 AND 300),
    fields          TEXT    NOT NULL,
    quote           TEXT    NOT NULL CHECK (length(quote) BETWEEN 1 AND 1000),
    status          TEXT    NOT NULL DEFAULT 'suggested'
                    CHECK (status IN ('suggested', 'accepted', 'dismissed')),
    result_id       INTEGER,
    decided_by      INTEGER REFERENCES users(id) ON DELETE SET NULL,
    decided_at      INTEGER,
    model_id        TEXT    NOT NULL,
    prompt_version  INTEGER NOT NULL,
    generated_at    INTEGER NOT NULL
);
CREATE UNIQUE INDEX ai_extractions_key ON ai_extractions(document_id, page_no, kind, key);
CREATE INDEX ai_extractions_open ON ai_extractions(document_id) WHERE status = 'suggested';
