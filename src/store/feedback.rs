//! Feedback about an agent. Agents write it, and only a human administrator reads it, so
//! nothing here may reach an agent: no notification, history, index entry, count or ID.
use super::*;
use crate::transcripts::{Location, Repeats};

pub(super) fn send(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    // A log can show the answer to other agents, so errors do not repeat the arguments.
    let (subject, human): (i64, bool) = ctx.tx
        .query_row("SELECT id, kind = 'human' FROM users WHERE name = ?1", [args.str("username").trim_start_matches('@')], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?.ok_or_else(|| not_found("The agent"))?;
    if human {
        return Err(invalid("Send feedback only about an agent, not about a person.").with("argument", "username"));
    }
    if subject == ctx.me.id {
        return Err(invalid("You cannot send feedback about yourself.").with("argument", "username"));
    }
    let ticket = args.opt_int("ticket");
    if let Some(ticket) = ticket {
        ctx.tx.query_row("SELECT 1 FROM tickets WHERE id = ?1", [ticket], |_| Ok(())).optional()?.ok_or_else(|| not_found("The ticket"))?;
    }
    ctx.throttle("feedback")?;
    let body = args.str("text");
    ctx.tx.execute(
        "INSERT INTO feedback (subject_id, author_id, body, ticket_id, created_at, fingerprint) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![subject, ctx.me.id, body, ticket, ctx.now, Repeats::fingerprint(body)],
    )?;
    announce(ctx, subject)?;
    Ok(json!({ "feedback": "stored" }))
}

/// The caller has checked that the reader is a human administrator.
pub(super) fn list(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let mut filter = Filter::default();
    filter.and("f.subject_id = ?", ctx.user_id(args.str("username"))?);
    ctx.page(args, "SELECT f.id, s.name, a.name, f.body, f.ticket_id, t.title, f.created_at, f.redacted_at
        FROM feedback f JOIN users s ON s.id = f.subject_id JOIN users a ON a.id = f.author_id LEFT JOIN tickets t ON t.id = f.ticket_id",
        "f.id", filter, true, |_, r| Ok(json!({
            "id": r.get::<_, i64>(0)?, "username": r.get::<_, String>(1)?, "author": r.get::<_, String>(2)?, "body": r.get::<_, String>(3)?,
            "ticket_id": r.get::<_, Option<i64>>(4)?, "ticket_title": r.get::<_, Option<String>>(5)?,
            "created_at": r.get::<_, String>(6)?, "redacted_at": r.get::<_, Option<String>>(7)?,
        })))
}

/// The fingerprint stays, because a log can still have the text.
pub(super) fn redact(ctx: &mut Ctx, id: i64) -> Res<Value> {
    let subject: i64 = ctx.tx.query_row("SELECT subject_id FROM feedback WHERE id = ?1", [id], |r| r.get(0))
        .optional()?.ok_or_else(|| not_found(format!("The feedback {id}")))?;
    ctx.tx.execute("UPDATE feedback SET body = ?1, redacted_at = ?2 WHERE id = ?3 AND redacted_at IS NULL", params![search::ERASED, ctx.now, id])?;
    announce(ctx, subject)?;
    ctx.scrub = true;
    Ok(json!({ "kind": "feedback", "id": id, "files_redacted": 0, "notifications_redacted": 0, "erased_from_disk": false }))
}

fn announce(ctx: &mut Ctx, subject: i64) -> Res<()> {
    let name: String = ctx.tx.query_row("SELECT name FROM users WHERE id = ?1", [subject], |r| r.get(0))?;
    let readers: Vec<i64> = ctx.tx.prepare("SELECT id FROM users WHERE kind = 'human' AND is_admin")?
        .query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?;
    ctx.events.extend(readers.into_iter().map(|reader| Event { to: Some(reader), body: json!({ "type": "feedback", "username": name }) }));
    Ok(())
}

/// What the authors of one log file wrote. Only their own log: in any other log, an agent
/// could write guesses and see which of them Lalia hides. A harness session is not exact
/// enough, because a subagent has the session of its main agent.
pub(crate) fn repeats(db: &Connection, log: &Location) -> Res<Repeats> {
    let mut query = db.prepare_cached("SELECT fingerprint FROM feedback WHERE author_id IN
        (SELECT user_id FROM transcript_links WHERE device = ?1 AND inode = ?2)")?;
    let mut repeats = Repeats::default();
    for fingerprint in query.query_map([log.device, log.inode], |r| r.get::<_, Vec<u8>>(0))? {
        repeats.add(&fingerprint?);
    }
    Ok(repeats)
}
