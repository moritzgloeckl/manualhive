-- ------------------------------------------ technician pass ----
-- A share link of the kind 'technician': a time-limited
-- link for one repair visit to one device. It is a share link (0035) in
-- every other respect: the same secret hash, expiry, revocation, list and
-- view log. Only this kind shows the device's serial number and nameplate
-- photo and its fault history, and only it carries the creator's note
-- ("the fault started after the power cut").
--
-- Existing links become 'share' links (the column default): nothing they
-- show changes.

ALTER TABLE share_links ADD COLUMN kind TEXT NOT NULL DEFAULT 'share'
    CHECK (kind IN ('share', 'technician'));
ALTER TABLE share_links ADD COLUMN note TEXT
    CHECK (note IS NULL OR length(note) BETWEEN 1 AND 1000);

-- A technician pass names exactly one device and lasts at most 14 days;
-- only a technician pass carries a note. (The server checks the same; the
-- database refuses anything else however it is written.)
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
