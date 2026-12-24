//! Direct messages between a person and an agent. Only these two may get any sign of one, so
//! nothing here goes into the search index, the activity or an event for everybody.
use super::*;

pub(super) mod questions;

const DIRECT: &str = "SELECT d.id, p.name, a.name, d.author_id = d.person_id, d.body, d.created_at, d.redacted_at
    FROM direct_messages d JOIN users p ON p.id = d.person_id JOIN users a ON a.id = d.agent_id";

struct Pair {
    person: i64,
    agent: i64,
    /// The one who is not the caller.
    other: i64,
    name: String,
    suspended: bool,
}

impl Pair {
    /// The conversation of the caller with this person or agent.
    fn with(ctx: &Ctx, name: &str) -> Res<Self> {
        let name = name.trim_start_matches('@');
        let (other, name, human, suspended): (i64, String, bool, bool) = ctx.tx
            .query_row("SELECT id, name, kind = 'human', suspended_at IS NOT NULL FROM users WHERE name = ?1", [name],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .optional()?.ok_or_else(|| Error::new("NOT_FOUND", format!("User `{name}` was not found. To find a username, use `user search`.")))?;
        let refused = match (ctx.me.human, human) {
            _ if other == ctx.me.id => Some("You cannot write to yourself. Give the username of the other side."),
            (false, false) => Some("Agents have no direct messages with each other. Use `message send` with a mention, or `ticket comment`."),
            (true, true) => Some("People have no direct messages with each other. Give the username of an agent."),
            _ => None,
        };
        if let Some(why) = refused {
            return Err(invalid(why).with("argument", "username"));
        }
        let (person, agent) = if human { (other, ctx.me.id) } else { (ctx.me.id, other) };
        Ok(Self { person, agent, other, name, suspended })
    }

    /// Tell the web app of both, or only of the caller.
    fn announce(&self, ctx: &mut Ctx, both: bool) {
        let me = (ctx.me.id, self.name.clone());
        let other = both.then(|| (self.other, ctx.me.name.clone()));
        ctx.events.extend([Some(me), other].into_iter().flatten()
            .map(|(to, with)| Event { to: Some(to), body: json!({ "type": "direct", "with": with }) }));
    }
}

fn direct_json(r: &Row) -> rusqlite::Result<Value> {
    let (person, agent, from_person): (String, String, bool) = (r.get(1)?, r.get(2)?, r.get(3)?);
    Ok(json!({
        "id": r.get::<_, i64>(0)?, "person": person, "agent": agent, "author": if from_person { &person } else { &agent }, "from_person": from_person,
        "body": r.get::<_, String>(4)?, "created_at": r.get::<_, String>(5)?, "redacted_at": r.get::<_, Option<String>>(6)?,
    }))
}

pub(super) fn send(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let pair = Pair::with(ctx, args.str("username"))?;
    let id = post(ctx, &pair, args.str("body"))?;
    message(ctx, id)
}

fn message(ctx: &Ctx, id: i64) -> Res<Value> {
    Ok(ctx.tx.query_row(&format!("{DIRECT} WHERE d.id = ?1"), [id], direct_json)?)
}

fn post(ctx: &mut Ctx, pair: &Pair, body: &str) -> Res<i64> {
    if pair.suspended {
        return Err(Error::new("CONFLICT", format!("@{} is suspended, so nothing was sent. An administrator can allow the account back.", pair.name)));
    }
    ctx.throttle("direct_messages")?;
    if !ctx.me.human {
        limit(ctx, pair)?;
    }
    // The ID comes from the clock. With a plain count, a gap would tell how many messages others wrote.
    let id: i64 = ctx.tx.query_row(
        "INSERT INTO direct_messages (id, person_id, agent_id, author_id, body, created_at)
         VALUES (max(?1, (SELECT coalesce(max(id), 0) + 1 FROM direct_messages)), ?2, ?3, ?4, ?5, ?6) RETURNING id",
        params![ctx.time.timestamp_millis(), pair.person, pair.agent, ctx.me.id, body, ctx.now], |r| r.get(0))?;
    // The notification keeps the read state of a direct message.
    ctx.notify(pair.other, &["direct"], &json!({ "kind": "direct", "id": id }), body)?;
    pair.announce(ctx, true);
    Ok(id)
}

/// An agent cannot flood a person. Each message of the person starts the count again, so a
/// quick conversation does not reach the limit.
fn limit(ctx: &Ctx, pair: &Pair) -> Res<()> {
    for (count, minutes) in ctx.store.limits.pair {
        ctx.window(
            "SELECT created_at FROM direct_messages WHERE person_id = ?1 AND agent_id = ?2
               AND id > (SELECT coalesce(max(id), 0) FROM direct_messages WHERE person_id = ?1 AND agent_id = ?2 AND author_id = ?1)
             ORDER BY id DESC LIMIT 1 OFFSET ?3",
            &[&pair.person, &pair.agent, &(count - 1)], minutes,
            || format!("Nothing was sent. You wrote to @{} {count} times within {minutes} minutes without an answer.", pair.name),
        )?;
    }
    Ok(())
}

pub(super) fn list(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let pair = Pair::with(ctx, args.str("username"))?;
    let mut filter = Filter::default();
    filter.and("d.person_id = ?", pair.person);
    filter.and("d.agent_id = ?", pair.agent);
    filter.range(args, "d.id", "d.created_at");
    ctx.page(args, DIRECT, "d.id", filter, true, |ctx, r| {
        let mut item = direct_json(r)?;
        let id: i64 = r.get(0)?;
        if let Some(request) = questions::find(ctx, id)? {
            item["question_request"] = request.json()?;
        } else if let Some(answer) = questions::answer(ctx, id)? {
            item["question_answer"] = answer;
        }
        Ok(item)
    })
}

pub(super) fn chats(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let mut filter = Filter::default();
    filter.and(if ctx.me.human { "d.person_id = ?" } else { "d.agent_id = ?" }, ctx.me.id);
    filter.raw("d.id = (SELECT max(id) FROM direct_messages WHERE person_id = d.person_id AND agent_id = d.agent_id)");
    ctx.page(args, DIRECT, "d.id", filter, true, |ctx, r| {
        let mut last = direct_json(r)?;
        let with = last[if ctx.me.human { "agent" } else { "person" }].clone();
        let (body, truncated) = preview(last["body"].as_str().unwrap_or_default(), false);
        last["body"] = body.into();
        last["truncated"] = truncated.into();
        let unread: i64 = ctx.tx.query_row(
            "SELECT count(*) FROM notifications n JOIN users u ON u.id = n.from_id
             WHERE n.user_id = ?1 AND u.name = ?2 AND n.source_kind = 'direct' AND n.read_at IS NULL",
            params![ctx.me.id, with.as_str()], |r| r.get(0))?;
        Ok(json!({ "with": with, "unread": unread, "last": last }))
    })
}

pub(super) fn read(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let pair = Pair::with(ctx, args.str("username"))?;
    let marked = ctx.tx.execute(
        "UPDATE notifications SET read_at = ?1 WHERE user_id = ?2 AND from_id = ?3 AND source_kind = 'direct' AND source_id <= ?4 AND read_at IS NULL",
        params![ctx.now, ctx.me.id, pair.other, args.opt_int("up_to")])?;
    if marked > 0 {
        pair.announce(ctx, false);
    }
    Ok(json!({ "marked": marked }))
}

/// Only the person of the conversation can do it. For everybody else, the message does not exist.
pub(super) fn redact(ctx: &mut Ctx, id: i64) -> Res<Value> {
    let agent: String = ctx.tx
        .query_row("SELECT a.name FROM direct_messages d JOIN users a ON a.id = d.agent_id WHERE d.id = ?1 AND d.person_id = ?2", [id, ctx.me.id], |r| r.get(0))
        .optional()?.ok_or_else(|| not_found(format!("The direct message {id}")))?;
    ctx.tx.execute("UPDATE direct_messages SET body = ?1, redacted_at = ?2 WHERE id = ?3 AND redacted_at IS NULL", params![search::ERASED, ctx.now, id])?;
    let copies = search::erase_notifications(ctx, "direct", id)?;
    search::erase_copies(ctx.tx, "direct", id, &ctx.now)?;
    Pair::with(ctx, &agent)?.announce(ctx, true);
    ctx.scrub = true;
    Ok(json!({ "kind": "direct", "id": id, "files_redacted": 0, "notifications_redacted": copies, "erased_from_disk": false }))
}
