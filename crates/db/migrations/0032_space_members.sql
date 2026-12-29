-- ------------------------------------------- space membership ----
-- Who may see which space, with which role there. A global admin sees and
-- edits every space whatever this table says; for everyone else a space
-- is visible only with a row here, and the role is the lower of this row's
-- role and the user's own role (an editor can be a reader in one space; a
-- reader is a reader everywhere).

CREATE TABLE space_members (
    space_id    INTEGER NOT NULL REFERENCES spaces(id) ON DELETE CASCADE,
    user_id     INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    role        TEXT    NOT NULL CHECK (role IN ('editor', 'reader')),
    created_at  INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER)),
    PRIMARY KEY (space_id, user_id)
) WITHOUT ROWID;
CREATE INDEX space_members_user ON space_members(user_id);

-- Existing installs: every user is a member of every existing space (in
-- practice the one space "Home") with today's role, so nothing changes.
INSERT INTO space_members (space_id, user_id, role)
SELECT s.id, u.id, CASE u.role WHEN 'reader' THEN 'reader' ELSE 'editor' END
FROM spaces s CROSS JOIN users u;

-- New users (admin-created, first admin, OIDC or trusted-header sign-in)
-- join the first space (lowest sort, then id) with their role; an admin
-- can change that right away.
CREATE TRIGGER space_members_new_user AFTER INSERT ON users BEGIN
    INSERT OR IGNORE INTO space_members (space_id, user_id, role)
    SELECT id, NEW.id, CASE NEW.role WHEN 'reader' THEN 'reader' ELSE 'editor' END
    FROM spaces ORDER BY sort, id LIMIT 1;
END;

-- ------------------------------------ no references across spaces ----
-- What lives in one space never points into another: a device's location,
-- a location's parent, a house essential's location and document, and the
-- document of a task, pin, note or code card of a device. The API checks
-- these too; the guards make it hold for every write path. The message
-- starts with "cross-space" so the server answers 404 (the other thing is
-- not visible from here) instead of 500.

CREATE TRIGGER spaces_device_location_insert BEFORE INSERT ON devices
WHEN NEW.location_id IS NOT NULL
 AND (SELECT space_id FROM locations WHERE id = NEW.location_id) IS NOT NEW.space_id
BEGIN SELECT RAISE(ABORT, 'cross-space: location'); END;

CREATE TRIGGER spaces_device_location_update BEFORE UPDATE OF location_id, space_id ON devices
WHEN NEW.location_id IS NOT NULL
 AND (SELECT space_id FROM locations WHERE id = NEW.location_id) IS NOT NEW.space_id
BEGIN SELECT RAISE(ABORT, 'cross-space: location'); END;

CREATE TRIGGER spaces_location_parent_insert BEFORE INSERT ON locations
WHEN NEW.parent_id IS NOT NULL
 AND (SELECT space_id FROM locations WHERE id = NEW.parent_id) IS NOT NEW.space_id
BEGIN SELECT RAISE(ABORT, 'cross-space: location'); END;

CREATE TRIGGER spaces_location_parent_update BEFORE UPDATE OF parent_id ON locations
WHEN NEW.parent_id IS NOT NULL
 AND (SELECT space_id FROM locations WHERE id = NEW.parent_id) IS NOT NEW.space_id
BEGIN SELECT RAISE(ABORT, 'cross-space: location'); END;

CREATE TRIGGER spaces_essential_insert BEFORE INSERT ON house_essentials
WHEN (NEW.location_id IS NOT NULL
      AND (SELECT space_id FROM locations WHERE id = NEW.location_id) IS NOT NEW.space_id)
  OR (NEW.document_id IS NOT NULL
      AND (SELECT space_id FROM documents WHERE id = NEW.document_id) IS NOT NEW.space_id)
BEGIN SELECT RAISE(ABORT, 'cross-space: document'); END;

CREATE TRIGGER spaces_essential_update BEFORE UPDATE OF location_id, document_id ON house_essentials
WHEN (NEW.location_id IS NOT NULL
      AND (SELECT space_id FROM locations WHERE id = NEW.location_id) IS NOT NEW.space_id)
  OR (NEW.document_id IS NOT NULL
      AND (SELECT space_id FROM documents WHERE id = NEW.document_id) IS NOT NEW.space_id)
BEGIN SELECT RAISE(ABORT, 'cross-space: document'); END;

CREATE TRIGGER spaces_task_insert BEFORE INSERT ON maintenance_tasks
WHEN NEW.document_id IS NOT NULL
 AND (SELECT space_id FROM documents WHERE id = NEW.document_id)
     IS NOT (SELECT space_id FROM devices WHERE id = NEW.device_id)
BEGIN SELECT RAISE(ABORT, 'cross-space: document'); END;

CREATE TRIGGER spaces_task_update BEFORE UPDATE OF document_id ON maintenance_tasks
WHEN NEW.document_id IS NOT NULL
 AND (SELECT space_id FROM documents WHERE id = NEW.document_id)
     IS NOT (SELECT space_id FROM devices WHERE id = NEW.device_id)
BEGIN SELECT RAISE(ABORT, 'cross-space: document'); END;

CREATE TRIGGER spaces_pin_insert BEFORE INSERT ON pinned_pages
WHEN (SELECT space_id FROM documents WHERE id = NEW.document_id)
     IS NOT (SELECT space_id FROM devices WHERE id = NEW.device_id)
BEGIN SELECT RAISE(ABORT, 'cross-space: document'); END;

CREATE TRIGGER spaces_note_insert BEFORE INSERT ON notes
WHEN NEW.device_id IS NOT NULL AND NEW.document_id IS NOT NULL
 AND (SELECT space_id FROM documents WHERE id = NEW.document_id)
     IS NOT (SELECT space_id FROM devices WHERE id = NEW.device_id)
BEGIN SELECT RAISE(ABORT, 'cross-space: document'); END;

CREATE TRIGGER spaces_code_card_insert BEFORE INSERT ON code_cards
WHEN NEW.device_id IS NOT NULL AND NEW.document_id IS NOT NULL
 AND (SELECT space_id FROM documents WHERE id = NEW.document_id)
     IS NOT (SELECT space_id FROM devices WHERE id = NEW.device_id)
BEGIN SELECT RAISE(ABORT, 'cross-space: document'); END;
