//! Feedback about an agent. Agents write it, and only a human administrator reads it, so
//! nothing here may reach an agent: no notification, history, index entry, count or ID.
use super::*;
use crate::programs::Session;
use crate::transcripts::Repeats;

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

/// The feedback that a log can repeat. If Lalia compared all feedback, an agent could write
/// guesses in its own log and see which of them Lalia hides. So it takes only:
/// - what the accounts that ran in this session wrote. They know it already.
/// - what related accounts wrote: those of the sessions that this one was copied from, and the
///   direct creators and subagents of its own accounts. `Repeats` says how it limits these.
///
/// `origins` are the sessions that this one was copied from, the nearest first.
pub(crate) fn repeats(db: &Connection, program: &str, session: &Session, origins: &[String]) -> Res<Repeats> {
    let mut query = db.prepare_cached("WITH own AS (SELECT user_id FROM session_authors
          WHERE program = ?1 AND CASE WHEN ?3 IS NULL THEN session = ?2 ELSE file = ?3 END),
        origin AS (SELECT a.user_id, min(o.key) AS distance FROM json_each(?4) o JOIN session_authors a ON a.program = ?1 AND a.session = o.value GROUP BY a.user_id),
        related AS (SELECT user_id FROM origin
          UNION SELECT parent_id FROM agent_parents WHERE user_id IN own AND parent_id IS NOT NULL
          UNION SELECT user_id FROM agent_parents WHERE parent_id IN own)
        SELECT f.fingerprint, f.created_at, f.author_id IN own, f.subject_id IN own, (SELECT distance FROM origin WHERE user_id = f.author_id)
        FROM feedback f WHERE f.author_id IN own OR f.author_id IN related")?;
    let mut repeats = Repeats::default();
    let mut rows = query.query(params![program, session.id, session.file, serde_json::to_string(origins).expect("a list of texts")])?;
    while let Some(row) = rows.next()? {
        let (fingerprint, about_writer): (Vec<u8>, bool) = (row.get(0)?, row.get(3)?);
        let distance: Option<i64> = row.get(4)?;
        if row.get(2)? {
            repeats.add(&fingerprint);
            continue;
        }
        if distance == Some(0) {
            repeats.add_copied(&fingerprint);
        }
        if let Ok(at) = DateTime::parse_from_rfc3339(&row.get::<_, String>(1)?) {
            repeats.add_related(&fingerprint, at.to_utc(), !about_writer, distance.is_some() || !about_writer);
        }
    }
    Ok(repeats)
}
