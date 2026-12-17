CREATE TABLE meeting_snapshots (
    id BLOB PRIMARY KEY NOT NULL,
    meeting_id TEXT NOT NULL REFERENCES meetings(id) ON DELETE CASCADE,
    offset_ms INTEGER NOT NULL CHECK (offset_ms >= 0),
    text TEXT NOT NULL,
    jpeg BLOB NOT NULL CHECK (length(jpeg) > 0)
);

CREATE INDEX meeting_snapshots_timeline ON meeting_snapshots(meeting_id, offset_ms, id);
