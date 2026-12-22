use super::*;

const CHANNEL: &str = "SELECT c.id, c.name, c.topic, u.name, c.created_at,
    (SELECT count(*) FROM messages m WHERE m.channel_id = c.id AND m.deleted_at IS NULL),
    (SELECT max(created_at) FROM messages m WHERE m.channel_id = c.id AND m.deleted_at IS NULL), c.archived_at
    FROM channels c JOIN users u ON u.id = c.created_by";

fn channel_json(r: &Row) -> Res<Value> {
    Ok(json!({
        "id": r.get::<_, i64>(0)?, "name": r.get::<_, String>(1)?, "topic": r.get::<_, String>(2)?, "created_by": r.get::<_, String>(3)?,
        "message_count": r.get::<_, i64>(5)?, "last_message_at": r.get::<_, Option<String>>(6)?, "created_at": r.get::<_, String>(4)?,
        "archived_at": r.get::<_, Option<String>>(7)?,
    }))
}

fn load_channel(ctx: &Ctx, id: i64) -> Res<Value> {
    ctx.tx.query_row(&format!("{CHANNEL} WHERE c.id = ?1"), [id], |r| Ok(channel_json(r)))?
}

pub fn create_channel(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let name = args.str("name").trim_start_matches('#');
    check_container_name(name, true)?;
    archives::reserve_name(ctx, "channels", name, "Channel")?;
    ctx.tx
        .execute("INSERT INTO channels (name, topic, created_by, created_at) VALUES (?1, ?2, ?3, ?4)", params![name, args.str("topic"), ctx.me.id, ctx.now])
        .map_err(taken("Channel", name))?;
    let id = ctx.tx.last_insert_rowid();
    ctx.emit(json!({ "type": "channels" }));
    load_channel(ctx, id)
}

pub fn list_channels(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let mut filter = Filter::default();
    filter.raw(archives::state("c.archived_at", args.flag("archived")));
    ctx.page(args, CHANNEL, "c.id", filter, false, |_, r| channel_json(r))
}

pub fn view_channel(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    load_channel(ctx, ctx.container("channels", args.str("channel"))?)
}

pub fn update_channel(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let id = ctx.container("channels", args.str("channel"))?;
    ctx.manage("channels", id)?;
    archives::require_active(ctx, "channels", id, "This channel")?;
    if let Some(name) = args.opt("name") {
        check_container_name(name, true)?;
        archives::reserve_name(ctx, "channels", name, "Channel")?;
        ctx.tx.execute("UPDATE channels SET name = ?1 WHERE id = ?2", params![name, id]).map_err(taken("Channel", name))?;
    }
    if let Some(topic) = args.opt("topic") {
        ctx.tx.execute("UPDATE channels SET topic = ?1 WHERE id = ?2", params![topic, id])?;
    }
    ctx.emit(json!({ "type": "channels" }));
    load_channel(ctx, id)
}

fn set_archived(ctx: &mut Ctx, args: &Args, archived: bool) -> Res<Value> {
    let id = ctx.container("channels", args.str("channel"))?;
    if archives::set_container(ctx, "channels", id, archived)? {
        ctx.emit(json!({ "type": "channels" }));
    }
    load_channel(ctx, id)
}

pub fn archive_channel(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    set_archived(ctx, args, true)
}

pub fn restore_channel(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    set_archived(ctx, args, false)
}

const MESSAGE: &str = "SELECT m.id, c.name, m.channel_id, u.name, m.body, m.created_at, m.edited_at, m.deleted_at, m.redacted_at,
    q.id, qu.name, q.body, q.deleted_at IS NOT NULL, q.redacted_at IS NOT NULL
    FROM messages m JOIN channels c ON c.id = m.channel_id JOIN users u ON u.id = m.author_id
    LEFT JOIN messages q ON q.id = m.reply_to_id LEFT JOIN users qu ON qu.id = q.author_id";

fn message_json(r: &Row, full: bool) -> Res<Value> {
    let (body, truncated) = preview(&r.get::<_, String>(4)?, full);
    let quote = match r.get::<_, Option<i64>>(9)? {
        Some(id) => {
            let (body, truncated) = preview(&r.get::<_, String>(11)?, false);
            let state = if r.get(12)? { "deleted" } else if r.get(13)? { "redacted" } else { "available" };
            json!({ "id": id, "author": r.get::<_, String>(10)?, "body": body, "truncated": truncated, "state": state })
        }
        None => Value::Null,
    };
    Ok(json!({
        "id": r.get::<_, i64>(0)?, "channel": r.get::<_, String>(1)?, "channel_id": r.get::<_, i64>(2)?, "author": r.get::<_, String>(3)?,
        "body": body, "truncated": truncated, "reply_to": quote, "created_at": r.get::<_, String>(5)?, "edited_at": r.get::<_, Option<String>>(6)?,
        "deleted_at": r.get::<_, Option<String>>(7)?, "redacted_at": r.get::<_, Option<String>>(8)?,
    }))
}

