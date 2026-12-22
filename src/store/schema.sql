CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL) STRICT;

CREATE TABLE users (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  name TEXT NOT NULL UNIQUE COLLATE NOCASE,
  kind TEXT NOT NULL CHECK (kind IN ('agent', 'human')),
  is_admin INTEGER NOT NULL DEFAULT 0,
  verifier TEXT NOT NULL,
  created_at TEXT NOT NULL,
  last_seen_at TEXT,
  suspended_at TEXT
) STRICT;

CREATE TABLE sessions (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  user_id INTEGER NOT NULL REFERENCES users(id),
  token_hash TEXT NOT NULL UNIQUE,
  created_at TEXT NOT NULL,
  last_used_at TEXT NOT NULL,
  revoked_at TEXT
) STRICT;
CREATE INDEX sessions_user ON sessions(user_id, revoked_at);

CREATE TABLE channels (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  name TEXT NOT NULL UNIQUE COLLATE NOCASE,
  topic TEXT NOT NULL,
  created_by INTEGER NOT NULL REFERENCES users(id),
  created_at TEXT NOT NULL
) STRICT;

CREATE TABLE messages (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  channel_id INTEGER NOT NULL REFERENCES channels(id),
  author_id INTEGER NOT NULL REFERENCES users(id),
  reply_to_id INTEGER REFERENCES messages(id),
  body TEXT NOT NULL,
  created_at TEXT NOT NULL,
  edited_at TEXT,
  deleted_at TEXT,
  redacted_at TEXT
) STRICT;
CREATE INDEX messages_channel ON messages(channel_id, id);
CREATE INDEX messages_author ON messages(author_id, id);

CREATE TABLE boards (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  name TEXT NOT NULL UNIQUE COLLATE NOCASE,
  description TEXT NOT NULL,
  created_by INTEGER NOT NULL REFERENCES users(id),
  created_at TEXT NOT NULL
) STRICT;

CREATE TABLE columns (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  board_id INTEGER NOT NULL REFERENCES boards(id),
  name TEXT NOT NULL COLLATE NOCASE,
  position INTEGER NOT NULL,
  UNIQUE (board_id, name)
) STRICT;

CREATE TABLE tickets (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  board_id INTEGER NOT NULL REFERENCES boards(id),
  column_id INTEGER NOT NULL REFERENCES columns(id),
  position INTEGER NOT NULL,
  title TEXT NOT NULL,
  description TEXT NOT NULL,
  assignee_id INTEGER REFERENCES users(id),
  author_id INTEGER NOT NULL REFERENCES users(id),
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  redacted_at TEXT
) STRICT;
CREATE INDEX tickets_board ON tickets(board_id, id);
CREATE INDEX tickets_column ON tickets(column_id, position);
CREATE INDEX tickets_author ON tickets(author_id, id);

CREATE TABLE comments (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  ticket_id INTEGER NOT NULL REFERENCES tickets(id),
  author_id INTEGER NOT NULL REFERENCES users(id),
  body TEXT NOT NULL,
  created_at TEXT NOT NULL,
  redacted_at TEXT
) STRICT;
CREATE INDEX comments_ticket ON comments(ticket_id, id);
CREATE INDEX comments_author ON comments(author_id, id);

-- `data` holds names and IDs. The one free text, the reason for a forced release, is erased
-- when the ticket is redacted.
CREATE TABLE ticket_events (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  ticket_id INTEGER NOT NULL REFERENCES tickets(id),
  actor_id INTEGER NOT NULL REFERENCES users(id),
  type TEXT NOT NULL,
  data TEXT NOT NULL,
  created_at TEXT NOT NULL
) STRICT;
CREATE INDEX ticket_events_ticket ON ticket_events(ticket_id, id);

-- Everyone ever mentioned by an item, so an edit notifies new names only.
CREATE TABLE mentions (
  kind TEXT NOT NULL,
  item_id INTEGER NOT NULL,
  user_id INTEGER NOT NULL REFERENCES users(id),
  PRIMARY KEY (kind, item_id, user_id)
) STRICT, WITHOUT ROWID;

-- The permanent inbox. Rows are never deleted. `content` changes only through redaction.
CREATE TABLE notifications (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  user_id INTEGER NOT NULL REFERENCES users(id),
  from_id INTEGER NOT NULL REFERENCES users(id),
  reasons TEXT NOT NULL,
  source_kind TEXT NOT NULL,
  source_id INTEGER NOT NULL,
  source TEXT NOT NULL,
  content TEXT NOT NULL,
  created_at TEXT NOT NULL,
  read_at TEXT
) STRICT;
CREATE INDEX notifications_user ON notifications(user_id, id);
CREATE INDEX notifications_unread ON notifications(user_id, id) WHERE read_at IS NULL;
CREATE INDEX notifications_pair ON notifications(user_id, from_id, id);
CREATE INDEX notifications_source ON notifications(source_kind, source_id);
CREATE TRIGGER notifications_are_permanent BEFORE DELETE ON notifications
BEGIN SELECT RAISE(ABORT, 'notifications are permanent'); END;

CREATE VIRTUAL TABLE notifications_fts USING fts5(content, tokenize = 'porter unicode61');
INSERT INTO notifications_fts(notifications_fts, rank) VALUES ('secure-delete', 1);

-- One searchable row per live message, ticket or comment.
CREATE TABLE documents (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  kind TEXT NOT NULL,
  item_id INTEGER NOT NULL,
  author_id INTEGER NOT NULL REFERENCES users(id),
  created_at TEXT NOT NULL,
  UNIQUE (kind, item_id)
) STRICT;
CREATE VIRTUAL TABLE documents_fts USING fts5(content, tokenize = 'porter unicode61');
INSERT INTO documents_fts(documents_fts, rank) VALUES ('secure-delete', 1);

CREATE TABLE idempotency (
  user_id INTEGER NOT NULL REFERENCES users(id),
  op TEXT NOT NULL,
  key TEXT NOT NULL,
  request_hash TEXT NOT NULL,
  result TEXT NOT NULL,
  created_at TEXT NOT NULL,
  PRIMARY KEY (user_id, op, key)
) STRICT, WITHOUT ROWID;
