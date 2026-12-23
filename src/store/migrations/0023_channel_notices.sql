-- The newest row of a channel is its notice. The older rows are the history.
CREATE TABLE channel_notices (
  id INTEGER PRIMARY KEY,
  channel_id INTEGER NOT NULL REFERENCES channels(id),
  author_id INTEGER NOT NULL REFERENCES users(id),
  -- Null if the author removed the notice.
  body TEXT,
  created_at TEXT NOT NULL,
  redacted_at TEXT
) STRICT;
CREATE INDEX channel_notices_channel ON channel_notices(channel_id, id);
