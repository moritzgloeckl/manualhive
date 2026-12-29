-- ------------------------------------------------------- recall alerts ----
-- Official recall notices fetched by the opt-in weekly check (outbound
-- feature `recall`): US CPSC and EU Safety Gate. Only the fields the
-- matcher and the suggestion card need are kept; no pictures. Notices are
-- matched against devices locally; nothing about a device leaves the server.
CREATE TABLE recalls (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    source       TEXT    NOT NULL CHECK (source IN ('cpsc', 'safety_gate')),
    -- The source's own id (CPSC RecallID, Safety Gate case number).
    source_id    TEXT    NOT NULL CHECK (length(source_id) BETWEEN 1 AND 100),
    -- YYYY-MM-DD (recall date / publication date).
    recall_date  TEXT    CHECK (recall_date IS NULL OR date(recall_date) = recall_date),
    title        TEXT    NOT NULL CHECK (length(title) BETWEEN 1 AND 1000),
    -- Brand, manufacturer, importer and distributor names.
    brand        TEXT    NOT NULL DEFAULT '' CHECK (length(brand) <= 2000),
    -- Product names.
    product      TEXT    NOT NULL DEFAULT '' CHECK (length(product) <= 2000),
    -- The explicit model field(s).
    model        TEXT    NOT NULL DEFAULT '' CHECK (length(model) <= 4000),
    -- Free text that may name models (product descriptions, batch numbers).
    details      TEXT    NOT NULL DEFAULT '' CHECK (length(details) <= 8000),
    -- JSON array of the GTINs (EAN/UPC) listed, as written.
    barcodes     TEXT    NOT NULL DEFAULT '[]'
                 CHECK (json_valid(barcodes) AND json_type(barcodes) = 'array'),
    hazard       TEXT    NOT NULL DEFAULT '' CHECK (length(hazard) <= 4000),
    remedy       TEXT    NOT NULL DEFAULT '' CHECK (length(remedy) <= 4000),
    -- The official notice (http/https only, checked on the way in).
    url          TEXT    CHECK (url IS NULL OR url LIKE 'https://%' OR url LIKE 'http://%'),
    fetched_at   INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER)),
    UNIQUE (source, source_id)
);
CREATE INDEX recalls_date ON recalls(recall_date);

-- A device and a notice the matcher connected. `suggested` rows are shown
-- to editors only; `confirmed` ones to everyone who can see the device;
-- `dismissed` ones to no one, and they are never suggested again (the row
-- stays as long as the device and the notice do).
CREATE TABLE recall_matches (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    device_id    INTEGER NOT NULL REFERENCES devices(id) ON DELETE CASCADE,
    recall_id    INTEGER NOT NULL REFERENCES recalls(id) ON DELETE CASCADE,
    status       TEXT    NOT NULL DEFAULT 'suggested'
                 CHECK (status IN ('suggested', 'confirmed', 'dismissed')),
    confidence   TEXT    NOT NULL CHECK (confidence IN ('strong', 'likely', 'possible')),
    basis        TEXT    NOT NULL CHECK (basis IN ('barcode', 'model', 'family')),
    -- JSON array of the notice's text that matched (for highlighting).
    matched      TEXT    NOT NULL DEFAULT '[]'
                 CHECK (json_valid(matched) AND json_type(matched) = 'array'),
    -- 1: lowered because the device was bought well after the recall.
    purchase_note INTEGER NOT NULL DEFAULT 0 CHECK (purchase_note IN (0, 1)),
    created_at   INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER)),
    decided_at   INTEGER,
    decided_by   INTEGER REFERENCES users(id) ON DELETE SET NULL,
    UNIQUE (device_id, recall_id)
);
CREATE INDEX recall_matches_recall ON recall_matches(recall_id);
CREATE INDEX recall_matches_status ON recall_matches(status);

-- Safety Gate weekly reports already read (or given up on).
CREATE TABLE recall_reports (
    source       TEXT    NOT NULL CHECK (source IN ('safety_gate')),
    report_id    TEXT    NOT NULL CHECK (length(report_id) BETWEEN 1 AND 30),
    published    TEXT    CHECK (published IS NULL OR date(published) = published),
    -- done: read; failed: tried `attempts` times (given up after 3).
    state        TEXT    NOT NULL CHECK (state IN ('done', 'failed')),
    attempts     INTEGER NOT NULL DEFAULT 1,
    error        TEXT,
    updated_at   INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER)),
    PRIMARY KEY (source, report_id)
) WITHOUT ROWID;

-- The reserved outbound switch `recall_check` (never usable) is now
-- `recall`; an old value is dropped so the feature starts off (opt-in).
UPDATE settings SET value = json_remove(value, '$.recall_check')
 WHERE key = 'outbound_features' AND json_valid(value) AND json_type(value) = 'object';

-- Channels that carry the link-rot findings (a background watch, like
-- this one) carry recall suggestions too. Nothing is sent unless an
-- admin switches the recall check on.
UPDATE notify_channels SET events = json_insert(events, '$[#]', 'recall')
 WHERE EXISTS (SELECT 1 FROM json_each(events) WHERE value = 'link_rot')
   AND NOT EXISTS (SELECT 1 FROM json_each(events) WHERE value = 'recall');
