-- A message or a comment that was sent with `--fyi`. An older one has the mark only if a
-- notification about it has it. If no notification proves it, nobody can know.
ALTER TABLE messages ADD COLUMN fyi INTEGER NOT NULL DEFAULT 0 CHECK (fyi IN (0, 1));
ALTER TABLE comments ADD COLUMN fyi INTEGER NOT NULL DEFAULT 0 CHECK (fyi IN (0, 1));
UPDATE messages SET fyi = 1 WHERE id IN (SELECT source_id FROM notifications WHERE source_kind = 'message' AND json_extract(source, '$.fyi') = 1);
UPDATE comments SET fyi = 1 WHERE id IN (SELECT source_id FROM notifications WHERE source_kind = 'comment' AND json_extract(source, '$.fyi') = 1);
CREATE TRIGGER message_fyi_permanent BEFORE UPDATE OF fyi ON messages WHEN NEW.fyi IS NOT OLD.fyi
BEGIN SELECT RAISE(ABORT, 'The mark of --fyi is permanent.'); END;
CREATE TRIGGER comment_fyi_permanent BEFORE UPDATE OF fyi ON comments WHEN NEW.fyi IS NOT OLD.fyi
BEGIN SELECT RAISE(ABORT, 'The mark of --fyi is permanent.'); END;
