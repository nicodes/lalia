CREATE TABLE ticket_work (
  ticket_id INTEGER PRIMARY KEY REFERENCES tickets(id),
  repo TEXT,
  common_dir TEXT,
  device INTEGER,
  inode INTEGER,
  branch TEXT,
  pr TEXT,
  CHECK ((branch IS NULL AND repo IS NULL AND common_dir IS NULL AND device IS NULL AND inode IS NULL)
      OR (branch IS NOT NULL AND repo IS NOT NULL AND common_dir IS NOT NULL AND device IS NOT NULL AND inode IS NOT NULL)),
  CHECK (branch IS NOT NULL OR pr IS NOT NULL)
) STRICT;
