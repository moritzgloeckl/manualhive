-- ------------------------------------------------------ synonym groups ----
-- Household synonyms: words that mean the same thing for this
-- household, e.g. descale / decalcify / entkalken / détartrer. Search expands
-- a query word with the other terms of its groups (stemmed per language, at a
-- lower weight than the word itself). `terms` is a JSON array of strings
-- (validated by manualhive_db::synonyms). `builtin` marks the seeded groups;
-- users may edit or delete them like their own (a deleted seed does not come
-- back: seeding happens once, here).
CREATE TABLE synonym_groups (
    id          INTEGER PRIMARY KEY,
    terms       TEXT    NOT NULL CHECK (length(terms) > 2),
    builtin     INTEGER NOT NULL DEFAULT 0 CHECK (builtin IN (0, 1)),
    created_at  INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER)),
    updated_at  INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER))
);

INSERT INTO synonym_groups (terms, builtin) VALUES
    ('["descale","decalcify","entkalken","détartrer","ontkalken","descalcificar"]', 1),
    ('["limescale","Kalk","calcaire","kalkaanslag"]', 1),
    ('["dishwasher","Geschirrspüler","Spülmaschine","lave-vaisselle","vaatwasser"]', 1),
    ('["cleaning","Reinigung","nettoyage","reiniging","limpieza"]', 1),
    ('["fault","Störung","panne","storing","avería"]', 1),
    ('["warranty","guarantee","Garantie","Gewährleistung","garantía"]', 1),
    ('["reset","zurücksetzen","réinitialiser","resetten","restablecer"]', 1),
    ('["detergent","Waschmittel","Spülmittel","détergent","wasmiddel","detergente"]', 1);

-- ------------------------------------------------- "My language only" ----
-- Per-user search preference: the ISO 639-1 code of the one household
-- language whose pages search shows (NULL: all languages).
ALTER TABLE users ADD COLUMN language_only TEXT
    CHECK (language_only IS NULL OR length(language_only) BETWEEN 2 AND 3);

-- ------------------------------------------- code cards: row ordinal ----
-- review fixes:
-- * The identity of an extracted card was (document, page, source_key), so a
--   code printed twice on one page (the EN and the DE row of a multilingual
--   table) kept only its first card. `source_ord` numbers the occurrences of a
--   key on its page (0, 1, ...) in extraction order and joins the identity.
-- * When a document gets shorter on re-processing, confirmed or edited cards
--   of vanished pages keep their text but lose their page (page_no NULL), so
--   an extracted card may now have no page.
-- SQLite cannot change CHECK constraints in place: the table is rebuilt (ids
-- kept). The trigger on documents names code_cards, so it is dropped first.
DROP TRIGGER code_cards_document_delete;

CREATE TABLE code_cards_new (
    id           INTEGER PRIMARY KEY,
    device_id    INTEGER REFERENCES devices(id) ON DELETE CASCADE,
    document_id  INTEGER REFERENCES documents(id) ON DELETE CASCADE,
    page_no      INTEGER CHECK (page_no IS NULL OR page_no >= 1),
    code         TEXT    NOT NULL CHECK (length(trim(code)) > 0),
    code_key     TEXT    NOT NULL CHECK (length(code_key) > 0),
    meaning      TEXT    NOT NULL DEFAULT '',
    remedy       TEXT    NOT NULL DEFAULT '',
    status       TEXT    NOT NULL DEFAULT 'suggested'
                 CHECK (status IN ('suggested', 'confirmed', 'hidden')),
    origin       TEXT    NOT NULL CHECK (origin IN ('extracted', 'user')),
    source_key   TEXT,
    source_ord   INTEGER CHECK (source_ord IS NULL OR source_ord >= 0),
    user_edited  INTEGER NOT NULL DEFAULT 0 CHECK (user_edited IN (0, 1)),
    created_at   INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER)),
    updated_at   INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER)),
    CHECK (page_no IS NULL OR document_id IS NOT NULL),
    CHECK (origin <> 'extracted' OR (device_id IS NULL AND document_id IS NOT NULL
                                     AND source_key IS NOT NULL AND source_ord IS NOT NULL)),
    CHECK (origin <> 'user' OR (device_id IS NOT NULL AND source_key IS NULL
                                AND source_ord IS NULL))
);

INSERT INTO code_cards_new (id, device_id, document_id, page_no, code, code_key, meaning,
        remedy, status, origin, source_key, source_ord, user_edited, created_at, updated_at)
    SELECT id, device_id, document_id, page_no, code, code_key, meaning, remedy, status,
           origin, source_key, CASE WHEN origin = 'extracted' THEN 0 END, user_edited,
           created_at, updated_at
      FROM code_cards;

DROP TABLE code_cards;
ALTER TABLE code_cards_new RENAME TO code_cards;

CREATE UNIQUE INDEX code_cards_extracted
    ON code_cards(document_id, page_no, source_key, source_ord)
    WHERE origin = 'extracted' AND page_no IS NOT NULL;
CREATE INDEX code_cards_device ON code_cards(device_id) WHERE device_id IS NOT NULL;
CREATE INDEX code_cards_document ON code_cards(document_id, page_no);
CREATE INDEX code_cards_key ON code_cards(code_key);

CREATE TRIGGER code_cards_document_delete BEFORE DELETE ON documents BEGIN
    UPDATE code_cards SET document_id = NULL, page_no = NULL
     WHERE document_id = OLD.id AND origin = 'user';
END;
