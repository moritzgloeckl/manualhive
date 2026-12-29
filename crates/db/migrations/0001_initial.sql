-- Manual Hive schema v1. SQLite is the source of truth; the Tantivy index,
-- the readable mirror, the export and the caches are derived from it.
--
-- Conventions:
-- * ids are INTEGER PRIMARY KEY (rowid aliases), except labels (short human id).
-- * timestamps are INTEGER milliseconds since the Unix epoch (UTC).
-- * calendar dates (purchase date, warranty end) are TEXT 'YYYY-MM-DD'.
-- * booleans are INTEGER 0/1 with CHECK constraints.
-- * JSON columns are TEXT with CHECK (json_valid(...)).
-- * page references use (document_id, page_no) instead of pages.id, so that
--   re-processing a document (which replaces its page rows) keeps pins, notes,
--   labels and recents intact.

-- ---------------------------------------------------------------- spaces ----
CREATE TABLE spaces (
    id          INTEGER PRIMARY KEY,
    name        TEXT    NOT NULL CHECK (length(trim(name)) > 0),
    slug        TEXT    NOT NULL UNIQUE CHECK (length(slug) > 0),
    sort        INTEGER NOT NULL DEFAULT 0,
    created_at  INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER)),
    updated_at  INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER))
);

-- The default space; every install has it.
INSERT INTO spaces (id, name, slug) VALUES (1, 'Home', 'home');

-- -------------------------------------------------------------- locations ----
-- Nestable. Deleting a location moves its children and devices to the parent
-- level (SET NULL) instead of deleting them.
CREATE TABLE locations (
    id          INTEGER PRIMARY KEY,
    space_id    INTEGER NOT NULL REFERENCES spaces(id) ON DELETE CASCADE,
    parent_id   INTEGER REFERENCES locations(id) ON DELETE SET NULL,
    name        TEXT    NOT NULL CHECK (length(trim(name)) > 0),
    sort        INTEGER NOT NULL DEFAULT 0,
    created_at  INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER)),
    updated_at  INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER)),
    CHECK (parent_id IS NULL OR parent_id <> id)
);
CREATE INDEX locations_space ON locations(space_id);
CREATE INDEX locations_parent ON locations(parent_id);

-- ----------------------------------------------------------------- brands ----
-- `normalized` is manualhive_core::normalize_brand(name).
CREATE TABLE brands (
    id          INTEGER PRIMARY KEY,
    name        TEXT    NOT NULL CHECK (length(trim(name)) > 0),
    normalized  TEXT    NOT NULL UNIQUE CHECK (length(normalized) > 0),
    created_at  INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER))
);

-- Extra spellings mapping to a brand (normalized keys).
CREATE TABLE brand_aliases (
    alias       TEXT    PRIMARY KEY CHECK (length(alias) > 0),
    brand_id    INTEGER NOT NULL REFERENCES brands(id) ON DELETE CASCADE
) WITHOUT ROWID;
CREATE INDEX brand_aliases_brand ON brand_aliases(brand_id);

-- ---------------------------------------------------------------- devices ----
-- `model_normalized` is manualhive_core::normalize_model(model).
CREATE TABLE devices (
    id                INTEGER PRIMARY KEY,
    space_id          INTEGER NOT NULL REFERENCES spaces(id) ON DELETE CASCADE,
    location_id       INTEGER REFERENCES locations(id) ON DELETE SET NULL,
    brand_id          INTEGER REFERENCES brands(id) ON DELETE SET NULL,
    name              TEXT    NOT NULL CHECK (length(trim(name)) > 0),
    category          TEXT,
    device_type       TEXT,
    model             TEXT,
    model_normalized  TEXT,
    serial            TEXT,
    purchase_date     TEXT CHECK (purchase_date IS NULL OR date(purchase_date) = purchase_date),
    price_cents       INTEGER,
    currency          TEXT CHECK (currency IS NULL OR length(currency) = 3),
    seller            TEXT,
    warranty_end      TEXT CHECK (warranty_end IS NULL OR date(warranty_end) = warranty_end),
    custom_fields     TEXT    NOT NULL DEFAULT '{}'
                      CHECK (json_valid(custom_fields) AND json_type(custom_fields) = 'object'),
    created_at        INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER)),
    updated_at        INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER))
);
CREATE INDEX devices_space ON devices(space_id);
CREATE INDEX devices_location ON devices(location_id);
CREATE INDEX devices_brand_model ON devices(brand_id, model_normalized);

