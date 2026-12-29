-- ------------------------------------------------ nameplate drafts ----
-- A photo of an appliance's nameplate (rating plate), waiting for review.
-- The photo is re-encoded on upload (EXIF orientation applied, all
-- metadata such as GPS dropped) and kept in the content store (`sha256`).
-- A `nameplate` job (jobs.nameplate_id) OCRs it and fills the fields;
-- `status` is 'pending' until then, 'ready' after, 'failed' when OCR failed
-- for good (the fields can still be filled by hand). Accepting a draft
-- creates a device, merging adds it to an existing device; both keep the
-- photo as a `nameplate` attachment of the device and delete the draft, as
-- does discarding. The same photo is one draft (`sha256` unique).
CREATE TABLE nameplate_drafts (
    id               INTEGER PRIMARY KEY,
    space_id         INTEGER NOT NULL REFERENCES spaces(id) ON DELETE CASCADE,
    sha256           TEXT    NOT NULL UNIQUE
                     CHECK (length(sha256) = 64 AND sha256 NOT GLOB '*[^0-9a-f]*'),
    size             INTEGER NOT NULL CHECK (size > 0),
    filename         TEXT    NOT NULL CHECK (length(trim(filename)) > 0),
    status           TEXT    NOT NULL DEFAULT 'pending'
                     CHECK (status IN ('pending', 'ready', 'failed')),
    error            TEXT,
    -- OCR text as read (rotation that read best), capped by the server.
    ocr_text         TEXT    NOT NULL DEFAULT '' CHECK (length(ocr_text) <= 20000),
    -- Rotation (degrees clockwise) the text was read at.
    rotation         INTEGER NOT NULL DEFAULT 0 CHECK (rotation IN (0, 90, 180, 270)),
    -- The fields: read by OCR, then editable by the user (`edited` = 1 once
    -- edited, so a later OCR run does not overwrite them).
    name             TEXT    CHECK (name IS NULL OR length(name) <= 200),
    brand            TEXT    CHECK (brand IS NULL OR length(brand) <= 200),
    model            TEXT    CHECK (model IS NULL OR length(model) <= 200),
    serial           TEXT    CHECK (serial IS NULL OR length(serial) <= 200),
    production_date  TEXT    CHECK (production_date IS NULL OR length(production_date) <= 40),
    device_type      TEXT    CHECK (device_type IS NULL OR length(device_type) <= 200),
    edited           INTEGER NOT NULL DEFAULT 0 CHECK (edited IN (0, 1)),
    created_by       INTEGER REFERENCES users(id) ON DELETE SET NULL,
    created_at       INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER)),
    updated_at       INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER))
);
CREATE INDEX nameplate_drafts_space ON nameplate_drafts(space_id, created_at);

-- Nameplate OCR jobs run on the ingest worker pool (bounded concurrency,
-- persistent, recovered after a crash). A job targets a document/page or,
-- for kind 'nameplate', a draft; the uniqueness of active jobs covers it.
ALTER TABLE jobs ADD COLUMN nameplate_id INTEGER
    REFERENCES nameplate_drafts(id) ON DELETE CASCADE;
CREATE INDEX jobs_nameplate ON jobs(nameplate_id);
DROP INDEX jobs_active_unique;
CREATE UNIQUE INDEX jobs_active_unique
    ON jobs(kind, ifnull(document_id, 0), ifnull(page_no, 0), ifnull(nameplate_id, 0))
    WHERE state IN ('queued', 'running');

-- ------------------------------------- nameplate photos of devices ----
-- Device attachments gain the kind 'nameplate' (the photo a device was
-- created or merged from). SQLite cannot change a CHECK, so the table is
-- rebuilt (nothing references it).
CREATE TABLE device_attachments_new (
    id           INTEGER PRIMARY KEY,
    device_id    INTEGER NOT NULL REFERENCES devices(id) ON DELETE CASCADE,
    kind         TEXT    NOT NULL CHECK (kind IN ('receipt', 'warranty_card', 'nameplate')),
    sha256       TEXT    NOT NULL
                 CHECK (length(sha256) = 64 AND sha256 NOT GLOB '*[^0-9a-f]*'),
    mime         TEXT    NOT NULL
                 CHECK (mime IN ('application/pdf', 'image/jpeg', 'image/png', 'image/webp')),
    filename     TEXT    NOT NULL CHECK (length(trim(filename)) > 0),
    size         INTEGER NOT NULL CHECK (size > 0),
    created_by   INTEGER REFERENCES users(id) ON DELETE SET NULL,
    created_at   INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER))
);
INSERT INTO device_attachments_new
    (id, device_id, kind, sha256, mime, filename, size, created_by, created_at)
    SELECT id, device_id, kind, sha256, mime, filename, size, created_by, created_at
    FROM device_attachments;
DROP TABLE device_attachments;
ALTER TABLE device_attachments_new RENAME TO device_attachments;
CREATE INDEX device_attachments_device ON device_attachments(device_id, kind);
CREATE INDEX device_attachments_sha ON device_attachments(sha256);
