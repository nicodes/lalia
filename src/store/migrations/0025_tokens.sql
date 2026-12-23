-- What agents spent. Nothing here is changed or deleted: a correction is another report.
CREATE TABLE token_reports (
  id INTEGER PRIMARY KEY,
  user_id INTEGER NOT NULL REFERENCES users(id),
  -- When the newest answer that Lalia counted began. Null if the agent gave the numbers.
  counted_until TEXT,
  created_at TEXT NOT NULL
) STRICT;
CREATE INDEX token_reports_user ON token_reports(user_id, counted_until);

-- Where a report belongs: tickets, or a board for work without a ticket.
CREATE TABLE token_shares (
  report_id INTEGER NOT NULL REFERENCES token_reports(id),
  ticket_id INTEGER REFERENCES tickets(id),
  board_id INTEGER REFERENCES boards(id),
  -- Input that is new to the model, output, and input that it read again from the cache.
  input INTEGER NOT NULL,
  output INTEGER NOT NULL,
  cached INTEGER NOT NULL,
  CHECK ((ticket_id IS NULL) != (board_id IS NULL))
) STRICT;
CREATE INDEX token_shares_report ON token_shares(report_id);
CREATE INDEX token_shares_ticket ON token_shares(ticket_id);
CREATE INDEX token_shares_board ON token_shares(board_id);
