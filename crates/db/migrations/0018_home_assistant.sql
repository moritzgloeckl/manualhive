-- ------------------------------------ Home Assistant coverage ----
-- The Home Assistant device a device stands for (the `id` of an entry of
-- Home Assistant's device registry). Set when a device is created from, or
-- linked to, a Home Assistant device on the coverage page. Manual Hive only
-- ever reads Home Assistant; nothing is written back.
ALTER TABLE devices ADD COLUMN ha_device_id TEXT
    CHECK (ha_device_id IS NULL OR length(ha_device_id) BETWEEN 1 AND 100);
CREATE UNIQUE INDEX devices_ha_device ON devices(ha_device_id)
    WHERE ha_device_id IS NOT NULL;
