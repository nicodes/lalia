ALTER TABLE columns ADD COLUMN description TEXT NOT NULL DEFAULT '';

-- Keep saved retries as snapshots, with the new field as it was at the time of the write.
UPDATE idempotency
SET result = json_insert(result, '$.description', '')
WHERE op IN ('column.create', 'column.update', 'column.move');

UPDATE idempotency
SET result = json_set(result, '$.columns', json((
  SELECT json_group_array(json_insert(value, '$.description', '') ORDER BY key)
  FROM json_each(idempotency.result, '$.columns')
)))
WHERE op IN ('board.create', 'board.update');
