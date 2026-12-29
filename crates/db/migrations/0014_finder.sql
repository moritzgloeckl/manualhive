-- ------------------------------------------------- manual finder ----
-- Which finder backend proposed a document the user then imported from its
-- URL ('gs1': a GS1 Digital Link resolver, 'manufacturer': a brand adapter,
-- 'manual_beagle', 'eprel'). Set by the URL import when the request names
-- it, next to the usual provenance (source_url, retrieved_at). Cleared when
-- the source URL is edited by hand. The finder's settings and its two
-- write-only secrets (EPREL API key, Manual Beagle token) live in
-- `settings`.
ALTER TABLE documents ADD COLUMN found_by TEXT
    CHECK (found_by IS NULL OR found_by IN ('gs1', 'manufacturer', 'manual_beagle', 'eprel'));
