-- A comment can correct its ticket. The mark is permanent, and only a redaction removes it.
ALTER TABLE comments ADD COLUMN correction INTEGER NOT NULL DEFAULT 0 CHECK (correction IN (0, 1));
CREATE TRIGGER comment_correction_permanent BEFORE UPDATE OF correction ON comments
WHEN NEW.correction IS NOT OLD.correction AND NOT (NEW.correction = 0 AND NEW.redacted_at IS NOT NULL)
BEGIN SELECT RAISE(ABORT, 'The mark of a correction is permanent.'); END;
