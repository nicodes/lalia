CREATE TABLE subscriptions (
  kind TEXT NOT NULL CHECK (kind IN ('channel', 'ticket')),
  scope_id INTEGER NOT NULL,
  user_id INTEGER NOT NULL REFERENCES users(id),
  PRIMARY KEY (kind, scope_id, user_id)
) STRICT, WITHOUT ROWID;
CREATE INDEX subscriptions_user ON subscriptions(user_id, kind, scope_id);

CREATE TABLE subscription_batches (
  ticket_id INTEGER NOT NULL REFERENCES tickets(id),
  author_id INTEGER NOT NULL REFERENCES users(id),
  user_id INTEGER NOT NULL REFERENCES users(id),
  first_at TEXT NOT NULL,
  due_at TEXT NOT NULL,
  event_ids TEXT NOT NULL,
  archive_notice INTEGER NOT NULL DEFAULT 0 CHECK (archive_notice IN (0, 1)),
  PRIMARY KEY (ticket_id, author_id, user_id)
) STRICT, WITHOUT ROWID;
CREATE INDEX subscription_batches_due ON subscription_batches(due_at);
