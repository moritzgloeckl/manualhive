-- ------------------------------------------ AI text for pages and documents ----
-- AI ingest writes, per page and household language, a one- or two-sentence
-- summary, keywords and the questions the page answers; per document and
-- language an outline mapping sections to page ranges. AI text never
-- replaces the manual's text: it lives here, is indexed in its own search
-- fields (ranked below the real text) and carries its provenance (model,
-- prompt version, date). People review it: `edited` and `approved` rows are
-- never overwritten by a background run, `hidden` rows are never searched.
-- A re-run with the current model writes a `proposal` (JSON with the new
-- text and its provenance) next to the current text, which replaces it only
-- once someone accepts it.

CREATE TABLE ai_page_texts (
    id              INTEGER PRIMARY KEY,
    page_id         INTEGER NOT NULL REFERENCES pages(id) ON DELETE CASCADE,
    document_id     INTEGER NOT NULL REFERENCES documents(id) ON DELETE CASCADE,
    page_no         INTEGER NOT NULL CHECK (page_no >= 1),
    -- The language the text is written in (a household language).
    lang            TEXT    NOT NULL CHECK (length(lang) BETWEEN 2 AND 8),
    summary         TEXT    NOT NULL DEFAULT '' CHECK (length(summary) <= 2000),
    keywords        TEXT    NOT NULL DEFAULT '[]'
                    CHECK (json_valid(keywords) AND json_type(keywords) = 'array'),
    questions       TEXT    NOT NULL DEFAULT '[]'
                    CHECK (json_valid(questions) AND json_type(questions) = 'array'),
    status          TEXT    NOT NULL DEFAULT 'draft'
                    CHECK (status IN ('draft', 'approved', 'hidden', 'edited')),
    -- Provenance: `<provider id>/<model>`, the prompt version, when.
    model           TEXT    NOT NULL CHECK (length(model) BETWEEN 1 AND 300),
    prompt_version  INTEGER NOT NULL,
    generated_at    INTEGER NOT NULL,
    -- Items the grounding check dropped (a code or number not on the page).
    dropped         INTEGER NOT NULL DEFAULT 0 CHECK (dropped >= 0),
    edited_by       INTEGER REFERENCES users(id) ON DELETE SET NULL,
    edited_at       INTEGER,
    proposal        TEXT    CHECK (proposal IS NULL OR json_valid(proposal)),
    created_at      INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER)),
    updated_at      INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER)),
    UNIQUE (page_id, lang)
);
CREATE INDEX ai_page_texts_document ON ai_page_texts(document_id, page_no);

CREATE TABLE ai_document_texts (
    id              INTEGER PRIMARY KEY,
    document_id     INTEGER NOT NULL REFERENCES documents(id) ON DELETE CASCADE,
    lang            TEXT    NOT NULL CHECK (length(lang) BETWEEN 2 AND 8),
    -- `[{"title": …, "from": 8, "to": 19}, …]`, in page order.
    outline         TEXT    NOT NULL DEFAULT '[]'
                    CHECK (json_valid(outline) AND json_type(outline) = 'array'),
    status          TEXT    NOT NULL DEFAULT 'draft'
                    CHECK (status IN ('draft', 'approved', 'hidden', 'edited')),
    model           TEXT    NOT NULL CHECK (length(model) BETWEEN 1 AND 300),
    prompt_version  INTEGER NOT NULL,
    generated_at    INTEGER NOT NULL,
    dropped         INTEGER NOT NULL DEFAULT 0 CHECK (dropped >= 0),
    edited_by       INTEGER REFERENCES users(id) ON DELETE SET NULL,
    edited_at       INTEGER,
    proposal        TEXT    CHECK (proposal IS NULL OR json_valid(proposal)),
    created_at      INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER)),
    updated_at      INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER)),
    UNIQUE (document_id, lang)
);

-- Pages AI ingest leaves out, and why: written in a language nobody in the
-- household reads, generic safety boilerplate, or the model's answer for it
-- was unusable. A page whose text or language changes is looked at again.
CREATE TABLE ai_page_skips (
    page_id         INTEGER PRIMARY KEY REFERENCES pages(id) ON DELETE CASCADE,
    document_id     INTEGER NOT NULL REFERENCES documents(id) ON DELETE CASCADE,
    reason          TEXT    NOT NULL CHECK (reason IN ('language', 'boilerplate', 'failed')),
    at              INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER))
);
CREATE INDEX ai_page_skips_document ON ai_page_skips(document_id);

-- New page text: unreviewed AI text and skip decisions are made again;
-- reviewed (edited, approved) and hidden text stays.
CREATE TRIGGER ai_page_texts_page_text AFTER UPDATE OF text, lang ON pages
WHEN old.text IS NOT new.text OR old.lang IS NOT new.lang
BEGIN
    DELETE FROM ai_page_texts WHERE page_id = new.id AND status = 'draft' AND proposal IS NULL;
    DELETE FROM ai_page_skips WHERE page_id = new.id;
END;

-- The search index follows the AI text (a proposal is not searched).
CREATE TRIGGER search_queue_ai_page_insert AFTER INSERT ON ai_page_texts BEGIN
    DELETE FROM search_queue WHERE document_id = NEW.document_id AND page_no = NEW.page_no;
    INSERT INTO search_queue (document_id, page_no) VALUES (NEW.document_id, NEW.page_no);
    -- A new language joins the page's meaning-search chunk: it is made again.
    DELETE FROM ai_chunks WHERE page_id = NEW.page_id AND kind = 'ai';
END;

CREATE TRIGGER search_queue_ai_page_update
AFTER UPDATE OF summary, keywords, questions, status ON ai_page_texts BEGIN
    DELETE FROM search_queue WHERE document_id = NEW.document_id AND page_no = NEW.page_no;
    INSERT INTO search_queue (document_id, page_no) VALUES (NEW.document_id, NEW.page_no);
    -- Its meaning-search chunk is made again from the new text.
    DELETE FROM ai_chunks WHERE page_id = NEW.page_id AND kind = 'ai';
END;

CREATE TRIGGER search_queue_ai_page_delete AFTER DELETE ON ai_page_texts BEGIN
    DELETE FROM search_queue WHERE document_id = OLD.document_id AND page_no = OLD.page_no;
    INSERT INTO search_queue (document_id, page_no) VALUES (OLD.document_id, OLD.page_no);
    DELETE FROM ai_chunks WHERE page_id = OLD.page_id AND kind = 'ai';
END;

CREATE TRIGGER search_queue_ai_document_insert AFTER INSERT ON ai_document_texts BEGIN
    DELETE FROM search_queue WHERE document_id = NEW.document_id AND page_no = 0;
    INSERT INTO search_queue (document_id, page_no) VALUES (NEW.document_id, 0);
END;

CREATE TRIGGER search_queue_ai_document_update
AFTER UPDATE OF outline, status ON ai_document_texts BEGIN
    DELETE FROM search_queue WHERE document_id = NEW.document_id AND page_no = 0;
    INSERT INTO search_queue (document_id, page_no) VALUES (NEW.document_id, 0);
END;

CREATE TRIGGER search_queue_ai_document_delete AFTER DELETE ON ai_document_texts BEGIN
    DELETE FROM search_queue WHERE document_id = OLD.document_id AND page_no = 0;
    INSERT INTO search_queue (document_id, page_no) VALUES (OLD.document_id, 0);
END;
