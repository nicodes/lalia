-- Membership controls group mentions and does not change channel access.
CREATE TABLE channel_members (
  channel_id INTEGER NOT NULL REFERENCES channels(id),
  user_id INTEGER NOT NULL REFERENCES users(id),
  PRIMARY KEY (channel_id, user_id)
) STRICT, WITHOUT ROWID;
CREATE INDEX channel_members_user ON channel_members(user_id, channel_id);

INSERT INTO channel_members (channel_id, user_id)
SELECT DISTINCT m.channel_id, m.author_id
FROM messages m JOIN users u ON u.id = m.author_id
WHERE u.kind = 'agent';

CREATE TABLE here_cooldowns (
  scope TEXT NOT NULL CHECK (scope IN ('channel', 'ticket')),
  scope_id INTEGER NOT NULL,
  author_id INTEGER NOT NULL REFERENCES users(id),
  sent_at TEXT NOT NULL,
  PRIMARY KEY (scope, scope_id, author_id)
) STRICT, WITHOUT ROWID;
