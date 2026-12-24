-- The request and its answer use the normal messages and notifications of their conversation.
CREATE TABLE IF NOT EXISTS direct_questions (
  request_id INTEGER PRIMARY KEY REFERENCES direct_messages(id),
  questions TEXT CHECK (json_type(questions) = 'array'),
  cancelled_at TEXT,
  answer_id INTEGER UNIQUE REFERENCES direct_messages(id),
  answers TEXT CHECK (json_type(answers) = 'array'),
  CHECK (answers IS NULL OR answer_id IS NOT NULL),
  CHECK (cancelled_at IS NULL OR answer_id IS NULL)
) STRICT;

-- A redaction erases the data in that message. It keeps the IDs and any separate reply.
CREATE TRIGGER IF NOT EXISTS direct_questions_redact AFTER UPDATE OF redacted_at ON direct_messages
WHEN NEW.redacted_at IS NOT NULL
BEGIN
  UPDATE direct_questions SET questions = NULL WHERE request_id = NEW.id;
  UPDATE direct_questions SET answers = NULL WHERE answer_id = NEW.id;
END;
