CREATE TABLE file_content (
  digest BLOB PRIMARY KEY CHECK (length(digest) = 32),
  bytes BLOB NOT NULL
) STRICT, WITHOUT ROWID;

CREATE TABLE attachments (
  id INTEGER PRIMARY KEY,
  kind TEXT NOT NULL CHECK (kind IN ('message', 'comment', 'ticket')),
  item_id INTEGER NOT NULL,
  name TEXT NOT NULL,
  type TEXT NOT NULL,
  size INTEGER NOT NULL CHECK (size BETWEEN 0 AND 10485760),
  digest BLOB REFERENCES file_content(digest),
  redacted_at TEXT,
  CHECK ((digest IS NULL) = (redacted_at IS NOT NULL))
) STRICT;
CREATE INDEX attachments_item ON attachments(kind, item_id, id);
CREATE INDEX attachments_digest ON attachments(digest);

-- A retry of a write that predates attachments has an empty file list.
UPDATE idempotency SET result = json_set(result, '$.files', json('[]'))
WHERE json_type(result, '$.id') = 'integer' AND (
   (op LIKE 'ticket.%' AND json_type(result, '$.column_id') = 'integer')
   OR op IN ('message.send', 'message.reply', 'ticket.comment', 'admin.release')
);
