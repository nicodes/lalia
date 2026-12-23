ALTER TABLE columns ADD COLUMN finished INTEGER NOT NULL DEFAULT 0 CHECK (finished IN (0, 1));

-- Retry results are snapshots. Before this format every column was open.
UPDATE idempotency SET result = json_set(result, '$.finished', json('false'))
WHERE (op LIKE 'ticket.%' AND json_type(result, '$.column_id') = 'integer')
   OR (op LIKE 'column.%' AND json_type(result, '$.position') = 'integer')
   OR (op = 'admin.release' AND json_type(result, '$.column_id') = 'integer');

UPDATE idempotency SET result = json_set(result, '$.columns', json((
  SELECT json_group_array(json_set(value, '$.finished', json('false')))
  FROM json_each(result, '$.columns')
)))
WHERE (op LIKE 'board.%' OR op = 'column.delete') AND json_type(result, '$.columns') = 'array';
