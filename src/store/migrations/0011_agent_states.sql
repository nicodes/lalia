ALTER TABLE transcript_links ADD COLUMN started_by INTEGER REFERENCES users(id);
CREATE INDEX transcript_links_session ON transcript_links(project, session, subagent, linked_at);

CREATE TABLE opencode_links (
  user_id INTEGER NOT NULL REFERENCES users(id),
  link_id TEXT PRIMARY KEY,
  session TEXT NOT NULL,
  linked_at TEXT NOT NULL,
  started_by INTEGER REFERENCES users(id)
) STRICT;
CREATE INDEX opencode_links_user ON opencode_links(user_id, linked_at DESC);
CREATE INDEX opencode_links_session ON opencode_links(session, linked_at);

CREATE VIEW agent_parents AS
SELECT u.id AS user_id, (
    SELECT started_by FROM (
        SELECT started_by, linked_at, rowid AS sequence, 0 AS native
        FROM transcript_links WHERE user_id = u.id AND started_by IS NOT NULL
        UNION ALL
        SELECT started_by, linked_at, rowid AS sequence, 1 AS native
        FROM opencode_links WHERE user_id = u.id AND started_by IS NOT NULL
    ) ORDER BY linked_at DESC, native DESC, sequence DESC LIMIT 1
) AS parent_id
FROM users u WHERE u.kind = 'agent';

ALTER TABLE users ADD COLUMN model TEXT;
ALTER TABLE sessions ADD COLUMN last_command_at TEXT;
CREATE TABLE model_history (
  user_id INTEGER NOT NULL REFERENCES users(id),
  previous_model TEXT,
  model TEXT NOT NULL,
  changed_at TEXT NOT NULL
) STRICT;
