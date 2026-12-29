-- ------------------------------------------------ maintenance tasks ----
-- Recurring care of a device: "Descale every 3 months". The interval is a
-- calendar rule (`every` × `unit`); `next_due` is the next calendar date it
-- is due. Marking it done sets `last_done`, schedules `next_due` one
-- interval after the day it was done (months clamp to the month's end:
-- Jan 31 + 1 month = Feb 28/29) and adds a 'maintenance' entry to the
-- device log. A task may link the manual page it came from (document +
-- page, like pins: re-processing keeps the link; deleting the document
-- drops it). `source_key` is the suggestion it was approved from, if any.
-- The due/overdue list (Home now, notifications) reads
-- `maintenance_tasks_due`.
CREATE TABLE maintenance_tasks (
    id           INTEGER PRIMARY KEY,
    device_id    INTEGER NOT NULL REFERENCES devices(id) ON DELETE CASCADE,
    title        TEXT    NOT NULL CHECK (length(trim(title)) > 0 AND length(title) <= 200),
    every        INTEGER NOT NULL CHECK (every BETWEEN 1 AND 3650),
    unit         TEXT    NOT NULL CHECK (unit IN ('day', 'week', 'month', 'year')),
    next_due     TEXT    NOT NULL CHECK (date(next_due) = next_due),
    last_done    TEXT    CHECK (last_done IS NULL OR date(last_done) = last_done),
    assignee_id  INTEGER REFERENCES users(id) ON DELETE SET NULL,
    document_id  INTEGER REFERENCES documents(id) ON DELETE SET NULL,
    page_no      INTEGER CHECK (page_no IS NULL OR page_no >= 1),
    notes        TEXT    CHECK (notes IS NULL OR length(notes) <= 2000),
    source_key   TEXT,
    created_by   INTEGER REFERENCES users(id) ON DELETE SET NULL,
    created_at   INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER)),
    updated_at   INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER))
);
CREATE INDEX maintenance_tasks_device ON maintenance_tasks(device_id);
CREATE INDEX maintenance_tasks_due ON maintenance_tasks(next_due);

-- ------------------------------------------- suggestion decisions ----
-- Suggestions (intervals found in a device's manuals, tasks and
-- consumables of its category preset) are computed when asked for and are
-- never stored; only what a user decided about one is: approved (a task or
-- consumable was created from it) or dismissed. A decided suggestion is not
-- offered again, which also makes presets idempotent. Keys:
--   page:<document id>:<page no>:<hash of the quote>
--   preset:<preset id>:task:<key> / preset:<preset id>:consumable:<key>
CREATE TABLE maintenance_decisions (
    device_id   INTEGER NOT NULL REFERENCES devices(id) ON DELETE CASCADE,
    key         TEXT    NOT NULL CHECK (length(key) BETWEEN 1 AND 200),
    status      TEXT    NOT NULL CHECK (status IN ('approved', 'dismissed')),
    decided_by  INTEGER REFERENCES users(id) ON DELETE SET NULL,
    decided_at  INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER)),
    PRIMARY KEY (device_id, key)
) WITHOUT ROWID;

-- ------------------------------------- device log: maintenance entries ----
-- The log (0008) gains a third kind, 'maintenance' (a task marked done),
-- and the task it came from. SQLite cannot change a CHECK in place, so the
-- table is rebuilt; nothing references it.
CREATE TABLE device_log_new (
    id           INTEGER PRIMARY KEY,
    device_id    INTEGER NOT NULL REFERENCES devices(id) ON DELETE CASCADE,
    kind         TEXT    NOT NULL CHECK (kind IN ('fault', 'repair', 'maintenance')),
    date         TEXT    NOT NULL CHECK (date(date) = date),
    description  TEXT    NOT NULL CHECK (length(trim(description)) > 0),
    cost_cents   INTEGER CHECK (cost_cents IS NULL OR cost_cents >= 0),
    currency     TEXT    CHECK (currency IS NULL OR length(currency) = 3),
    who          TEXT,
    task_id      INTEGER REFERENCES maintenance_tasks(id) ON DELETE SET NULL,
    created_by   INTEGER REFERENCES users(id) ON DELETE SET NULL,
    created_at   INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER)),
    updated_at   INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER))
);
INSERT INTO device_log_new (id, device_id, kind, date, description, cost_cents, currency, who,
                            created_by, created_at, updated_at)
    SELECT id, device_id, kind, date, description, cost_cents, currency, who,
           created_by, created_at, updated_at
      FROM device_log;
DROP TABLE device_log;
ALTER TABLE device_log_new RENAME TO device_log;
CREATE INDEX device_log_device ON device_log(device_id, date);
CREATE INDEX device_log_task ON device_log(task_id) WHERE task_id IS NOT NULL;
