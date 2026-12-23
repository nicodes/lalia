ALTER TABLE transcript_links RENAME TO transcript_links_v8;

CREATE TABLE transcript_links (
  user_id INTEGER NOT NULL REFERENCES users(id),
  link_id TEXT PRIMARY KEY,
  project TEXT NOT NULL,
  session TEXT NOT NULL,
  subagent TEXT,
  device INTEGER NOT NULL,
  inode INTEGER NOT NULL,
  linked_at TEXT NOT NULL
) STRICT;

INSERT INTO transcript_links SELECT * FROM transcript_links_v8;
DROP TABLE transcript_links_v8;

CREATE INDEX transcript_links_user ON transcript_links(user_id, linked_at DESC, link_id);
