-- ---------------------------------------------- link documents ----
-- Web manuals and video links kept as documents without a stored file.
-- `kind` is 'file' (a stored original, content-addressed by sha256) or
-- 'link'. A link document still has a unique `sha256`: a random value that
-- names no store file (the column stays NOT NULL UNIQUE, so every existing
-- query keeps working); code that reads the store skips link documents.
-- Each link document has exactly one page row (page 1) whose text is built
-- from its title, notes, timestamp labels, URL and the snapshot's text, so
-- search, pins, stickers and recents work as for files (the search queue
-- triggers of 0002 index it).
ALTER TABLE documents ADD COLUMN kind TEXT NOT NULL DEFAULT 'file'
    CHECK (kind IN ('file', 'link'));

-- The link itself. `url` is unique: saving the same link again returns
-- the existing document (like content dedupe for files). `timestamps` is a
-- JSON array of {"seconds": n, "label": "..."} in display order. The
-- optional snapshot is one single-file HTML copy of the page (scripts
-- removed) in the content store; `snapshot_text` is its readable text for
-- search (capped by the server).
CREATE TABLE document_links (
    document_id      INTEGER PRIMARY KEY REFERENCES documents(id) ON DELETE CASCADE,
    url              TEXT    NOT NULL UNIQUE CHECK (length(url) BETWEEN 1 AND 2048),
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
CREATE INDEX document_links_snapshot ON document_links(snapshot_sha256);
