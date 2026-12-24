ALTER TABLE tickets ADD COLUMN closed_at TEXT;

INSERT INTO meta (key, value) VALUES
  ('ticket_status_legacy_event_id', (SELECT coalesce(max(id), 0) FROM ticket_events)),
  ('ticket_status_cutover_at', strftime('%Y-%m-%dT%H:%M:%fZ', 'now'));

-- Keep the cutover's column IDs and names even if the board changes later.
CREATE TABLE legacy_finished_columns (
  column_id INTEGER PRIMARY KEY,
  board_id INTEGER NOT NULL REFERENCES boards(id),
  name TEXT NOT NULL
) STRICT;
INSERT INTO legacy_finished_columns
SELECT id, board_id, name FROM columns WHERE finished;

CREATE TABLE legacy_ticket_status (
  ticket_id INTEGER PRIMARY KEY REFERENCES tickets(id),
  from_column_id INTEGER NOT NULL REFERENCES legacy_finished_columns(column_id),
  to_column_id INTEGER NOT NULL,
  closed_at TEXT NOT NULL
) STRICT;

-- A retry returns the original write's snapshot, with its original status and column.
UPDATE idempotency SET result = json_set(result,
  '$.status', CASE WHEN json_extract(result, '$.finished') THEN 'closed' ELSE 'open' END,
  '$.closed_at', CASE WHEN json_extract(result, '$.finished') THEN json_extract(result, '$.updated_at') END)
WHERE (op LIKE 'ticket.%' OR op = 'admin.release')
  AND json_type(result, '$.column_id') = 'integer' AND json_type(result, '$.status') IS NULL;
