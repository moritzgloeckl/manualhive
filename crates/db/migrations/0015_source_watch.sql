-- ------------------------------------- provenance and link-rot watch ----
-- A document imported as the new revision of another keeps a link to it
-- (the old one is kept). "Newer version available" is the reverse lookup.
ALTER TABLE documents ADD COLUMN previous_version_id INTEGER
    REFERENCES documents (id) ON DELETE SET NULL;
CREATE INDEX documents_previous_version ON documents (previous_version_id)
    WHERE previous_version_id IS NOT NULL;

-- The weekly check of each document's source URL. `etag`, `last_modified`
-- and `size` describe the file our copy came from (the baseline the
-- conditional requests send); `remote_*` what the server answered when it
-- reported a different file. `finding` is the current finding (cleared
-- when the source is unchanged again); `finding_marker` identifies it
-- (the URL for "removed", the new validator for "new revision") so a
-- dismissed finding stays dismissed until a different one appears.
CREATE TABLE source_checks (
    document_id          INTEGER PRIMARY KEY REFERENCES documents (id) ON DELETE CASCADE,
    url                  TEXT NOT NULL,
    etag                 TEXT,
    last_modified        TEXT,
    size                 INTEGER,
    remote_etag          TEXT,
    remote_last_modified TEXT,
    remote_size          INTEGER,
    last_checked         INTEGER,
    next_check           INTEGER NOT NULL DEFAULT 0,
    last_outcome         TEXT CHECK (last_outcome IS NULL OR last_outcome IN
                             ('unchanged', 'removed', 'new_revision', 'skipped', 'error')),
    message              TEXT,
    finding              TEXT CHECK (finding IS NULL OR finding IN ('removed', 'new_revision')),
    finding_marker       TEXT,
    finding_at           INTEGER,
    dismissed            INTEGER NOT NULL DEFAULT 0 CHECK (dismissed IN (0, 1))
);
CREATE INDEX source_checks_next ON source_checks (next_check);
