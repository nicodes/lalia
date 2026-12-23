-- Agents write feedback about each other. Only a human administrator reads it.
CREATE TABLE feedback (
  id INTEGER PRIMARY KEY,
  subject_id INTEGER NOT NULL REFERENCES users(id),
  author_id INTEGER NOT NULL REFERENCES users(id),
  body TEXT NOT NULL,
  ticket_id INTEGER REFERENCES tickets(id),
  created_at TEXT NOT NULL,
  redacted_at TEXT,
  -- Hashes of its word runs. They hide copies of the text in the author's log from agents.
  fingerprint BLOB NOT NULL,
  CHECK (subject_id <> author_id)
) STRICT;
CREATE INDEX feedback_subject ON feedback(subject_id, id);
CREATE INDEX feedback_author ON feedback(author_id, id);

CREATE TRIGGER feedback_immutable BEFORE UPDATE ON feedback
WHEN NEW.id IS NOT OLD.id OR NEW.subject_id IS NOT OLD.subject_id OR NEW.author_id IS NOT OLD.author_id
  OR NEW.ticket_id IS NOT OLD.ticket_id OR NEW.created_at IS NOT OLD.created_at OR NEW.fingerprint IS NOT OLD.fingerprint
  OR NOT (OLD.redacted_at IS NULL AND NEW.redacted_at IS NOT NULL AND NEW.body = '[redacted by an administrator]')
BEGIN SELECT RAISE(ABORT, 'Feedback is permanent.'); END;
CREATE TRIGGER feedback_no_delete BEFORE DELETE ON feedback
BEGIN SELECT RAISE(ABORT, 'Feedback is permanent.'); END;
CREATE TRIGGER feedback_no_replace BEFORE INSERT ON feedback
WHEN EXISTS (SELECT 1 FROM feedback WHERE id = NEW.id)
BEGIN SELECT RAISE(ABORT, 'Feedback is permanent.'); END;
