-- ------------------------------------- annotation editor ----
-- Who last changed a household annotation, when that was not its author:
-- the app shows "edited by <name>" so a note never reads as its
-- author's words after someone else rewrote it. Cleared when the author
-- edits it again; set to NULL when that user is deleted.
--
-- Existing data: every annotation starts without an editor.

ALTER TABLE annotations ADD COLUMN editor_id INTEGER REFERENCES users(id) ON DELETE SET NULL;
