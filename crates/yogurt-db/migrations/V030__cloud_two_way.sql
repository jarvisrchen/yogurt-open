-- The device that recorded a meeting pulled from Yogurt Cloud. NULL means this Mac.
ALTER TABLE meetings ADD COLUMN cloud_device TEXT;
-- The `seq` of the Cloud version this copy came from or was pushed as. NULL means none is known.
ALTER TABLE meetings ADD COLUMN cloud_seq INTEGER;

ALTER TABLE cloud_deleted ADD COLUMN cloud_device TEXT;
ALTER TABLE cloud_deleted ADD COLUMN cloud_seq INTEGER;
ALTER TABLE cloud_deleted ADD COLUMN deleted_at INTEGER NOT NULL DEFAULT 0;
UPDATE cloud_deleted SET deleted_at = CAST((julianday('now') - 2440587.5) * 86400000 AS INTEGER);

DROP TRIGGER meetings_cloud_deleted;
CREATE TRIGGER meetings_cloud_deleted AFTER DELETE ON meetings WHEN old.cloud_hash IS NOT NULL BEGIN
  INSERT OR REPLACE INTO cloud_deleted (meeting_id, cloud_device, cloud_seq, deleted_at)
  VALUES (old.id, old.cloud_device, old.cloud_seq, CAST((julianday('now') - 2440587.5) * 86400000 AS INTEGER));
END;

-- Two Macs can each have imported the same note, and a pull must be able to hold both. `import` checks for the pair itself.
DROP INDEX idx_meetings_source;
CREATE INDEX idx_meetings_source ON meetings(source, source_id) WHERE source IS NOT NULL;

-- When the name or color last changed, 0 for never since this column exists. `updated_at` cannot say, because tagging a meeting moves it.
ALTER TABLE labels ADD COLUMN renamed_at INTEGER NOT NULL DEFAULT 0;
