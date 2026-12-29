-- ---------------------------- share link and annotation ids ----
-- A deleted share link's or annotation's id could be given to the next
-- new one (SQLite reuses the highest rowid once it is gone), so a page
-- still showing the old row could revoke, edit or delete a different one.
-- Both tables get AUTOINCREMENT ids, which are never handed out twice.
--
-- SQLite cannot add AUTOINCREMENT to a table, so both are rebuilt with
-- every row, index and trigger as before. Foreign keys are on during
-- migrations, and dropping a table deletes its rows first (which would
-- cascade into the view log), so the old share_links is renamed away
-- first: the view log follows it, is rebuilt against the new table, and
-- only then is the old table dropped, with nothing referring to it.
-- Triggers on other tables that name these tables are dropped first and
-- created again unchanged.
--
-- Existing data: every row is kept with its id. An id deleted before this
-- upgrade above the highest one left may still be handed out once.

DROP TRIGGER share_links_device_moved;
DROP TRIGGER share_links_same_space;
DROP TRIGGER share_links_technician_insert;
DROP TRIGGER share_links_technician_update;
DROP TRIGGER annotations_private_author_delete;
DROP INDEX share_links_space;
DROP INDEX share_links_device;
DROP INDEX share_links_location;
DROP INDEX share_link_views_link;
DROP INDEX annotations_page;
DROP INDEX annotations_author;

-- ------------------------------------------------------- share_links ----
ALTER TABLE share_links RENAME TO share_links_old;

CREATE TABLE share_links (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    space_id        INTEGER NOT NULL REFERENCES spaces(id) ON DELETE CASCADE,
    scope           TEXT    NOT NULL CHECK (scope IN ('device', 'location', 'space')),
    device_id       INTEGER REFERENCES devices(id) ON DELETE CASCADE,
    location_id     INTEGER REFERENCES locations(id) ON DELETE CASCADE,
    token_hash      TEXT    NOT NULL UNIQUE
                    CHECK (length(token_hash) = 64 AND token_hash NOT GLOB '*[^0-9a-f]*'),
    recipient       TEXT    NOT NULL CHECK (length(recipient) BETWEEN 1 AND 100),
    include_files   INTEGER NOT NULL DEFAULT 0 CHECK (include_files IN (0, 1)),
    allow_download  INTEGER NOT NULL DEFAULT 0
                    CHECK (allow_download IN (0, 1) AND (allow_download = 0 OR include_files = 1)),
    created_by      INTEGER REFERENCES users(id) ON DELETE SET NULL,
    created_at      INTEGER NOT NULL,
    expires_at      INTEGER NOT NULL CHECK (expires_at > created_at),
    revoked_at      INTEGER,
    view_count      INTEGER NOT NULL DEFAULT 0,
    last_view_at    INTEGER,
    kind            TEXT    NOT NULL DEFAULT 'share' CHECK (kind IN ('share', 'technician')),
    note            TEXT    CHECK (note IS NULL OR length(note) BETWEEN 1 AND 1000),
    CHECK ((scope = 'device') = (device_id IS NOT NULL)),
    CHECK ((scope = 'location') = (location_id IS NOT NULL))
);
INSERT INTO share_links
    (id, space_id, scope, device_id, location_id, token_hash, recipient, include_files,
     allow_download, created_by, created_at, expires_at, revoked_at, view_count,
     last_view_at, kind, note)
SELECT id, space_id, scope, device_id, location_id, token_hash, recipient, include_files,
       allow_download, created_by, created_at, expires_at, revoked_at, view_count,
       last_view_at, kind, note
FROM share_links_old;

