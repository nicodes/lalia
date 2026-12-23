-- Every account that ever ran in a session, also one that got no link or lost it. Lalia
-- compares the log of the session with the feedback of these accounts.
CREATE TABLE session_authors (
  user_id INTEGER NOT NULL REFERENCES users(id),
  program TEXT NOT NULL,
  session TEXT NOT NULL,
  file TEXT
) STRICT;
CREATE UNIQUE INDEX session_authors_once ON session_authors(program, session, user_id, coalesce(file, ''));
CREATE INDEX session_authors_file ON session_authors(program, file);
INSERT INTO session_authors SELECT DISTINCT user_id, program, session, file FROM session_links;
