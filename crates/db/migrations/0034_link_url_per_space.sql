-- ----------------------------------- link URLs are unique per space ----
-- Saving a link whose URL is already a document returned that document
-- (0012), across spaces too: a member of one space learnt that another
-- space had saved a (guessable) URL. The same URL is now one document per
-- space: `url` loses its UNIQUE constraint, and the server looks for an
-- existing link only in the space the new one goes to. The table is
-- rebuilt (SQLite cannot drop a column constraint); nothing refers to it.
CREATE TABLE document_links_new (
    document_id      INTEGER PRIMARY KEY REFERENCES documents(id) ON DELETE CASCADE,
    url              TEXT    NOT NULL CHECK (length(url) BETWEEN 1 AND 2048),
    notes            TEXT    NOT NULL DEFAULT '' CHECK (length(notes) <= 10000),
    timestamps       TEXT    NOT NULL DEFAULT '[]'
                     CHECK (json_valid(timestamps) AND json_type(timestamps) = 'array'),
    snapshot_sha256  TEXT CHECK (snapshot_sha256 IS NULL OR
                         (length(snapshot_sha256) = 64 AND snapshot_sha256 NOT GLOB '*[^0-9a-f]*')),
    snapshot_size    INTEGER CHECK (snapshot_size IS NULL OR snapshot_size >= 0),
    snapshot_at      INTEGER,
    snapshot_text    TEXT    NOT NULL DEFAULT '',
    created_at       INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER)),
    updated_at       INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER)),
    CHECK ((snapshot_sha256 IS NULL) = (snapshot_size IS NULL))
);
INSERT INTO document_links_new
    (document_id, url, notes, timestamps, snapshot_sha256, snapshot_size, snapshot_at,
     snapshot_text, created_at, updated_at)
SELECT document_id, url, notes, timestamps, snapshot_sha256, snapshot_size, snapshot_at,
       snapshot_text, created_at, updated_at
FROM document_links;
DROP TABLE document_links;
ALTER TABLE document_links_new RENAME TO document_links;
CREATE INDEX document_links_snapshot ON document_links(snapshot_sha256);
CREATE INDEX document_links_url ON document_links(url);
