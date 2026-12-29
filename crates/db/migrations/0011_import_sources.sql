-- ------------------------------------------- import sources ----
-- Where a document came from when it arrived through an import source:
-- `import_source` is 'watch' (the watch folder) or 'email' (IMAP),
-- `import_detail` a readable line for the Inbox ("E-mail from x, subject
-- y" / "Watch folder: Dishwasher/manual.pdf") and `device_hint` a device
-- name to suggest (the watch folder's subfolder name). Set only when the
-- import created the document; known content keeps what it had.
ALTER TABLE documents ADD COLUMN import_source TEXT
    CHECK (import_source IS NULL OR import_source IN ('watch', 'email'));
ALTER TABLE documents ADD COLUMN import_detail TEXT
    CHECK (import_detail IS NULL OR length(import_detail) <= 500);
ALTER TABLE documents ADD COLUMN device_hint TEXT
    CHECK (device_hint IS NULL OR length(device_hint) <= 200);

-- One row per import source. `config` holds the non-secret settings (JSON
-- object: folder, interval; for e-mail the server, account, mailbox,
-- sender allow-list and what to do with handled mail), `secret` the IMAP
-- password (never returned by the API), `state` what the poller must
-- remember across restarts (e-mail: UIDVALIDITY and the last handled UID
-- per mailbox). The rest is the status shown under Manage → Import
-- sources.
CREATE TABLE import_sources (
    source           TEXT    PRIMARY KEY CHECK (source IN ('watch', 'email')),
    enabled          INTEGER NOT NULL DEFAULT 0 CHECK (enabled IN (0, 1)),
    config           TEXT    NOT NULL DEFAULT '{}' CHECK (json_valid(config)),
    secret           TEXT,
    state            TEXT    NOT NULL DEFAULT '{}' CHECK (json_valid(state)),
    last_poll_at     INTEGER,
    last_success_at  INTEGER,
    last_error       TEXT,
    imported         INTEGER NOT NULL DEFAULT 0,
    duplicates       INTEGER NOT NULL DEFAULT 0,
    failed           INTEGER NOT NULL DEFAULT 0,
    ignored          INTEGER NOT NULL DEFAULT 0,
    last_import_at   INTEGER,
    updated_at       INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER))
) WITHOUT ROWID;
-- The watch folder is local (no network) and on by default; e-mail needs
-- a server, an account and an allow-list first.
INSERT INTO import_sources (source, enabled) VALUES ('watch', 1), ('email', 0);

-- "Document imported" webhooks say which import source brought it.
DROP TRIGGER notify_document_imported;
CREATE TRIGGER notify_document_imported AFTER INSERT ON documents BEGIN
    INSERT OR IGNORE INTO notify_deliveries (channel_id, event, dedupe_key, title, body, payload)
    SELECT c.id, 'document.imported',
           'document.imported:' || NEW.id || ':' || NEW.created_at,
           'Document imported', coalesce(NEW.title, NEW.original_filename),
           json_object('document', json_object(
               'id', NEW.id, 'title', coalesce(NEW.title, NEW.original_filename),
               'filename', NEW.original_filename, 'doc_type', NEW.doc_type,
               'status', NEW.status, 'source_url', NEW.source_url,
               'import_source', NEW.import_source))
      FROM notify_channels c
     WHERE c.enabled = 1 AND c.kind IN ('webhook', 'homeassistant')
       AND EXISTS (SELECT 1 FROM json_each(c.events) WHERE value = 'document.imported');
END;
