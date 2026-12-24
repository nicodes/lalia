CREATE TABLE missed_mentions (
  notification_id INTEGER PRIMARY KEY REFERENCES notifications(id),
  recipient_id INTEGER NOT NULL REFERENCES users(id),
  channel_id INTEGER REFERENCES channels(id),
  ticket_id INTEGER REFERENCES tickets(id),
  CHECK ((channel_id IS NULL) <> (ticket_id IS NULL))
) STRICT;
CREATE INDEX missed_mentions_recipient ON missed_mentions(recipient_id);

CREATE TABLE missed_mention_alerts (
  recipient_id INTEGER PRIMARY KEY REFERENCES users(id),
  notification_id INTEGER NOT NULL REFERENCES notifications(id)
) STRICT;

CREATE TRIGGER missed_mention_absence_resolved AFTER DELETE ON missed_mentions
WHEN NOT EXISTS (SELECT 1 FROM missed_mentions WHERE recipient_id = OLD.recipient_id)
BEGIN
  DELETE FROM missed_mention_alerts WHERE recipient_id = OLD.recipient_id;
END;

CREATE TRIGGER missed_mention_read AFTER UPDATE OF read_at ON notifications
WHEN NEW.read_at IS NOT NULL
BEGIN
  DELETE FROM missed_mentions WHERE notification_id = NEW.id;
END;

CREATE TRIGGER missed_mention_delivered AFTER INSERT ON deliveries
BEGIN
  -- A listener recovered this absence. Only a later, new mention can start another.
  DELETE FROM missed_mentions WHERE recipient_id = (
    SELECT recipient_id FROM missed_mentions WHERE notification_id = NEW.notification_id
  );
END;

CREATE TRIGGER missed_mention_message_gone AFTER UPDATE OF deleted_at, redacted_at ON messages
WHEN NEW.deleted_at IS NOT NULL OR NEW.redacted_at IS NOT NULL
BEGIN
  DELETE FROM missed_mentions WHERE notification_id IN (
    SELECT id FROM notifications WHERE source_kind = 'message' AND source_id = NEW.id
  );
END;

CREATE TRIGGER missed_mention_comment_gone AFTER UPDATE OF redacted_at ON comments
WHEN NEW.redacted_at IS NOT NULL
BEGIN
  DELETE FROM missed_mentions WHERE notification_id IN (
    SELECT id FROM notifications WHERE source_kind = 'comment' AND source_id = NEW.id
  );
END;

CREATE TRIGGER missed_mention_ticket_inactive AFTER UPDATE OF closed_at, archived_at, redacted_at ON tickets
WHEN NEW.closed_at IS NOT NULL OR NEW.archived_at IS NOT NULL OR NEW.redacted_at IS NOT NULL
BEGIN
  DELETE FROM missed_mentions WHERE ticket_id = NEW.id;
END;

CREATE TRIGGER missed_mention_board_archived AFTER UPDATE OF archived_at ON boards
WHEN NEW.archived_at IS NOT NULL
BEGIN
  DELETE FROM missed_mentions WHERE ticket_id IN (SELECT id FROM tickets WHERE board_id = NEW.id);
END;

CREATE TRIGGER missed_mention_channel_archived AFTER UPDATE OF archived_at ON channels
WHEN NEW.archived_at IS NOT NULL
BEGIN
  DELETE FROM missed_mentions WHERE channel_id = NEW.id;
END;

CREATE TRIGGER missed_mention_agent_suspended AFTER UPDATE OF suspended_at ON users
WHEN NEW.suspended_at IS NOT NULL
BEGIN
  DELETE FROM missed_mentions WHERE recipient_id = NEW.id;
END;
