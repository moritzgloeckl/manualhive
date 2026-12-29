-- ------------------------------------------- code card found-as text ----
-- The code text an extracted card was found as on its page. A change of the
-- code rules recomputes a card's identity (`source_key`) from this text, so
-- a card whose code the user changed by hand keeps the identity of the code
-- it was found as under the new rules too, and re-extraction adds no second
-- suggestion of that code next to it (`code_cards::rekey`).
--
-- Backfilled from `code` for extracted cards whose code is still the one
-- they were found as: cards nobody edited, and cards whose meaning or
-- remedy was edited but whose code still has the key they were found under
-- (`source_key = code_key`).
--
-- NULL for cards that were not extracted from a page, for cards accepted
-- from an AI suggestion (their identity is `ai:<id>`), and for cards stored
-- before this migration whose code had already been changed by hand: the
-- text they were found as was not kept, and their identity is recomputed
-- from their old identity instead (the documented remaining case).
ALTER TABLE code_cards ADD COLUMN source_code TEXT
    CHECK (source_code IS NULL OR length(source_code) <= 32);

UPDATE code_cards SET source_code = code
 WHERE origin = 'extracted'
   AND source_key IS NOT NULL AND source_key NOT LIKE 'ai:%'
   AND (user_edited = 0 OR source_key = code_key);
