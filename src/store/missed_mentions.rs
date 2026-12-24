//! Give the starter one private notice when an agent misses an actionable mention.
use std::borrow::Cow;
use std::collections::HashSet;

use super::*;

pub(super) const REASON: &str = "missed_mention";

const ACTIVE_TICKET: &str = "t.closed_at IS NULL AND t.archived_at IS NULL
    AND t.redacted_at IS NULL AND b.archived_at IS NULL";

/// Only notifications created after the migration are staged. Record the owner of the
/// source so closing or archiving it can resolve the candidate in that transaction.
pub(super) fn stage(tx: &Transaction, notification: i64, recipient: i64, source: &Value) -> Res<()> {
    let (Some(kind), Some(id)) = (source["kind"].as_str(), source["id"].as_i64()) else { return Ok(()) };
    let location = match kind {
        "message" => Cow::Borrowed("SELECT m.channel_id, NULL FROM messages m JOIN channels c ON c.id = m.channel_id
            WHERE m.id = ?1 AND m.deleted_at IS NULL AND m.redacted_at IS NULL AND m.fyi = 0 AND c.archived_at IS NULL"),
        "ticket" => Cow::Owned(format!("SELECT NULL, t.id FROM tickets t JOIN boards b ON b.id = t.board_id
            WHERE t.id = ?1 AND {ACTIVE_TICKET}")),
        "comment" => Cow::Owned(format!("SELECT NULL, t.id FROM comments k JOIN tickets t ON t.id = k.ticket_id
            JOIN boards b ON b.id = t.board_id WHERE k.id = ?1 AND k.redacted_at IS NULL AND k.fyi = 0 AND {ACTIVE_TICKET}")),
        _ => return Ok(()),
    };
    let scope: Option<(Option<i64>, Option<i64>)> = tx.prepare_cached(&location)?.query_row([id], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
    if let Some((channel, ticket)) = scope {
        tx.execute("INSERT INTO missed_mentions (notification_id, recipient_id, channel_id, ticket_id)
            SELECT ?1, id, ?3, ?4 FROM users WHERE id = ?2 AND kind = 'agent' AND suspended_at IS NULL",
            params![notification, recipient, channel, ticket])?;
    }
    Ok(())
}

struct Candidate {
    notification: i64,
    child: i64,
    name: String,
    parent: Option<i64>,
    alerted: bool,
    edited_text: Option<String>,
}

const DUE: &str = "FROM missed_mentions AS pending
    JOIN notifications n ON n.id = pending.notification_id
    JOIN users child ON child.id = pending.recipient_id
    LEFT JOIN agent_parents relation ON relation.user_id = child.id
    LEFT JOIN users starter ON starter.id = relation.parent_id AND starter.id <> child.id
      AND starter.kind = 'agent' AND starter.suspended_at IS NULL
    LEFT JOIN missed_mention_alerts sent ON sent.recipient_id = child.id
    LEFT JOIN messages edited ON n.source_kind = 'message' AND edited.id = n.source_id
      AND edited.edited_at >= n.created_at
    WHERE n.created_at <= ?1 AND n.read_at IS NULL AND child.suspended_at IS NULL
      AND (sent.recipient_id IS NULL OR edited.id IS NOT NULL)";

impl Store {
    pub(crate) fn flush_missed_mentions(&self, time: DateTime<Utc>) -> Res<()> {
        let since = stamp(time - TimeDelta::from_std(self.online_for).expect("online window"));
        let mut db = self.db();
        if !db.prepare_cached(&format!("SELECT 1 {DUE} LIMIT 1"))?.exists([&since])? {
            return Ok(());
        }
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let due = tx.prepare_cached(&format!("SELECT n.id, child.id, child.name, starter.id,
            sent.recipient_id IS NOT NULL, edited.body {DUE} ORDER BY n.id"))?
            .query_map([&since], |r| Ok(Candidate {
                notification: r.get(0)?, child: r.get(1)?, name: r.get(2)?,
                parent: r.get(3)?, alerted: r.get(4)?, edited_text: r.get(5)?,
            }))?.collect::<Result<Vec<_>, _>>()?;

        let mut alerted = HashSet::new();
        let mut events = Vec::new();
        let reason = [String::from("mention")];
        // Use the actual compatible listener, even when the harness state is a guess.
        // Keep this reading stable through the transaction that records the notice.
        let live = self.live();
        for item in due {
            let still_mentioned = item.edited_text.as_ref().is_none_or(|text| crate::mentions::parse(text).contains(&item.name));
            let parent = item.parent.filter(|_| still_mentioned);
            let Some(parent) = parent else {
                tx.execute("DELETE FROM missed_mentions WHERE notification_id = ?1", [item.notification])?;
                continue;
            };
            if item.alerted || alerted.contains(&item.child)
                || live.reach(item.child, &reason, false, true, self.online_for) != Reach::Never {
                continue;
            }
            let source = json!({ "kind": "agent", "id": item.child, "agent": item.name });
            let content = format!("@{} has an unread mention. Check whether this agent should resume.", item.name);
            // The foreign key names the child. The inbox presents the notice as from Lalia.
            let me = Actor { id: item.child, name: item.name, human: false, admin: false, session: 0 };
            let mut ctx = Ctx { tx: &tx, store: self, me, now: stamp(time), time, events: vec![], scrub: false,
                command: "", uploads: vec![], fyi: false, counted: None };
            let id = ctx.notify(parent, &[REASON], &source, &content)?;
            tx.execute("INSERT INTO missed_mention_alerts VALUES (?1, ?2)", params![item.child, id])?;
            alerted.insert(item.child);
            events.extend(ctx.events);
        }
        tx.commit()?;
        drop(live);
        for event in events {
            let _ = self.events.send(event);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
