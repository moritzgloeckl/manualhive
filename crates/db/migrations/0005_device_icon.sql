-- Device icons: an emoji, or a photo kept in the content-addressed store
-- (a small JPEG/PNG thumbnail; `photo_sha256` names the stored file).
ALTER TABLE devices ADD COLUMN icon_emoji TEXT
    CHECK (icon_emoji IS NULL OR (length(CAST(icon_emoji AS BLOB)) BETWEEN 1 AND 16));
ALTER TABLE devices ADD COLUMN photo_sha256 TEXT
    CHECK (photo_sha256 IS NULL OR (length(photo_sha256) = 64 AND photo_sha256 NOT GLOB '*[^0-9a-f]*'));
ALTER TABLE devices ADD COLUMN photo_mime TEXT
    CHECK (photo_mime IS NULL OR photo_mime IN ('image/jpeg', 'image/png'));
