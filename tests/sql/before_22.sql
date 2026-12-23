-- Undo format 22, to test databases of older formats.
DROP TABLE session_authors; DROP VIEW agent_parents; DROP TABLE session_links; ALTER TABLE users DROP COLUMN started_by;
CREATE TABLE transcript_links (user_id INTEGER NOT NULL REFERENCES users(id), link_id TEXT PRIMARY KEY, project TEXT NOT NULL, session TEXT NOT NULL,
    subagent TEXT, device INTEGER NOT NULL, inode INTEGER NOT NULL, linked_at TEXT NOT NULL, started_by INTEGER REFERENCES users(id)) STRICT;
CREATE INDEX transcript_links_session ON transcript_links(project, session, subagent, linked_at);
CREATE TABLE opencode_links (user_id INTEGER NOT NULL REFERENCES users(id), link_id TEXT PRIMARY KEY, session TEXT NOT NULL,
    linked_at TEXT NOT NULL, started_by INTEGER REFERENCES users(id)) STRICT;
CREATE VIEW agent_parents AS SELECT id AS user_id, NULL AS parent_id FROM users;
