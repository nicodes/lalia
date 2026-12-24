DROP TABLE legacy_ticket_status;
DROP TABLE legacy_finished_columns;
ALTER TABLE tickets DROP COLUMN closed_at;
DELETE FROM meta WHERE key IN ('ticket_status_legacy_event_id', 'ticket_status_cutover_at');
UPDATE idempotency SET result = json_remove(result, '$.status', '$.closed_at')
WHERE json_type(result, '$.column_id') = 'integer';
