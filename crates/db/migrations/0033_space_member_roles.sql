-- --------------------------------- memberships follow the role ----
-- A membership's role is a limit, not a copy of the user's role: `editor`
-- means "as the user's own role allows" (the lower of the two applies, so
-- a reader still only reads), `reader` means "only reads here, whatever
-- the role". Migration 0032 copied the user's role into the membership,
-- so a reader promoted to editor stayed a reader in every space.
--
-- Raise the memberships 0032 created for readers. A reader membership of
-- a user whose own role is editor or admin was set on purpose (0032 gave
-- them `editor`) and stays. 0032 was never released, so no admin can have
-- set a reader membership for a reader on purpose that this loses.
UPDATE space_members SET role = 'editor'
WHERE role = 'reader'
  AND user_id IN (SELECT id FROM users WHERE role = 'reader');

-- New users join the first space as members who follow their role.
DROP TRIGGER space_members_new_user;
CREATE TRIGGER space_members_new_user AFTER INSERT ON users BEGIN
    INSERT OR IGNORE INTO space_members (space_id, user_id, role)
    SELECT id, NEW.id, 'editor' FROM spaces ORDER BY sort, id LIMIT 1;
END;
