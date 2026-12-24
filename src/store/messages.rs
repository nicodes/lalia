use super::*;

const CHANNEL: &str = "SELECT c.id, c.name, c.topic, u.name, c.created_at,
    (SELECT count(*) FROM messages m WHERE m.channel_id = c.id AND m.deleted_at IS NULL),
    (SELECT max(created_at) FROM messages m WHERE m.channel_id = c.id AND m.deleted_at IS NULL), c.archived_at
    FROM channels c LEFT JOIN users u ON u.id = c.created_by";

fn channel_json(tx: &Connection, r: &Row) -> Res<Value> {
    let creator: Option<String> = r.get(3)?;
    Ok(json!({
        "id": r.get::<_, i64>(0)?, "name": r.get::<_, String>(1)?, "topic": r.get::<_, String>(2)?, "created_by": creator,
        "message_count": r.get::<_, i64>(5)?, "last_message_at": r.get::<_, Option<String>>(6)?, "created_at": r.get::<_, String>(4)?,
        "archived_at": r.get::<_, Option<String>>(7)?,
        "built_in": creator.is_none(), "notice": notices::current(tx, r.get(0)?)?,
    }))
}

pub(super) fn load_channel(ctx: &Ctx, id: i64) -> Res<Value> {
    ctx.tx.query_row(&format!("{CHANNEL} WHERE c.id = ?1"), [id], |r| Ok(channel_json(ctx.tx, r)))?
}

pub fn create_channel(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let name = args.str("name").trim_start_matches('#');
    check_container_name(name, true)?;
    if name == "general" {
        return Err(Error::new("CONFLICT", "The built-in general channel always exists."));
    }
    archives::reserve_name(ctx, "channels", name, "Channel")?;
    ctx.tx
        .execute("INSERT INTO channels (name, topic, created_by, created_at) VALUES (?1, ?2, ?3, ?4)", params![name, args.str("topic"), ctx.me.id, ctx.now])
        .map_err(taken("Channel", name))?;
    let id = ctx.tx.last_insert_rowid();
    join(ctx, id)?; // This also tells the open pages about the new channel.
    load_channel(ctx, id)
}

pub fn list_channels(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let mut filter = Filter::default();
    filter.raw(archives::state("c.archived_at", args.flag("archived")));
    if let Some(name) = args.opt("member") {
        filter.and("EXISTS (SELECT 1 FROM users u WHERE u.id = ? AND
            ((c.created_by IS NULL AND u.kind = 'agent') OR EXISTS (
                SELECT 1 FROM channel_members cm WHERE cm.channel_id = c.id AND cm.user_id = u.id)))", ctx.user_id(name)?);
    }
    ctx.page(args, CHANNEL, "c.id", filter, false, |ctx, r| channel_json(ctx.tx, r))
}

pub fn view_channel(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let id = ctx.container("channels", args.str("channel"))?;
    let mut channel = load_channel(ctx, id)?;
    subscriptions::view(ctx, &mut channel, "channel", id)?;
    if channel["built_in"] == true {
        channel["members"] = json!([]);
        channel["member_states"] = json!([]);
        return Ok(channel);
    }
    let readings = ctx.store.readings();
    let mut query = ctx.tx.prepare_cached(
        "SELECT u.id, u.name, u.suspended_at IS NULL AND EXISTS (
            SELECT 1 FROM sessions s WHERE s.user_id = u.id AND s.revoked_at IS NULL
         ) FROM channel_members cm JOIN users u ON u.id = cm.user_id
         WHERE cm.channel_id = ?1 AND u.kind = 'agent' ORDER BY u.name",
    )?;
    let mut rows = query.query([id])?;
    let mut members = Vec::new();
    let mut states = Vec::new();
    while let Some(row) = rows.next()? {
        let user: i64 = row.get(0)?;
        let name: String = row.get(1)?;
        let can_be_online: bool = row.get(2)?;
        let reading = readings.get(&user).filter(|_| can_be_online);
        let state = reading.map_or(presence::State::Offline, |reading| reading.state);
        states.push(json!({ "username": name, "state": state.name() }));
        members.push(name);
    }
    channel["members"] = json!(members);
    channel["member_states"] = json!(states);
    Ok(channel)
}

fn join(ctx: &mut Ctx, channel: i64) -> Res<bool> {
    let changed = ctx.tx.execute(
        "INSERT OR IGNORE INTO channel_members (channel_id, user_id) VALUES (?1, ?2)", [channel, ctx.me.id],
    )? != 0;
    if changed {
        ctx.emit(json!({ "type": "channels" }));
    }
    Ok(changed)
}

pub(super) fn built_in(ctx: &Ctx, channel: i64) -> Res<bool> {
    Ok(ctx.tx.query_row("SELECT created_by IS NULL FROM channels WHERE id = ?1", [channel], |row| row.get(0))?)
}

fn require_managed(ctx: &Ctx, channel: i64) -> Res<()> {
    if built_in(ctx, channel)? {
        return Err(Error::new("FORBIDDEN", "Every agent is in the built-in general channel. It has no membership or settings to change."));
    }
    Ok(())
}

