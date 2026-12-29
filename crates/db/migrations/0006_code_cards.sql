-- ------------------------------------------------------------ code cards ----
-- Error-code cards: what a code on an appliance's display means and how
-- to fix it, with the manual page that explains it.
--
-- Two origins:
-- * 'extracted': suggested by the ingest pipeline from an error-code table on
--   a page. Such a card belongs to its document page (device_id NULL) and is
--   shown on every device the document is linked to. `source_key` is the code
--   key as extracted; it never changes, so re-processing recognises the card
--   even after a user edited its code. Re-processing a page replaces only its
--   untouched suggestions (status 'suggested' and user_edited 0): confirmed,
--   hidden and edited cards survive.
-- * 'user': added by a user on a device page (device_id set), optionally
--   pointing at a page of a document.
--
-- `code` is the code as printed or typed (shown); `code_key` is
-- manualhive_core::normalize_code(code) (lookup: keypad, /api/codes/{code}).
CREATE TABLE code_cards (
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
    user_edited  INTEGER NOT NULL DEFAULT 0 CHECK (user_edited IN (0, 1)),
    created_at   INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER)),
    updated_at   INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER)),
    CHECK (page_no IS NULL OR document_id IS NOT NULL),
    CHECK (origin <> 'extracted' OR (device_id IS NULL AND document_id IS NOT NULL
                                     AND page_no IS NOT NULL AND source_key IS NOT NULL)),
    CHECK (origin <> 'user' OR (device_id IS NOT NULL AND source_key IS NULL))
);
CREATE UNIQUE INDEX code_cards_extracted
    ON code_cards(document_id, page_no, source_key) WHERE origin = 'extracted';
CREATE INDEX code_cards_device ON code_cards(device_id) WHERE device_id IS NOT NULL;
CREATE INDEX code_cards_document ON code_cards(document_id, page_no);
CREATE INDEX code_cards_key ON code_cards(code_key);

-- A user's card outlives the document it pointed at (it only loses the page
-- link); extracted cards go with their document (ON DELETE CASCADE).
CREATE TRIGGER code_cards_document_delete BEFORE DELETE ON documents BEGIN
    UPDATE code_cards SET document_id = NULL, page_no = NULL
     WHERE document_id = OLD.id AND origin = 'user';
END;