-- The view log (it refers to share_links_old since the rename).
CREATE TABLE share_link_views_new (
    id          INTEGER PRIMARY KEY,
    link_id     INTEGER NOT NULL REFERENCES share_links(id) ON DELETE CASCADE,
    at          INTEGER NOT NULL,
    what        TEXT    NOT NULL CHECK (what IN ('overview', 'manual', 'download')),
    browser     TEXT    NOT NULL CHECK (length(browser) BETWEEN 1 AND 40),
    os          TEXT    NOT NULL CHECK (length(os) BETWEEN 1 AND 40)
);
INSERT INTO share_link_views_new (id, link_id, at, what, browser, os)
SELECT id, link_id, at, what, browser, os FROM share_link_views;
DROP TABLE share_link_views;
ALTER TABLE share_link_views_new RENAME TO share_link_views;
DROP TABLE share_links_old;

CREATE INDEX share_links_space ON share_links(space_id);
CREATE INDEX share_links_device ON share_links(device_id) WHERE device_id IS NOT NULL;
CREATE INDEX share_links_location ON share_links(location_id) WHERE location_id IS NOT NULL;
CREATE INDEX share_link_views_link ON share_link_views(link_id, id);

-- As in 0035 and 0036.
CREATE TRIGGER share_links_same_space BEFORE INSERT ON share_links
WHEN (NEW.device_id IS NOT NULL
      AND (SELECT space_id FROM devices WHERE id = NEW.device_id) IS NOT NEW.space_id)
  OR (NEW.location_id IS NOT NULL
      AND (SELECT space_id FROM locations WHERE id = NEW.location_id) IS NOT NEW.space_id)
BEGIN SELECT RAISE(ABORT, 'cross-space: device'); END;

CREATE TRIGGER share_links_device_moved AFTER UPDATE OF space_id ON devices
WHEN NEW.space_id IS NOT OLD.space_id
BEGIN
    DELETE FROM share_links WHERE device_id = NEW.id AND space_id IS NOT NEW.space_id;
END;

CREATE TRIGGER share_links_technician_insert BEFORE INSERT ON share_links
WHEN (NEW.kind = 'technician'
      AND (NEW.scope IS NOT 'device' OR NEW.device_id IS NULL
           OR NEW.expires_at - NEW.created_at > 14 * 86400000))
  OR (NEW.kind IS NOT 'technician' AND NEW.note IS NOT NULL)
BEGIN SELECT RAISE(ABORT, 'technician pass: one device, at most 14 days'); END;

CREATE TRIGGER share_links_technician_update
BEFORE UPDATE OF kind, scope, device_id, created_at, expires_at, note ON share_links
WHEN (NEW.kind = 'technician'
      AND (NEW.scope IS NOT 'device' OR NEW.device_id IS NULL
           OR NEW.expires_at - NEW.created_at > 14 * 86400000))
  OR (NEW.kind IS NOT 'technician' AND NEW.note IS NOT NULL)
BEGIN SELECT RAISE(ABORT, 'technician pass: one device, at most 14 days'); END;

-- ------------------------------------------------------- annotations ----
-- Nothing refers to annotations: rebuilt the usual way.
CREATE TABLE annotations_new (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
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
    editor_id    INTEGER REFERENCES users(id) ON DELETE SET NULL,
    CHECK (kind <> 'highlight' OR quote <> ''),
    CHECK (kind <> 'note' OR (x IS NOT NULL AND y IS NOT NULL AND body <> '')),
    CHECK (private = 0 OR author_id IS NOT NULL)
);
INSERT INTO annotations_new
    (id, document_id, page_no, kind, body, private, author_id, quote, prefix, suffix,
     text_pos, rects, x, y, approximate, created_at, updated_at, editor_id)
SELECT id, document_id, page_no, kind, body, private, author_id, quote, prefix, suffix,
       text_pos, rects, x, y, approximate, created_at, updated_at, editor_id
FROM annotations;
DROP TABLE annotations;
ALTER TABLE annotations_new RENAME TO annotations;

CREATE INDEX annotations_page ON annotations(document_id, page_no);
CREATE INDEX annotations_author ON annotations(author_id);

-- As in 0037.
CREATE TRIGGER annotations_private_author_delete BEFORE DELETE ON users
BEGIN
    DELETE FROM annotations WHERE private = 1 AND author_id = OLD.id;
END;
