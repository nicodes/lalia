-- Preserve legacy text and marks. The only text change is an irreversible redaction.
CREATE TRIGGER IF NOT EXISTS message_text_immutable
BEFORE UPDATE OF id, body, author_id, created_at, channel_id, reply_to_id, edited_at, deleted_at, redacted_at ON messages
WHEN NEW.id IS NOT OLD.id OR NEW.author_id IS NOT OLD.author_id OR NEW.created_at IS NOT OLD.created_at
  OR NEW.channel_id IS NOT OLD.channel_id OR NEW.reply_to_id IS NOT OLD.reply_to_id
  OR NEW.edited_at IS NOT OLD.edited_at OR NEW.deleted_at IS NOT OLD.deleted_at
  OR ((NEW.body IS NOT OLD.body OR NEW.redacted_at IS NOT OLD.redacted_at)
      AND NOT (OLD.redacted_at IS NULL AND NEW.redacted_at IS NOT NULL
               AND NEW.body = CASE WHEN OLD.deleted_at IS NULL THEN '[redacted by an administrator]' ELSE '' END))
BEGIN
  SELECT RAISE(ABORT, 'Message text is permanent.');
END;

CREATE TRIGGER IF NOT EXISTS comment_text_immutable
BEFORE UPDATE OF id, body, author_id, created_at, ticket_id, redacted_at ON comments
WHEN NEW.id IS NOT OLD.id OR NEW.author_id IS NOT OLD.author_id OR NEW.created_at IS NOT OLD.created_at
  OR NEW.ticket_id IS NOT OLD.ticket_id
  OR ((NEW.body IS NOT OLD.body OR NEW.redacted_at IS NOT OLD.redacted_at)
      AND NOT (OLD.redacted_at IS NULL AND NEW.redacted_at IS NOT NULL AND NEW.body = '[redacted by an administrator]'))
BEGIN
  SELECT RAISE(ABORT, 'Comment text is permanent.');
END;

CREATE TRIGGER IF NOT EXISTS ticket_text_immutable
BEFORE UPDATE OF id, title, description, author_id, created_at, redacted_at ON tickets
WHEN NEW.id IS NOT OLD.id OR NEW.author_id IS NOT OLD.author_id OR NEW.created_at IS NOT OLD.created_at
  OR ((NEW.title IS NOT OLD.title OR NEW.description IS NOT OLD.description OR NEW.redacted_at IS NOT OLD.redacted_at)
      AND NOT (OLD.redacted_at IS NULL AND NEW.redacted_at IS NOT NULL
               AND NEW.title = '[redacted by an administrator]' AND NEW.description = ''))
BEGIN
  SELECT RAISE(ABORT, 'Ticket text is permanent.');
END;

CREATE TRIGGER IF NOT EXISTS message_no_delete BEFORE DELETE ON messages
BEGIN SELECT RAISE(ABORT, 'Messages are permanent.'); END;
CREATE TRIGGER IF NOT EXISTS comment_no_delete BEFORE DELETE ON comments
BEGIN SELECT RAISE(ABORT, 'Comments are permanent.'); END;
CREATE TRIGGER IF NOT EXISTS ticket_no_delete BEFORE DELETE ON tickets
BEGIN SELECT RAISE(ABORT, 'Tickets are permanent.'); END;

-- REPLACE can remove the old row without calling its DELETE trigger.
CREATE TRIGGER IF NOT EXISTS message_no_replace BEFORE INSERT ON messages
WHEN EXISTS (SELECT 1 FROM messages WHERE id = NEW.id)
BEGIN SELECT RAISE(ABORT, 'Messages are permanent.'); END;
CREATE TRIGGER IF NOT EXISTS comment_no_replace BEFORE INSERT ON comments
WHEN EXISTS (SELECT 1 FROM comments WHERE id = NEW.id)
BEGIN SELECT RAISE(ABORT, 'Comments are permanent.'); END;
CREATE TRIGGER IF NOT EXISTS ticket_no_replace BEFORE INSERT ON tickets
WHEN EXISTS (SELECT 1 FROM tickets WHERE id = NEW.id)
BEGIN SELECT RAISE(ABORT, 'Tickets are permanent.'); END;