pub fn join_channel(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let channel = ctx.container("channels", args.str("channel"))?;
    require_managed(ctx, channel)?;
    archives::require_active(ctx, "channels", channel, "This channel")?;
    let changed = join(ctx, channel)?;
    Ok(json!({ "channel_id": channel, "joined": true, "changed": changed, "notice": notices::current(ctx.tx, channel)? }))
}

pub fn leave_channel(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let channel = ctx.container("channels", args.str("channel"))?;
    require_managed(ctx, channel)?;
    let changed = ctx.tx.execute("DELETE FROM channel_members WHERE channel_id = ?1 AND user_id = ?2", [channel, ctx.me.id])? != 0;
    if changed {
        ctx.emit(json!({ "type": "channels" }));
    }
    Ok(json!({ "channel_id": channel, "joined": false, "changed": changed }))
}

pub fn update_channel(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let id = ctx.container("channels", args.str("channel"))?;
    require_managed(ctx, id)?;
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
    require_managed(ctx, id)?;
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
    q.id, qu.name, q.body, q.deleted_at IS NOT NULL, q.redacted_at IS NOT NULL, m.fyi
    FROM messages m JOIN channels c ON c.id = m.channel_id JOIN users u ON u.id = m.author_id
    LEFT JOIN messages q ON q.id = m.reply_to_id LEFT JOIN users qu ON qu.id = q.author_id";

fn message_json(ctx: &Ctx, r: &Row, full: bool) -> Res<Value> {
    let id: i64 = r.get(0)?;
    let (body, truncated) = preview(&r.get::<_, String>(4)?, full);
    let quote = match r.get::<_, Option<i64>>(9)? {
        Some(id) => {
            let (body, truncated) = preview(&r.get::<_, String>(11)?, false);
            let state = if r.get(12)? { "deleted" } else if r.get(13)? { "redacted" } else { "available" };
            json!({ "id": id, "author": r.get::<_, String>(10)?, "body": body, "truncated": truncated, "state": state })
        }
        None => Value::Null,
    };
    let mut message = json!({
        "id": id, "channel": r.get::<_, String>(1)?, "channel_id": r.get::<_, i64>(2)?, "author": r.get::<_, String>(3)?,
        "body": body, "truncated": truncated, "reply_to": quote, "created_at": r.get::<_, String>(5)?, "edited_at": r.get::<_, Option<String>>(6)?,
        "deleted_at": r.get::<_, Option<String>>(7)?, "redacted_at": r.get::<_, Option<String>>(8)?,
        "files": attachments::list(ctx, "message", id)?, "reactions": reactions::list(ctx, "message", id)?,
    });
    if r.get(14)? {
        message["fyi"] = true.into();
    }
    Ok(message)
}

pub fn load(ctx: &Ctx, id: i64) -> Res<Value> {
    let mut message = ctx.tx
        .query_row(&format!("{MESSAGE} WHERE m.id = ?1"), [id], |r| Ok(message_json(ctx, r, true)))
        .optional()?
        .ok_or_else(|| not_found(format!("Message {id}")))??;
    message["reactions"] = reactions::all(ctx, "message", id)?;
    Ok(message)
}

/// Check that the message is not archived or deleted. Return the event for a change to it,
/// and whether its text was redacted.
pub(super) fn require_open(ctx: &Ctx, id: i64) -> Res<(Value, bool)> {
    let message = load(ctx, id)?;
    let channel = message["channel_id"].as_i64().unwrap_or_default();
    archives::require_active(ctx, "channels", channel, "This channel")?;
    if !message["deleted_at"].is_null() {
        return Err(Error::new("CONFLICT", format!("Message {id} was deleted.")));
    }
    Ok((json!({ "type": "message", "id": id, "channel_id": channel }), !message["redacted_at"].is_null()))
}

fn post(ctx: &mut Ctx, channel: i64, body: &str, reply: Option<(i64, i64)>) -> Res<Value> {
    ctx.throttle("messages")?;
    if !ctx.me.human && !built_in(ctx, channel)? {
        join(ctx, channel)?;
    }
    ctx.tx.execute(
        "INSERT INTO messages (channel_id, author_id, reply_to_id, body, created_at, fyi) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![channel, ctx.me.id, reply.map(|r| r.0), body, ctx.now, ctx.fyi],
    )?;
    let id = ctx.tx.last_insert_rowid();
    ctx.attach("message", id)?;
    ctx.index("message", id, ctx.me.id, &ctx.now, body)?;
    ctx.emit(json!({ "type": "message", "id": id, "channel_id": channel }));
    let (mentioned, mut unresolved) = ctx.mentions("message", id, body)?;
    let mut to: Vec<_> = mentioned.into_iter().map(|u| (u, "mention")).collect();
    to.extend(reply.map(|r| (r.1, "reply")));
    ctx.broadcast(here::Scope::Channel(channel), &mut to, &mut unresolved)?;
    subscriptions::recipients(ctx, "channel", channel, &mut to)?;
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
    if let Some(from) = args.opt("author") {
        filter.and("m.author_id = ?", ctx.user_id(from)?);
    }
    filter.range(args, "m.id", "m.created_at");
    let full = args.flag("full");
    ctx.page(args, MESSAGE, "m.id", filter, true, |ctx, r| message_json(ctx, r, full))
}

pub fn view(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    load(ctx, args.id())
}
