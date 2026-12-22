CREATE TABLE ticket_tags (
  ticket_id INTEGER NOT NULL REFERENCES tickets(id),
  tag TEXT NOT NULL,
  PRIMARY KEY (ticket_id, tag)
) STRICT, WITHOUT ROWID;

CREATE INDEX ticket_tags_by_tag ON ticket_tags(tag, ticket_id);

UPDATE idempotency
SET result = json_insert(result, '$.tags', json('[]'))
WHERE (op GLOB 'ticket.*' AND op <> 'ticket.comment') OR op = 'admin.release';
