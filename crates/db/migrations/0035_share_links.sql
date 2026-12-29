-- ------------------------------------------- share links ----
-- Per-recipient links for people outside the household: a
-- device, a location (with its sub-locations) or a whole space ("house
-- manual"). The secret is shown once at creation; only its SHA-256 (hex)
-- is stored. A link has an expiry (at most 90 days after creation, checked
-- by the server), can be revoked at once (`revoked_at`) and counts its
-- views. Stored manual files reach the guest only when `include_files` is
-- set (rendered page images), the raw PDF only with `allow_download`.

CREATE TABLE share_links (
    id              INTEGER PRIMARY KEY,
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
    CHECK ((scope = 'device') = (device_id IS NOT NULL)),
    CHECK ((scope = 'location') = (location_id IS NOT NULL))
);
CREATE INDEX share_links_space ON share_links(space_id);
CREATE INDEX share_links_device ON share_links(device_id) WHERE device_id IS NOT NULL;
CREATE INDEX share_links_location ON share_links(location_id) WHERE location_id IS NOT NULL;

-- A link's device or location lives in the link's space.
CREATE TRIGGER share_links_same_space BEFORE INSERT ON share_links
WHEN (NEW.device_id IS NOT NULL
      AND (SELECT space_id FROM devices WHERE id = NEW.device_id) IS NOT NEW.space_id)
  OR (NEW.location_id IS NOT NULL
      AND (SELECT space_id FROM locations WHERE id = NEW.location_id) IS NOT NEW.space_id)
BEGIN SELECT RAISE(ABORT, 'cross-space: device'); END;

-- A device that moves to another space takes no link along: the links
-- made for it in the space it leaves go (with their view logs), so nobody
-- outside the old space sees their recipients and no guest follows it.
CREATE TRIGGER share_links_device_moved AFTER UPDATE OF space_id ON devices
WHEN NEW.space_id IS NOT OLD.space_id
BEGIN
    DELETE FROM share_links WHERE device_id = NEW.id AND space_id IS NOT NEW.space_id;
END;

-- The view log: when, what (the overview, a manual, the raw file) and a
-- coarse client (browser family and operating system). No address, no
-- full user agent. The server keeps the newest views of each link only.
CREATE TABLE share_link_views (
    id          INTEGER PRIMARY KEY,
    link_id     INTEGER NOT NULL REFERENCES share_links(id) ON DELETE CASCADE,
    at          INTEGER NOT NULL,
    what        TEXT    NOT NULL CHECK (what IN ('overview', 'manual', 'download')),
    browser     TEXT    NOT NULL CHECK (length(browser) BETWEEN 1 AND 40),
    os          TEXT    NOT NULL CHECK (length(os) BETWEEN 1 AND 40)
);
CREATE INDEX share_link_views_link ON share_link_views(link_id, id);
