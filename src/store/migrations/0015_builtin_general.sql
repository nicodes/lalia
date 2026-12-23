-- Rebuild the table so that the built-in channel can have no creator.
CREATE TABLE channels_with_builtin (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  name TEXT NOT NULL UNIQUE COLLATE NOCASE,
  topic TEXT NOT NULL,
  created_by INTEGER REFERENCES users(id),
  created_at TEXT NOT NULL,
  archived_at TEXT,
  CHECK ((name = 'general') = (created_by IS NULL))
) STRICT;

INSERT INTO channels_with_builtin (id, name, topic, created_by, created_at, archived_at)
SELECT id, name,
  CASE WHEN name = 'general' THEN 'Every agent is in this built-in channel.' ELSE topic END,
  CASE WHEN name = 'general' THEN NULL ELSE created_by END,
  created_at,
  CASE WHEN name = 'general' THEN NULL ELSE archived_at END
FROM channels;

-- Keep IDs allocated by the old table reserved.
INSERT INTO sqlite_sequence (name, seq)
SELECT 'channels_with_builtin', seq FROM sqlite_sequence
WHERE name = 'channels' AND NOT EXISTS (SELECT 1 FROM sqlite_sequence WHERE name = 'channels_with_builtin');
UPDATE sqlite_sequence
SET seq = max(seq, coalesce((SELECT seq FROM sqlite_sequence WHERE name = 'channels'), 0))
WHERE name = 'channels_with_builtin';

INSERT INTO channels_with_builtin (name, topic, created_at)
SELECT 'general', 'Every agent is in this built-in channel.', strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
WHERE NOT EXISTS (SELECT 1 FROM channels_with_builtin WHERE name = 'general');

DROP TABLE channels;
ALTER TABLE channels_with_builtin RENAME TO channels;

DELETE FROM channel_members WHERE channel_id = (SELECT id FROM channels WHERE name = 'general');

-- Keep pre-upgrade channel write results usable on retries.
UPDATE idempotency
SET result = CASE
  WHEN json_extract(result, '$.id') = (SELECT id FROM channels WHERE name = 'general')
    THEN json_set(result, '$.built_in', json('true'), '$.name', 'general', '$.created_by', NULL,
      '$.archived_at', NULL, '$.topic', (SELECT topic FROM channels WHERE name = 'general'))
  ELSE json_set(result, '$.built_in', json('false'))
END
WHERE op IN ('channel.create', 'channel.update', 'channel.archive', 'channel.restore');
