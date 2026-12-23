CREATE TABLE ticket_prs (
  id INTEGER PRIMARY KEY,
  ticket_id INTEGER NOT NULL REFERENCES tickets(id),
  url TEXT NOT NULL,
  UNIQUE (ticket_id, url)
) STRICT;
CREATE INDEX ticket_prs_url ON ticket_prs(url, ticket_id);

INSERT INTO ticket_prs (ticket_id, url)
SELECT ticket_id, pr FROM ticket_work WHERE pr IS NOT NULL;

CREATE TABLE ticket_work_branch (
  ticket_id INTEGER PRIMARY KEY REFERENCES tickets(id),
  repo TEXT NOT NULL,
  common_dir TEXT NOT NULL,
  device INTEGER NOT NULL,
  inode INTEGER NOT NULL,
  branch TEXT NOT NULL
) STRICT;

INSERT INTO ticket_work_branch (ticket_id, repo, common_dir, device, inode, branch)
SELECT ticket_id, repo, common_dir, device, inode, branch FROM ticket_work WHERE branch IS NOT NULL;

DROP TABLE ticket_work;
ALTER TABLE ticket_work_branch RENAME TO ticket_work;

UPDATE idempotency SET result = json_remove(result, '$.pr')
WHERE op IN ('ticket.work.set', 'ticket.work.clear');

-- Old write results did not have a separate pull request list.
UPDATE idempotency
SET result = json_insert(result, '$.prs', json('[]'))
WHERE (op GLOB 'ticket.*' OR op = 'admin.release') AND json_type(result, '$.title') = 'text';
