//! Resolve group mentions without changing named mentions or reply delivery.
use super::*;

pub(super) enum Scope {
    Channel(i64),
    Ticket(i64),
    NewTicket(i64),
}

impl Ctx<'_> {
    pub(super) fn broadcast(&self, scope: Scope, recipients: &mut Vec<(i64, &'static str)>, mentions: &mut MentionFailures) -> Res<()> {
        if !mentions.here {
            return Ok(());
        }
        let (kind, id, audience) = match scope {
            Scope::Channel(id) => {
                let mut query = self.tx.prepare_cached("SELECT u.id FROM users u
                    WHERE u.kind = 'agent' AND u.id <> ?2 AND
                        (?3 OR EXISTS (SELECT 1 FROM channel_members m WHERE m.channel_id = ?1 AND m.user_id = u.id))
                    ORDER BY u.id")?;
                let audience = query.query_map(params![id, self.me.id, messages::built_in(self, id)?], |r| r.get(0))?.collect::<Result<Vec<i64>, _>>()?;
                ("channel", id, audience)
            }
            Scope::Ticket(id) => ("ticket", id, self.ticket_participants(id)?),
            Scope::NewTicket(id) => {
                mentions.here_hint = Some("In a new ticket, @here only reaches assignees and reviewers.");
                let mut query = self.tx.prepare_cached("SELECT DISTINCT user_id FROM ticket_people
                    WHERE ticket_id = ?1 AND user_id <> ?2 ORDER BY user_id")?;
                let audience = query.query_map(params![id, self.me.id], |r| r.get(0))?.collect::<Result<Vec<i64>, _>>()?;
                ("ticket", id, audience)
            }
        };
        if !audience.is_empty() {
            self.window(
                "SELECT sent_at FROM here_cooldowns WHERE scope = ?1 AND scope_id = ?2 AND author_id = ?3",
                &[&kind, &id, &self.me.id],
                1,
                || format!("You can notify this {kind} with @here once a minute. Nothing was posted."),
            )?;
            self.tx.execute(
                "INSERT INTO here_cooldowns VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT (scope, scope_id, author_id) DO UPDATE SET sent_at = excluded.sent_at",
                params![kind, id, self.me.id, self.now],
            )?;
        }
        recipients.extend(audience.into_iter().map(|user| (user, "here")));
        Ok(())
    }

    fn ticket_participants(&self, ticket: i64) -> Res<Vec<i64>> {
        let mut query = self.tx.prepare_cached(
            "WITH participants (id) AS (
                SELECT author_id FROM tickets WHERE id = ?1
                 UNION SELECT user_id FROM ticket_people WHERE ticket_id = ?1
                UNION SELECT author_id FROM comments WHERE ticket_id = ?1
                UNION SELECT user_id FROM mentions WHERE kind = 'ticket' AND item_id = ?1
                UNION SELECT m.user_id FROM mentions m JOIN comments c ON c.id = m.item_id
                      WHERE m.kind = 'comment' AND c.ticket_id = ?1
             )
             SELECT u.id FROM participants p JOIN users u ON u.id = p.id
             WHERE u.kind = 'agent' AND u.id <> ?2 ORDER BY u.id",
        )?;
        Ok(query.query_map(params![ticket, self.me.id], |r| r.get(0))?.collect::<Result<_, _>>()?)
    }
}
