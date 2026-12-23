-- When `wait` last gave a notification to its agent. Only an item that is still unread needs it.
CREATE TABLE IF NOT EXISTS deliveries (
  notification_id INTEGER PRIMARY KEY REFERENCES notifications(id),
  delivered_at TEXT NOT NULL
) STRICT;
