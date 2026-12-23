//! Warn two agents if one of them used the login of the other.
use super::*;
use activity::{Moment, Source};

/// One wrong login file makes many writes. The first warning is enough for a while.
const REPEAT_AFTER: TimeDelta = TimeDelta::hours(1);

impl Store {
    /// The notification goes to both, because either of them can have the wrong login file. It
    /// has no text of the post.
    pub(crate) fn warn_about_login(&self, write: &Moment, (agent, name): (i64, &str), time: DateTime<Utc>) -> Res<()> {
        let mut db = self.db();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        // Both get a notification that comes from the other one, so one direction shows it.
        let last: Option<String> = tx.query_row(
            "SELECT max(created_at) FROM notifications WHERE user_id = ?1 AND from_id = ?2 AND reasons = '[\"login\"]'", [agent, write.user], |r| r.get(0))?;
        if last.is_some_and(|last| last > stamp(time - REPEAT_AFTER)) {
            return Ok(());
        }
        let (what, sql, id) = match write.source {
            Some(Source::Message(id)) => (format!("Message {id} was written"),
                "SELECT json_object('kind', 'message', 'id', m.id, 'channel', c.name) FROM messages m JOIN channels c ON c.id = m.channel_id WHERE m.id = ?1", id),
            Some(Source::Comment(id)) => (format!("Comment {id} was written"),
                "SELECT json_object('kind', 'comment', 'id', k.id, 'ticket_id', t.id, 'board', b.name)
                 FROM comments k JOIN tickets t ON t.id = k.ticket_id JOIN boards b ON b.id = t.board_id WHERE k.id = ?1", id),
            Some(Source::Ticket { id, .. }) => (format!("Ticket #{id} was changed"),
                "SELECT json_object('kind', 'ticket', 'id', t.id, 'board', b.name) FROM tickets t JOIN boards b ON b.id = t.board_id WHERE t.id = ?1", id),
            None => return Ok(()),
        };
        let source: String = tx.query_row(sql, [id], |r| r.get(0))?;
        let source = serde_json::from_str(&source).map_err(internal)?;
        let content = format!("{what} with the login of {}, from the session of {name}. If this is not intended, check your login file with `auth whoami`.", write.username);
        let mut events = Vec::new();
        for (from, name, to) in [(agent, name, write.user), (write.user, write.username.as_str(), agent)] {
            let me = Actor { id: from, name: name.into(), human: false, admin: false, session: 0 };
            let mut ctx = Ctx { tx: &tx, store: self, me, now: stamp(time), time, events: vec![], scrub: false, command: "", uploads: vec![], fyi: false, counted: None };
            ctx.notify(to, &["login"], &source, &content)?;
            events.append(&mut ctx.events);
        }
        tx.commit()?;
        for event in events {
            let _ = self.events.send(event);
        }
        self.emit(json!({ "type": "online" }));
        Ok(())
    }
}
