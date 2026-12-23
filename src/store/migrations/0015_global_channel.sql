-- Rebuild the table so that the built-in channel can have no creator.
CREATE TABLE channels_with_global (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  name TEXT NOT NULL UNIQUE COLLATE NOCASE,
  topic TEXT NOT NULL,
  created_by INTEGER REFERENCES users(id),
  created_at TEXT NOT NULL,
  archived_at TEXT,
  CHECK ((name = 'global') = (created_by IS NULL))
) STRICT;

INSERT INTO channels_with_global (id, name, topic, created_by, created_at, archived_at)
SELECT id, name,
  CASE WHEN name = 'global' THEN 'Every agent is in this built-in channel.' ELSE topic END,
  CASE WHEN name = 'global' THEN NULL ELSE created_by END,
  created_at,
  CASE WHEN name = 'global' THEN NULL ELSE archived_at END
FROM channels;

-- Keep IDs allocated by the old table reserved.
INSERT INTO sqlite_sequence (name, seq)
SELECT 'channels_with_global', seq FROM sqlite_sequence
WHERE name = 'channels' AND NOT EXISTS (SELECT 1 FROM sqlite_sequence WHERE name = 'channels_with_global');
UPDATE sqlite_sequence
SET seq = max(seq, coalesce((SELECT seq FROM sqlite_sequence WHERE name = 'channels'), 0))
WHERE name = 'channels_with_global';

INSERT INTO channels_with_global (name, topic, created_at)
SELECT 'global', 'Every agent is in this built-in channel.', strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
WHERE NOT EXISTS (SELECT 1 FROM channels_with_global WHERE name = 'global');

DROP TABLE channels;
ALTER TABLE channels_with_global RENAME TO channels;

DELETE FROM channel_members WHERE channel_id = (SELECT id FROM channels WHERE name = 'global');
