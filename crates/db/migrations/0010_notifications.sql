-- ------------------------------------------------ notifications ----
-- Channels are configured by admins. `config` holds the non-secret settings
-- of the kind (JSON object: server address, topic, sender, ...); `secret`
-- the one secret (SMTP password, ntfy access token, Gotify app token,
-- webhook signing key, Home Assistant webhook id). The API never returns
-- `secret`, only whether it is set. `events` lists the event categories the
-- channel carries (JSON array: reminder, warranty, link_rot,
-- document.imported, document.processed, document.failed).
--
-- Personal channels (email, ntfy, gotify, apprise) only deliver to users who
-- opted in (notify_subscriptions); machine channels (webhook,
-- homeassistant) deliver every event they carry.
CREATE TABLE notify_channels (
    id          INTEGER PRIMARY KEY,
    name        TEXT    NOT NULL CHECK (length(trim(name)) BETWEEN 1 AND 100),
    kind        TEXT    NOT NULL CHECK (kind IN ('email', 'ntfy', 'gotify', 'apprise',
                                                 'webhook', 'homeassistant')),
    enabled     INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    config      TEXT    NOT NULL DEFAULT '{}' CHECK (json_valid(config)),
    secret      TEXT,
    events      TEXT    NOT NULL DEFAULT '[]' CHECK (json_valid(events)),
    created_by  INTEGER REFERENCES users(id) ON DELETE SET NULL,
    created_at  INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER)),
    updated_at  INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER))
);

-- A user's opt-in to a personal channel. `address` is where it goes for
-- that user: the e-mail address (email, required) or an own ntfy topic
-- (optional; the channel's topic otherwise).
CREATE TABLE notify_subscriptions (
    user_id     INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    channel_id  INTEGER NOT NULL REFERENCES notify_channels(id) ON DELETE CASCADE,
    address     TEXT    CHECK (address IS NULL OR length(address) BETWEEN 1 AND 320),
    created_at  INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER)),
    PRIMARY KEY (user_id, channel_id)
) WITHOUT ROWID;
CREATE INDEX notify_subscriptions_channel ON notify_subscriptions(channel_id);

-- Outbox and "last sent" memory in one: one row per message per channel
-- and destination. The scheduler inserts a row for each event it finds
-- (INSERT OR IGNORE on the unique key), so an event already queued or sent
-- (a restart between ticks, the next tick) is never queued again. Failed
-- sends are retried with backoff (`next_attempt_at`) until `status` is
-- 'failed'. `destination` is '' for the channel's own address. Old sent and
-- failed rows are pruned.
CREATE TABLE notify_deliveries (
    id               INTEGER PRIMARY KEY,
    channel_id       INTEGER NOT NULL REFERENCES notify_channels(id) ON DELETE CASCADE,
    user_id          INTEGER REFERENCES users(id) ON DELETE CASCADE,
    destination      TEXT    NOT NULL DEFAULT '',
    event            TEXT    NOT NULL,
    dedupe_key       TEXT    NOT NULL,
    title            TEXT    NOT NULL,
    body             TEXT    NOT NULL,
    payload          TEXT    NOT NULL DEFAULT '{}' CHECK (json_valid(payload)),
    status           TEXT    NOT NULL DEFAULT 'pending'
                     CHECK (status IN ('pending', 'sent', 'failed')),
    attempts         INTEGER NOT NULL DEFAULT 0,
    next_attempt_at  INTEGER NOT NULL DEFAULT 0,  -- ms; 0: send at once
    last_error       TEXT,
    created_at       INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER)),
    sent_at          INTEGER,
    UNIQUE (channel_id, destination, dedupe_key)
);
CREATE INDEX notify_deliveries_due ON notify_deliveries(status, next_attempt_at);
CREATE INDEX notify_deliveries_created ON notify_deliveries(created_at);

-- Document events for machine channels: queued in the same transaction as
-- the change, whichever way the document arrived (upload, URL import,
-- later watch folder and e-mail import) or was processed.
CREATE TRIGGER notify_document_imported AFTER INSERT ON documents BEGIN
    INSERT OR IGNORE INTO notify_deliveries (channel_id, event, dedupe_key, title, body, payload)
    SELECT c.id, 'document.imported',
           'document.imported:' || NEW.id || ':' || NEW.created_at,
           'Document imported', coalesce(NEW.title, NEW.original_filename),
           json_object('document', json_object(
               'id', NEW.id, 'title', coalesce(NEW.title, NEW.original_filename),
               'filename', NEW.original_filename, 'doc_type', NEW.doc_type,
               'status', NEW.status, 'source_url', NEW.source_url))
      FROM notify_channels c
     WHERE c.enabled = 1 AND c.kind IN ('webhook', 'homeassistant')
       AND EXISTS (SELECT 1 FROM json_each(c.events) WHERE value = 'document.imported');
END;

CREATE TRIGGER notify_document_status AFTER UPDATE OF status ON documents
    WHEN NEW.status IN ('ready', 'failed') AND OLD.status IS NOT NEW.status
BEGIN
    INSERT OR IGNORE INTO notify_deliveries (channel_id, event, dedupe_key, title, body, payload)
    SELECT c.id, e.event,
           e.event || ':' || NEW.id || ':' || NEW.updated_at,
           CASE NEW.status WHEN 'ready' THEN 'Document ready' ELSE 'Document could not be read' END,
           coalesce(NEW.title, NEW.original_filename)
               || CASE WHEN NEW.error IS NULL THEN '' ELSE ': ' || NEW.error END,
           json_object('document', json_object(
               'id', NEW.id, 'title', coalesce(NEW.title, NEW.original_filename),
               'filename', NEW.original_filename, 'doc_type', NEW.doc_type,
               'status', NEW.status, 'page_count', NEW.page_count, 'error', NEW.error,
               'source_url', NEW.source_url))
      FROM notify_channels c,
           (SELECT CASE NEW.status WHEN 'ready' THEN 'document.processed'
                                   ELSE 'document.failed' END AS event) e
     WHERE c.enabled = 1 AND c.kind IN ('webhook', 'homeassistant')
       AND EXISTS (SELECT 1 FROM json_each(c.events) WHERE value = e.event);
END;
