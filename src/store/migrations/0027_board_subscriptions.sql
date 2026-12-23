-- An agent can subscribe to a board. `muted` is a ticket that it left out of such a subscription.
CREATE TABLE subscriptions_27 (
  kind TEXT NOT NULL CHECK (kind IN ('channel', 'ticket', 'board')),
  scope_id INTEGER NOT NULL,
  user_id INTEGER NOT NULL REFERENCES users(id),
  muted INTEGER NOT NULL DEFAULT 0 CHECK (muted = 0 OR (muted = 1 AND kind = 'ticket')),
  PRIMARY KEY (kind, scope_id, user_id)
) STRICT, WITHOUT ROWID;
INSERT INTO subscriptions_27 (kind, scope_id, user_id) SELECT kind, scope_id, user_id FROM subscriptions;
DROP TABLE subscriptions;
ALTER TABLE subscriptions_27 RENAME TO subscriptions;
CREATE INDEX subscriptions_user ON subscriptions(user_id, kind, scope_id);
