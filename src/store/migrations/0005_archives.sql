ALTER TABLE channels ADD COLUMN archived_at TEXT;
ALTER TABLE boards ADD COLUMN archived_at TEXT;
ALTER TABLE tickets ADD COLUMN archived_at TEXT;

-- Adapt pre-archive snapshots without replacing the results of earlier writes.
UPDATE idempotency
SET result = json_insert(result, '$.archived_at', NULL)
WHERE op IN ('channel.create', 'channel.update');

UPDATE idempotency
SET result = json_insert(result, '$.archived_at', NULL, '$.board_archived_at', NULL)
WHERE (op GLOB 'ticket.*' AND op <> 'ticket.comment') OR op = 'admin.release';

UPDATE idempotency
SET result = json_insert(result, '$.archived_count', 0)
WHERE op IN ('column.create', 'column.update', 'column.move');

UPDATE idempotency
SET result = json_insert(
  json_set(result, '$.columns', json((
    SELECT json_group_array(json_insert(value, '$.archived_count', 0) ORDER BY key)
    FROM json_each(idempotency.result, '$.columns')
  ))),
  '$.archived_at', NULL
)
WHERE op IN ('board.create', 'board.update', 'column.delete');
