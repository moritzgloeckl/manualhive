-- ------------------------------------------- annotations ----
-- Highlights (a run of words on a page) and sticky notes (a point on a
-- page), stored apart from the PDF. An annotation belongs to
-- its document, and so to the document's space: it moves and is
-- deleted with the document.
--
-- Anchoring: `quote` (the highlighted words, or for a note the word next
-- to its point), `prefix` and `suffix` (up to 32 characters of the page
-- text around it, without spaces) and `text_pos` (where it started in
-- that text) find it again after the page is re-processed (re-OCR, new
-- extraction). `rects` (normalized 0..1 boxes, origin top-left) and, for a
-- note, `x`/`y` are the position; when the text is no longer found the
-- position is kept and `approximate` is set.
--
-- `private`: visible to its author only (also not to admins in the app or
-- the API; backups and the export hold every annotation). A private
-- annotation whose author is deleted goes with them; household ones stay
-- without an author.
--
-- Existing data: nothing changes; the table starts empty.

CREATE TABLE annotations (
    id           INTEGER PRIMARY KEY,
    document_id  INTEGER NOT NULL REFERENCES documents(id) ON DELETE CASCADE,
    page_no      INTEGER NOT NULL CHECK (page_no >= 1),
    kind         TEXT    NOT NULL CHECK (kind IN ('highlight', 'note')),
    body         TEXT    NOT NULL DEFAULT '' CHECK (length(body) <= 2000),
    private      INTEGER NOT NULL DEFAULT 0 CHECK (private IN (0, 1)),
    author_id    INTEGER REFERENCES users(id) ON DELETE SET NULL,
    quote        TEXT    NOT NULL DEFAULT '' CHECK (length(quote) <= 2000),
    prefix       TEXT    NOT NULL DEFAULT '' CHECK (length(prefix) <= 64),
    suffix       TEXT    NOT NULL DEFAULT '' CHECK (length(suffix) <= 64),
    text_pos     INTEGER,
    rects        TEXT    NOT NULL DEFAULT '[]' CHECK (json_valid(rects)),
    x            REAL    CHECK (x IS NULL OR (x >= 0 AND x <= 1)),
    y            REAL    CHECK (y IS NULL OR (y >= 0 AND y <= 1)),
    approximate  INTEGER NOT NULL DEFAULT 0 CHECK (approximate IN (0, 1)),
    created_at   INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER)),
    updated_at   INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER)),
    -- A highlight has words; a note has a point and a text.
    CHECK (kind <> 'highlight' OR quote <> ''),
    CHECK (kind <> 'note' OR (x IS NOT NULL AND y IS NOT NULL AND body <> '')),
    -- Nobody could see a private annotation without an author.
    CHECK (private = 0 OR author_id IS NOT NULL)
);
CREATE INDEX annotations_page ON annotations(document_id, page_no);
CREATE INDEX annotations_author ON annotations(author_id);

-- A private annotation leaves with its author (no one else may see it).
CREATE TRIGGER annotations_private_author_delete BEFORE DELETE ON users
BEGIN
    DELETE FROM annotations WHERE private = 1 AND author_id = OLD.id;
END;
