CREATE TABLE ticket_people (
  id INTEGER PRIMARY KEY,
  ticket_id INTEGER NOT NULL REFERENCES tickets(id),
  user_id INTEGER NOT NULL REFERENCES users(id),
  role TEXT NOT NULL CHECK (role IN ('assignee', 'reviewer')),
  UNIQUE(ticket_id, role, user_id)
) STRICT;
CREATE INDEX ticket_people_user ON ticket_people(user_id, role, ticket_id);

INSERT INTO ticket_people (ticket_id, user_id, role)
SELECT id, assignee_id, 'assignee' FROM tickets WHERE assignee_id IS NOT NULL;
ALTER TABLE tickets DROP COLUMN assignee_id;

-- Keep the original assignment snapshot in retries. History is unchanged.
UPDATE idempotency
SET result = json_remove(json_set(result, '$.assignees',
    json(CASE WHEN json_type(result, '$.assignee') = 'text'
        THEN json_array(json_extract(result, '$.assignee')) ELSE '[]' END),
    '$.reviewers', json('[]')), '$.assignee')
WHERE json_type(result, '$.column_id') = 'integer' AND json_type(result, '$.assignee') IS NOT NULL
  AND (op LIKE 'ticket.%' OR op = 'admin.release');