-- -------------------------------------------------------------- documents ----
-- One stored file (content-addressed by sha256 under data/store/sha256/ab/…).
-- Documents are never deleted by cascades from devices: a document with no
-- device link is in the Inbox.
CREATE TABLE documents (
    id                 INTEGER PRIMARY KEY,
    space_id           INTEGER NOT NULL REFERENCES spaces(id) ON DELETE CASCADE,
    sha256             TEXT    NOT NULL UNIQUE
                       CHECK (length(sha256) = 64 AND sha256 NOT GLOB '*[^0-9a-f]*'),
    size               INTEGER NOT NULL CHECK (size >= 0),
    mime               TEXT    NOT NULL,
    original_filename  TEXT    NOT NULL,
    title              TEXT,
    doc_type           TEXT    NOT NULL DEFAULT 'other' CHECK (doc_type IN (
                           'manual', 'quick_guide', 'service_manual', 'spec_sheet',
                           'warranty', 'receipt', 'parts_diagram', 'installation',
                           'safety', 'web_manual', 'video', 'other')),
    -- provenance
    source_url         TEXT,
    retrieved_at       INTEGER,
    official           INTEGER NOT NULL DEFAULT 0 CHECK (official IN (0, 1)),
    link_type          TEXT CHECK (link_type IS NULL OR link_type IN (
                           'manual', 'quick_start', 'repair_info', 'safety', 'other')),
    -- processing (filled by the ingest pipeline)
    status             TEXT    NOT NULL DEFAULT 'pending'
                       CHECK (status IN ('pending', 'processing', 'ready', 'failed')),
    error              TEXT,
    page_count         INTEGER CHECK (page_count IS NULL OR page_count >= 0),
    pdf_metadata       TEXT CHECK (pdf_metadata IS NULL OR json_valid(pdf_metadata)),
    created_at         INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER)),
    updated_at         INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER))
);
CREATE INDEX documents_space ON documents(space_id);
CREATE INDEX documents_status ON documents(status);

-- m:n devices <-> documents. Deleting either side removes only the link.
CREATE TABLE device_documents (
    device_id    INTEGER NOT NULL REFERENCES devices(id) ON DELETE CASCADE,
    document_id  INTEGER NOT NULL REFERENCES documents(id) ON DELETE CASCADE,
    sort         INTEGER NOT NULL DEFAULT 0,
    created_at   INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER)),
    PRIMARY KEY (device_id, document_id)
) WITHOUT ROWID;
CREATE INDEX device_documents_document ON device_documents(document_id);

-- ------------------------------------------------------------------ pages ----
-- One row per PDF page (page_no is 1-based). `words` is a JSON array of word
-- boxes with coordinates normalized to 0..1 of the page:
--   [{"t":"Error","x":0.1,"y":0.2,"w":0.05,"h":0.01}, ...]
-- `lang` is an ISO 639-1 code (or NULL when unknown).
CREATE TABLE pages (
    id              INTEGER PRIMARY KEY,
    document_id     INTEGER NOT NULL REFERENCES documents(id) ON DELETE CASCADE,
    page_no         INTEGER NOT NULL CHECK (page_no >= 1),
    text            TEXT    NOT NULL DEFAULT '',
    words           TEXT    NOT NULL DEFAULT '[]'
                    CHECK (json_valid(words) AND json_type(words) = 'array'),
    lang            TEXT,
    has_text_layer  INTEGER NOT NULL DEFAULT 0 CHECK (has_text_layer IN (0, 1)),
    ocr             INTEGER NOT NULL DEFAULT 0 CHECK (ocr IN (0, 1)),
    width_pt        REAL,
    height_pt       REAL,
    created_at      INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER)),
    updated_at      INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER)),
    UNIQUE (document_id, page_no)
);

-- Error/status codes found on a page. `normalized` is the canonical (OCR-folded)
-- form used for lookup and search.
CREATE TABLE codes (
    id          INTEGER PRIMARY KEY,
    page_id     INTEGER NOT NULL REFERENCES pages(id) ON DELETE CASCADE,
    raw         TEXT    NOT NULL,
    normalized  TEXT    NOT NULL
);
CREATE INDEX codes_page ON codes(page_id);
CREATE INDEX codes_normalized ON codes(normalized);

-- Table of contents (PDF bookmarks), nestable; `ord` keeps document order.
CREATE TABLE toc_entries (
    id           INTEGER PRIMARY KEY,
    document_id  INTEGER NOT NULL REFERENCES documents(id) ON DELETE CASCADE,
    parent_id    INTEGER REFERENCES toc_entries(id) ON DELETE CASCADE,
    ord          INTEGER NOT NULL,
    level        INTEGER NOT NULL DEFAULT 0 CHECK (level >= 0),
    title        TEXT    NOT NULL,
    page_no      INTEGER CHECK (page_no IS NULL OR page_no >= 1)
);
CREATE INDEX toc_entries_document ON toc_entries(document_id, ord);