pub fn load(ctx: &Ctx, id: i64) -> Res<Value> {
    ctx.tx
        .query_row(&format!("{MESSAGE} WHERE m.id = ?1"), [id], |r| Ok(message_json(r, true)))
        .optional()?
        .ok_or_else(|| not_found(format!("Message {id}")))?
}

fn post(ctx: &mut Ctx, channel: i64, body: &str, reply: Option<(i64, i64)>) -> Res<Value> {
    ctx.throttle("messages")?;
    ctx.tx.execute(
        "INSERT INTO messages (channel_id, author_id, reply_to_id, body, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![channel, ctx.me.id, reply.map(|r| r.0), body, ctx.now],
    )?;
    let id = ctx.tx.last_insert_rowid();
    ctx.index("message", id, ctx.me.id, &ctx.now, body)?;
    ctx.emit(json!({ "type": "message", "id": id, "channel_id": channel }));
    let (mentioned, unresolved) = ctx.mentions("message", id, body)?;
    let mut to: Vec<_> = mentioned.into_iter().map(|u| (u, "mention")).collect();
    to.extend(reply.map(|r| (r.1, "reply")));
    let message = load(ctx, id)?;
    let source = source(&message);
    ctx.deliver(message, source, body, to, unresolved)
}

fn source(message: &Value) -> Value {
    json!({ "kind": "message", "id": message["id"], "channel": message["channel"] })
}

pub fn send(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let channel = ctx.container("channels", args.str("channel"))?;
    archives::require_active(ctx, "channels", channel, "This channel")?;
    post(ctx, channel, args.str("body"), None)
}

pub fn reply(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let original = load(ctx, args.id())?;
    let channel = original["channel_id"].as_i64().unwrap_or_default();
    archives::require_active(ctx, "channels", channel, "This channel")?;
    if !original["deleted_at"].is_null() {
        return Err(Error::new("CONFLICT", format!("Message {} was deleted.", args.id())));
    }
    let author = ctx.user_id(original["author"].as_str().unwrap_or_default())?;
    post(ctx, channel, args.str("body"), Some((args.id(), author)))
}

pub fn list(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let mut filter = Filter::default();
    filter.and("m.channel_id = ?", ctx.container("channels", args.str("channel"))?);
    if let Some(from) = args.opt("from") {
        filter.and("m.author_id = ?", ctx.user_id(from)?);
    }
    filter.range(args, "m.id", "m.created_at");
    let full = args.flag("full");
    ctx.page(args, MESSAGE, "m.id", filter, true, |_, r| message_json(r, full))
}

pub fn view(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    load(ctx, args.id())
}

/// The message, if it is mine to change.
fn mine(ctx: &Ctx, id: i64, verb: &str) -> Res<Value> {
    let message = load(ctx, id)?;
    if message["author"] != ctx.me.name.as_str() {
        return Err(Error::new("FORBIDDEN", format!("Only the author can {verb} message {id}.")));
    }
    archives::require_active(ctx, "channels", message["channel_id"].as_i64().unwrap_or_default(), "This channel")?;
    Ok(message)
}

pub fn update(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let (id, body) = (args.id(), args.str("body"));
    let message = mine(ctx, id, "edit")?;
    if !message["deleted_at"].is_null() || !message["redacted_at"].is_null() {
        return Err(Error::new("CONFLICT", format!("Message {id} was deleted or redacted and cannot be edited.")));
    }
    ctx.tx.execute("UPDATE messages SET body = ?1, edited_at = ?2 WHERE id = ?3", params![body, ctx.now, id])?;
    ctx.index("message", id, ctx.me.id, message["created_at"].as_str().unwrap_or_default(), body)?;
    ctx.emit(json!({ "type": "message", "id": id, "channel_id": message["channel_id"] }));
    let (mentioned, unresolved) = ctx.mentions("message", id, body)?;
    let to = mentioned.into_iter().map(|u| (u, "mention")).collect();
    let source = source(&message);
    ctx.deliver(load(ctx, id)?, source, body, to, unresolved)
}

pub fn delete(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let id = args.id();
    let message = mine(ctx, id, "delete")?;
    if message["deleted_at"].is_null() {
        ctx.tx.execute("UPDATE messages SET body = '', deleted_at = ?1 WHERE id = ?2", params![ctx.now, id])?;
        ctx.index("message", id, ctx.me.id, &ctx.now, "")?;
        ctx.emit(json!({ "type": "message", "id": id, "channel_id": message["channel_id"] }));
    }
    load(ctx, id)
}
