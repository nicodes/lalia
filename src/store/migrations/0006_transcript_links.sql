-- Only a pointer to a harness file. No codes or transcript content are stored here.
CREATE TABLE transcript_links (
  user_id INTEGER PRIMARY KEY REFERENCES users(id),
  link_id TEXT NOT NULL,
  project TEXT NOT NULL,
  session TEXT NOT NULL,
  subagent TEXT,
  device INTEGER NOT NULL,
  inode INTEGER NOT NULL,
  linked_at TEXT NOT NULL
) STRICT;

CREATE INDEX ticket_events_actor ON ticket_events(actor_id, id);