-- -------------------------------------------------------- users & access ----
CREATE TABLE users (
    id             INTEGER PRIMARY KEY,
    username       TEXT    NOT NULL UNIQUE COLLATE NOCASE CHECK (length(trim(username)) > 0),
    display_name   TEXT,
    password_hash  TEXT,
    role           TEXT    NOT NULL CHECK (role IN ('admin', 'editor', 'reader')),
    disabled       INTEGER NOT NULL DEFAULT 0 CHECK (disabled IN (0, 1)),
    created_at     INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER)),
    updated_at     INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER))
);

-- Only a hash of the session secret is stored.
CREATE TABLE sessions (
    id            INTEGER PRIMARY KEY,
    token_hash    TEXT    NOT NULL UNIQUE,
    user_id       INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    created_at    INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER)),
    last_seen_at  INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER)),
    expires_at    INTEGER NOT NULL,
    user_agent    TEXT
);
CREATE INDEX sessions_user ON sessions(user_id);
CREATE INDEX sessions_expires ON sessions(expires_at);

-- Bearer tokens; only a hash is stored, `prefix` helps users recognise tokens.
CREATE TABLE api_tokens (
    id            INTEGER PRIMARY KEY,
    user_id       INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name          TEXT    NOT NULL,
    token_hash    TEXT    NOT NULL UNIQUE,
    prefix        TEXT    NOT NULL,
    created_at    INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER)),
    last_used_at  INTEGER,
    expires_at    INTEGER,
    revoked_at    INTEGER
);
CREATE INDEX api_tokens_user ON api_tokens(user_id);

-- ------------------------------------------------------------------- jobs ----
-- Persistent work queue. A job targets a document and optionally one page
-- (per-page stages). Workers claim a job by setting state='running' and
-- locked_at; on restart, stale 'running' jobs go back to 'queued'.
CREATE TABLE jobs (
    id           INTEGER PRIMARY KEY,
    kind         TEXT    NOT NULL,
    document_id  INTEGER REFERENCES documents(id) ON DELETE CASCADE,
    page_no      INTEGER CHECK (page_no IS NULL OR page_no >= 1),
    state        TEXT    NOT NULL DEFAULT 'queued'
                 CHECK (state IN ('queued', 'running', 'done', 'failed', 'cancelled')),
    priority     INTEGER NOT NULL DEFAULT 0,
    attempts     INTEGER NOT NULL DEFAULT 0,
    max_attempts INTEGER NOT NULL DEFAULT 3,
    payload      TEXT    NOT NULL DEFAULT '{}' CHECK (json_valid(payload)),
    error        TEXT,
    run_after    INTEGER NOT NULL DEFAULT 0,
    locked_at    INTEGER,
    created_at   INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER)),
    updated_at   INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER)),
    finished_at  INTEGER
);
CREATE INDEX jobs_pick ON jobs(state, priority DESC, run_after, id);
CREATE INDEX jobs_document ON jobs(document_id);
-- At most one pending/running job per (kind, document, page).
CREATE UNIQUE INDEX jobs_active_unique
    ON jobs(kind, ifnull(document_id, 0), ifnull(page_no, 0))
    WHERE state IN ('queued', 'running');

-- --------------------------------------------------------------- settings ----
-- Key/value store, values are JSON (household languages, outbound feature
-- switches, public base URL, search index schema version, ...).
CREATE TABLE settings (
    key         TEXT    PRIMARY KEY,
    value       TEXT    NOT NULL CHECK (json_valid(value)),
    updated_at  INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER))
) WITHOUT ROWID;

-- ------------------------------------------------- per-device annotations ----
CREATE TABLE pinned_pages (
    id           INTEGER PRIMARY KEY,
    device_id    INTEGER NOT NULL REFERENCES devices(id) ON DELETE CASCADE,
    document_id  INTEGER NOT NULL REFERENCES documents(id) ON DELETE CASCADE,
    page_no      INTEGER NOT NULL CHECK (page_no >= 1),
    title        TEXT    NOT NULL CHECK (length(trim(title)) > 0),
    sort         INTEGER NOT NULL DEFAULT 0,
    created_by   INTEGER REFERENCES users(id) ON DELETE SET NULL,
    created_at   INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER)),
    updated_at   INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER))
);
CREATE INDEX pinned_pages_device ON pinned_pages(device_id, sort);
CREATE INDEX pinned_pages_document ON pinned_pages(document_id);

-- Markdown notes on a device, a document, or a document page.
CREATE TABLE notes (
    id           INTEGER PRIMARY KEY,
    device_id    INTEGER REFERENCES devices(id) ON DELETE CASCADE,
    document_id  INTEGER REFERENCES documents(id) ON DELETE CASCADE,
    page_no      INTEGER CHECK (page_no IS NULL OR page_no >= 1),
    body         TEXT    NOT NULL,
    author_id    INTEGER REFERENCES users(id) ON DELETE SET NULL,
    created_at   INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER)),
    updated_at   INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER)),
    CHECK (device_id IS NOT NULL OR document_id IS NOT NULL),
    CHECK (page_no IS NULL OR document_id IS NOT NULL)
);
CREATE INDEX notes_device ON notes(device_id);
CREATE INDEX notes_document_page ON notes(document_id, page_no);

