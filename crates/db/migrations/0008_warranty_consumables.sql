-- ------------------------------------------------- warranty facts ----
-- When the warranty began (often the delivery date, not the purchase date)
-- and free-text notes on an extended warranty (provider, policy number,
-- what it covers). `warranty_end` exists since 0001.
ALTER TABLE devices ADD COLUMN warranty_start TEXT
    CHECK (warranty_start IS NULL OR date(warranty_start) = warranty_start);
ALTER TABLE devices ADD COLUMN warranty_notes TEXT
    CHECK (warranty_notes IS NULL OR length(warranty_notes) <= 2000);

-- ------------------------------------------------- device attachments ----
-- Receipts and warranty cards of a device: a photo or PDF kept as-is in the
-- content-addressed store (`sha256` names the stored file, like document
-- originals). They are facts about the device, not library documents: they
-- are not processed, searched or shown in the Inbox. The claim pack puts
-- them next to a generated summary. Deleting the device deletes the rows;
-- the server removes store files nothing else uses.
CREATE TABLE device_attachments (
    id           INTEGER PRIMARY KEY,
    device_id    INTEGER NOT NULL REFERENCES devices(id) ON DELETE CASCADE,
    kind         TEXT    NOT NULL CHECK (kind IN ('receipt', 'warranty_card')),
    sha256       TEXT    NOT NULL
                 CHECK (length(sha256) = 64 AND sha256 NOT GLOB '*[^0-9a-f]*'),
    mime         TEXT    NOT NULL
                 CHECK (mime IN ('application/pdf', 'image/jpeg', 'image/png', 'image/webp')),
    filename     TEXT    NOT NULL CHECK (length(trim(filename)) > 0),
    size         INTEGER NOT NULL CHECK (size > 0),
    created_by   INTEGER REFERENCES users(id) ON DELETE SET NULL,
    created_at   INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER))
);
CREATE INDEX device_attachments_device ON device_attachments(device_id, kind);
CREATE INDEX device_attachments_sha ON device_attachments(sha256);

-- ------------------------------------------------ fault & repair log ----
-- What went wrong with a device and what was done about it: date, what
-- happened, cost (minor units, as devices.price_cents) and who (the
-- technician, the shop, a family member: free text).
CREATE TABLE device_log (
    id           INTEGER PRIMARY KEY,
    device_id    INTEGER NOT NULL REFERENCES devices(id) ON DELETE CASCADE,
    kind         TEXT    NOT NULL CHECK (kind IN ('fault', 'repair')),
    date         TEXT    NOT NULL CHECK (date(date) = date),
    description  TEXT    NOT NULL CHECK (length(trim(description)) > 0),
    cost_cents   INTEGER CHECK (cost_cents IS NULL OR cost_cents >= 0),
    currency     TEXT    CHECK (currency IS NULL OR length(currency) = 3),
    who          TEXT,
    created_by   INTEGER REFERENCES users(id) ON DELETE SET NULL,
    created_at   INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER)),
    updated_at   INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER))
);
CREATE INDEX device_log_device ON device_log(device_id, date);

-- --------------------------------------- consumables & spare parts ----
-- Filters, descaler, bags, belts... per device. `interval_days` (optional)
-- says how often it is replaced; with `last_replaced` the UI shows when it
-- is due. `shopping` is its state on the household shopping list: NULL
-- (not on it), 'needed' (to buy) or 'bought' (checked off, shown struck
-- through until the list is cleared).
CREATE TABLE consumables (
    id             INTEGER PRIMARY KEY,
    device_id      INTEGER NOT NULL REFERENCES devices(id) ON DELETE CASCADE,
    name           TEXT    NOT NULL CHECK (length(trim(name)) > 0),
    part_number    TEXT,
    quantity       INTEGER NOT NULL DEFAULT 1 CHECK (quantity BETWEEN 1 AND 9999),
    shop_url       TEXT    CHECK (shop_url IS NULL OR shop_url LIKE 'http%'),
    last_replaced  TEXT    CHECK (last_replaced IS NULL OR date(last_replaced) = last_replaced),
    interval_days  INTEGER CHECK (interval_days IS NULL OR interval_days BETWEEN 1 AND 36500),
    shopping       TEXT    CHECK (shopping IS NULL OR shopping IN ('needed', 'bought')),
    shopping_at    INTEGER,
    created_at     INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER)),
    updated_at     INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER))
);
CREATE INDEX consumables_device ON consumables(device_id);
CREATE INDEX consumables_shopping ON consumables(shopping) WHERE shopping IS NOT NULL;

-- ------------------------------------- code cards: the page they lost ----
-- review: a confirmed or edited extracted card of a page that
-- vanished when its document got shorter keeps its text without a page
-- (page_no NULL). It remembers that page here, so when the document grows
-- back re-extraction re-attaches the card instead of adding a fresh
-- suggestion next to it.
ALTER TABLE code_cards ADD COLUMN lost_page_no INTEGER
    CHECK (lost_page_no IS NULL OR lost_page_no >= 1);
