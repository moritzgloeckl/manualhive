-- ----------------------------------- Paperless-ngx and Homebox ----
-- `documents.kind` gains 'paperless' and `documents.import_source` gains
-- 'paperless' and 'homebox': both CHECK constraints are widened by the
-- migration code after this file (`migrate::widen_document_checks`), since
-- SQLite cannot alter a constraint and the documents table is referenced
-- by too many others to be rebuilt.

-- A document kept in Paperless-ngx and only linked here (kind
-- 'paperless'). Like a link document it has a random `sha256` that names
-- no store file; the file is fetched from Paperless on demand for viewing
-- (proxied, cached in data/cache/paperless with a size cap). Its page rows
-- hold Paperless's content text (split at form feeds), so search works.
-- `origin` is the Paperless server (scheme, host, port) the link was made
-- against: the file is only fetched from that server.
CREATE TABLE document_paperless (
    document_id    INTEGER PRIMARY KEY REFERENCES documents(id) ON DELETE CASCADE,
    paperless_id   INTEGER NOT NULL UNIQUE CHECK (paperless_id > 0),
    origin         TEXT    NOT NULL CHECK (length(origin) BETWEEN 1 AND 300),
    mime           TEXT,
    created_at     INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER)),
    updated_at     INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER))
);

-- Where an integration import came from ("paperless:12",
-- "homebox:<item>/<attachment>"): shown in search results as "already in
-- the library" and kept after a link is converted to an import.
ALTER TABLE documents ADD COLUMN external_ref TEXT
    CHECK (external_ref IS NULL OR length(external_ref) BETWEEN 1 AND 300);
CREATE INDEX documents_external_ref ON documents(external_ref) WHERE external_ref IS NOT NULL;

-- The Homebox item a device was created from, and its page in Homebox.
ALTER TABLE devices ADD COLUMN homebox_item_id TEXT
    CHECK (homebox_item_id IS NULL OR length(homebox_item_id) BETWEEN 1 AND 100);
ALTER TABLE devices ADD COLUMN homebox_url TEXT
    CHECK (homebox_url IS NULL OR length(homebox_url) BETWEEN 1 AND 2048);
CREATE UNIQUE INDEX devices_homebox_item ON devices(homebox_item_id)
    WHERE homebox_item_id IS NOT NULL;
