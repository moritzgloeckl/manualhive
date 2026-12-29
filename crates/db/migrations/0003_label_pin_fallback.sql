-- ------------------------------------------------- label pin fallback ----
-- A sticker on an appliance must never become a dead end. When a pinned
-- page a label points at is deleted (directly, or because its document was
-- unlinked from the device or deleted), the label falls back to that pin's
-- device instead of becoming unassigned. This supersedes, for labels, the
-- `pinned_page_id ... ON DELETE SET NULL` of 0001 (which still applies, but
-- finds no label left to clear).
--
-- When the device itself is deleted, its pins are deleted by the cascade after
-- the device row is gone, so the EXISTS guard skips the fallback and the label
-- ends up unassigned (re-pointable), like a label on that device directly.
CREATE TRIGGER labels_pin_delete_fallback BEFORE DELETE ON pinned_pages BEGIN
    UPDATE labels
       SET device_id = OLD.device_id,
           pinned_page_id = NULL,
           updated_at = CAST(unixepoch('subsec') * 1000 AS INTEGER)
     WHERE pinned_page_id = OLD.id
       AND EXISTS (SELECT 1 FROM devices WHERE id = OLD.device_id);
END;
