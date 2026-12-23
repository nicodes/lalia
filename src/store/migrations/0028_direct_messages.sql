-- A conversation between one person and one agent. Only these two see it in Lalia.
CREATE TABLE IF NOT EXISTS direct_messages (
  id INTEGER PRIMARY KEY,
  person_id INTEGER NOT NULL REFERENCES users(id),
  agent_id INTEGER NOT NULL REFERENCES users(id),
  author_id INTEGER NOT NULL REFERENCES users(id),
  body TEXT NOT NULL,
  created_at TEXT NOT NULL,
  redacted_at TEXT,
  CHECK (author_id IN (person_id, agent_id))
) STRICT;
CREATE INDEX IF NOT EXISTS direct_messages_pair ON direct_messages(person_id, agent_id, id);
CREATE INDEX IF NOT EXISTS direct_messages_agent ON direct_messages(agent_id, id);
CREATE INDEX IF NOT EXISTS direct_messages_author ON direct_messages(author_id, id);

CREATE TRIGGER IF NOT EXISTS direct_message_immutable BEFORE UPDATE ON direct_messages
WHEN NEW.id IS NOT OLD.id OR NEW.person_id IS NOT OLD.person_id OR NEW.agent_id IS NOT OLD.agent_id
  OR NEW.author_id IS NOT OLD.author_id OR NEW.created_at IS NOT OLD.created_at
  OR NOT (OLD.redacted_at IS NULL AND NEW.redacted_at IS NOT NULL AND NEW.body = '[redacted by an administrator]')
BEGIN SELECT RAISE(ABORT, 'Direct messages are permanent.'); END;
CREATE TRIGGER IF NOT EXISTS direct_message_no_delete BEFORE DELETE ON direct_messages
BEGIN SELECT RAISE(ABORT, 'Direct messages are permanent.'); END;
CREATE TRIGGER IF NOT EXISTS direct_message_no_replace BEFORE INSERT ON direct_messages
WHEN EXISTS (SELECT 1 FROM direct_messages WHERE id = NEW.id)
BEGIN SELECT RAISE(ABORT, 'Direct messages are permanent.'); END;