-- Per-user favorites: exactly one of device/document.
CREATE TABLE favorites (
    id           INTEGER PRIMARY KEY,
    user_id      INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    device_id    INTEGER REFERENCES devices(id) ON DELETE CASCADE,
    document_id  INTEGER REFERENCES documents(id) ON DELETE CASCADE,
    sort         INTEGER NOT NULL DEFAULT 0,
    created_at   INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER)),
    CHECK ((device_id IS NULL) <> (document_id IS NULL))
);
CREATE UNIQUE INDEX favorites_device ON favorites(user_id, device_id) WHERE device_id IS NOT NULL;
CREATE UNIQUE INDEX favorites_document ON favorites(user_id, document_id) WHERE document_id IS NOT NULL;

-- Per-user recently opened devices/documents/pages (one row per target,
-- viewed_at bumped on revisit).
CREATE TABLE recents (
    id           INTEGER PRIMARY KEY,
    user_id      INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    device_id    INTEGER REFERENCES devices(id) ON DELETE CASCADE,
    document_id  INTEGER REFERENCES documents(id) ON DELETE CASCADE,
    page_no      INTEGER CHECK (page_no IS NULL OR page_no >= 1),
    viewed_at    INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER)),
    CHECK (device_id IS NOT NULL OR document_id IS NOT NULL)
);
CREATE UNIQUE INDEX recents_target
    ON recents(user_id, ifnull(device_id, 0), ifnull(document_id, 0), ifnull(page_no, 0));
CREATE INDEX recents_user_time ON recents(user_id, viewed_at DESC);

-- ----------------------------------------------------------------- labels ----
-- QR/NFC stickers. The id is the short human-readable Crockford base32 code
-- printed on the sticker. Stickers outlive their target: deleting the device or
-- pinned page leaves the label unassigned (re-pointable).
CREATE TABLE labels (
    id              TEXT    PRIMARY KEY
                    CHECK (length(id) BETWEEN 4 AND 6 AND id NOT GLOB '*[^0-9ABCDEFGHJKMNPQRSTVWXYZ]*'),
    space_id        INTEGER NOT NULL REFERENCES spaces(id) ON DELETE CASCADE,
    device_id       INTEGER REFERENCES devices(id) ON DELETE SET NULL,
    pinned_page_id  INTEGER REFERENCES pinned_pages(id) ON DELETE SET NULL,
    caption         TEXT,
    created_at      INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER)),
    updated_at      INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER)),
    CHECK (device_id IS NULL OR pinned_page_id IS NULL)
) WITHOUT ROWID;
CREATE INDEX labels_device ON labels(device_id);
CREATE INDEX labels_pinned_page ON labels(pinned_page_id);

-- ------------------------------------------------------- house essentials ----
-- Not tied to a device: shut-offs, fuse box map, router reset ... Optionally
-- points at a location and/or a document page.
CREATE TABLE house_essentials (
    id           INTEGER PRIMARY KEY,
    space_id     INTEGER NOT NULL REFERENCES spaces(id) ON DELETE CASCADE,
    title        TEXT    NOT NULL CHECK (length(trim(title)) > 0),
    body         TEXT    NOT NULL DEFAULT '',
    location_id  INTEGER REFERENCES locations(id) ON DELETE SET NULL,
    document_id  INTEGER REFERENCES documents(id) ON DELETE SET NULL,
    page_no      INTEGER CHECK (page_no IS NULL OR page_no >= 1),
    sort         INTEGER NOT NULL DEFAULT 0,
    created_at   INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER)),
    updated_at   INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER))
);
CREATE INDEX house_essentials_space ON house_essentials(space_id, sort);

-- ------------------------------------------------------ outbound ledger ----
-- Every request Manual Hive makes to the outside world.
CREATE TABLE outbound_requests (
    id           INTEGER PRIMARY KEY,
    feature      TEXT    NOT NULL,
    method       TEXT    NOT NULL DEFAULT 'GET',
    host         TEXT    NOT NULL,
    url          TEXT,
    status       INTEGER,
    error        TEXT,
    bytes        INTEGER,
    duration_ms  INTEGER,
    user_id      INTEGER REFERENCES users(id) ON DELETE SET NULL,
    started_at   INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER))
);
CREATE INDEX outbound_requests_time ON outbound_requests(started_at DESC);
CREATE INDEX outbound_requests_feature ON outbound_requests(feature, started_at DESC);
