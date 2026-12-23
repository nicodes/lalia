CREATE TABLE reactions (
  id INTEGER PRIMARY KEY,
  kind TEXT NOT NULL CHECK (kind IN ('message', 'comment', 'ticket')),
  item_id INTEGER NOT NULL,
  author_id INTEGER NOT NULL REFERENCES users(id),
  emoji TEXT NOT NULL,
  created_at TEXT NOT NULL,
  UNIQUE (kind, item_id, emoji, author_id)
) STRICT;
CREATE INDEX reactions_author ON reactions(author_id, id);

-- A retry of a write that predates reactions has none.
UPDATE idempotency SET result = json_set(result, '$.reactions', json('[]'))
WHERE json_type(result, '$.id') = 'integer' AND (
   (op LIKE 'ticket.%' AND json_type(result, '$.column_id') = 'integer')
   OR op IN ('message.send', 'message.reply', 'ticket.comment', 'admin.release')
);
