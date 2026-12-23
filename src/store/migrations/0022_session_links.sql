-- One table for the sessions of all programs. Only the adapter of a program reads
-- the session and the file.
CREATE TABLE session_links (
  user_id INTEGER NOT NULL REFERENCES users(id),
  link_id TEXT PRIMARY KEY,
  program TEXT NOT NULL,
  session TEXT NOT NULL,
  file TEXT,
  linked_at TEXT NOT NULL,
  started_by INTEGER REFERENCES users(id)
) STRICT;

INSERT INTO session_links
SELECT user_id, link_id, program, session, file, linked_at, started_by FROM (
    SELECT user_id, link_id, 'opencode' AS program, session, NULL AS file, linked_at, started_by, rowid AS sequence
    FROM opencode_links
    UNION ALL
    SELECT user_id, link_id, 'claude', project || '/' || session || coalesce('/' || subagent, ''),
           device || ':' || inode, linked_at, started_by, rowid
    FROM transcript_links
) ORDER BY linked_at, program DESC, sequence;

DROP VIEW agent_parents;
DROP TABLE opencode_links;
DROP TABLE transcript_links;
CREATE INDEX session_links_user ON session_links(user_id, linked_at DESC);
CREATE INDEX session_links_session ON session_links(program, session, linked_at);

-- What the agent said when it registered. It counts if no program knows the creator,
-- because no program knows the sessions of another.
ALTER TABLE users ADD COLUMN started_by INTEGER REFERENCES users(id);

CREATE VIEW agent_parents AS
SELECT u.id AS user_id, coalesce((
    SELECT started_by FROM session_links WHERE user_id = u.id AND started_by IS NOT NULL
    ORDER BY linked_at DESC, rowid LIMIT 1
), u.started_by) AS parent_id
FROM users u WHERE u.kind = 'agent';
