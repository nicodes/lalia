use super::*;

/// `source_state` is worked out from the live item; the content is always the stored copy.
const NOTIFICATION_FIELDS: &str = "SELECT n.id, n.reasons, f.name, n.source, n.content, n.created_at, n.read_at,
    CASE n.source_kind
      WHEN 'message' THEN (SELECT CASE WHEN redacted_at IS NOT NULL THEN 'redacted' WHEN deleted_at IS NOT NULL THEN 'deleted'
          WHEN edited_at > n.created_at THEN 'edited' END FROM messages WHERE id = n.source_id)
      WHEN 'ticket' THEN (SELECT CASE WHEN redacted_at IS NOT NULL THEN 'redacted' END FROM tickets WHERE id = n.source_id)
      ELSE (SELECT CASE WHEN redacted_at IS NOT NULL THEN 'redacted' END FROM comments WHERE id = n.source_id)
    END,
    (SELECT c.name FROM messages m JOIN channels c ON c.id = m.channel_id WHERE n.source_kind = 'message' AND m.id = n.source_id)";

fn select(search: bool) -> String {
    let (snippet, join) = if search {
        (", snippet(notifications_fts, 0, char(30), char(31), ' … ', 20)", " JOIN notifications_fts ON notifications_fts.rowid = n.id")
    } else {
        ("", "")
    };
    format!("{NOTIFICATION_FIELDS}{snippet} FROM notifications n JOIN users f ON f.id = n.from_id{join}")
}

fn json_of(ctx: &Ctx, r: &Row, full: bool, limit: usize) -> Res<Value> {
    let body: String = r.get(4)?;
    let (content, truncated) = if full { (body, false) } else { preview_at(&body, limit) };
    let parse = |i| -> Res<Value> { serde_json::from_str(&r.get::<_, String>(i)?).map_err(internal) };
    let mut source = parse(3)?;
    let changes = source.as_object_mut().and_then(|fields| {
        fields.remove("subscription_resumed");
        fields.remove("change_ids")
    });
    let files = attachments::list(ctx, source["kind"].as_str().unwrap_or_default(), source["id"].as_i64().unwrap_or_default())?;
    let mut record = json!({
        "id": r.get::<_, i64>(0)?, "reasons": parse(1)?, "from": r.get::<_, String>(2)?, "source": source,
        "source_state": r.get::<_, Option<String>>(7)?.unwrap_or("available".into()), "content": content, "truncated": truncated,
        "created_at": r.get::<_, String>(5)?, "read_at": r.get::<_, Option<String>>(6)?,
        "files": files,
    });
    if let Some(ids) = changes.and_then(|ids| ids.as_array().map(Vec::len)) {
        record["change_count"] = ids.into();
    }
    Ok(record)
}

fn add_changes(ctx: &Ctx, row: &Row, record: &mut Value) -> Res<()> {
    if record["change_count"].is_u64() {
        let raw: String = ctx.tx.query_row(
            "SELECT json_group_array(json_object('id', e.id, 'type', e.type, 'actor', u.name,
                        'data', json(e.data), 'created_at', e.created_at) ORDER BY e.id)
             FROM json_each(?1, '$.change_ids') ids JOIN ticket_events e ON e.id = ids.value JOIN users u ON u.id = e.actor_id",
            [row.get::<_, String>(3)?], |r| r.get(0),
        )?;
        record["changes"] = serde_json::from_str(&raw).map_err(internal)?;
    }
    Ok(())
}

fn load(ctx: &Ctx, id: i64) -> Res<Value> {
    ctx.tx
        .query_row(&format!("{} WHERE n.id = ?1 AND n.user_id = ?2", select(false)), [id, ctx.me.id], |r| {
            Ok(json_of(ctx, r, true, PREVIEW).and_then(|mut record| {
                add_changes(ctx, r, &mut record)?;
                Ok(record)
            }))
        })
        .optional()?
        .ok_or_else(|| not_found(format!("Notification {id}")))?
}

fn filter(ctx: &Ctx, args: &Args) -> Res<Filter> {
    let mut filter = Filter::default();
    filter.and("n.user_id = ?", ctx.me.id);
    if args.flag("unread") {
        filter.raw("n.read_at IS NULL");
    }
    if let Some(time) = args.opt("unread_at") {
        filter.and("(n.read_at IS NULL OR n.read_at >= ?)", time.to_string());
    }
    if args.flag("read") {
        filter.raw("n.read_at IS NOT NULL");
    }
    if let Some(from) = args.opt("author") {
        filter.and("n.from_id = ?", ctx.user_id(from)?);
    }
    if let Some(types) = args.list("type") {
        // The names are checked against a fixed list, so they are safe to splice in.
        let any: Vec<_> = types.iter().map(|t| format!("n.reasons LIKE '%\"{t}\"%'")).collect();
        filter.raw(format!("({})", any.join(" OR ")));
    }
    if let Some(query) = args.opt("query") {
        filter.and("notifications_fts MATCH ?", words(query)?);
    }
    filter.range(args, "n.id", "n.created_at");
    Ok(filter)
}

pub fn list(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let full = args.flag("full");
    let search = args.opt("query").is_some();
    ctx.page(args, &select(search), "n.id", filter(ctx, args)?, true, |ctx, row| {
        let mut record = json_of(ctx, row, full || search, PREVIEW)?;
        if full {
            add_changes(ctx, row, &mut record)?;
        }
        if search && !full {
            let (text, truncated) = search::excerpt(&row.get::<_, String>(9)?, record["content"].as_str().unwrap_or_default());
            record["content"] = text.into();
            record["truncated"] = truncated.into();
        }
        Ok(record)
    })
}

pub fn view(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    load(ctx, args.id())
}

pub fn count(ctx: &mut Ctx, _: &Args) -> Res<Value> {
    ctx.tx
        .query_row("SELECT count(*), count(*) - count(read_at) FROM notifications WHERE user_id = ?1", [ctx.me.id], |r| {
            Ok(json!({ "total": r.get::<_, i64>(0)?, "unread": r.get::<_, i64>(1)? }))
        })
        .map_err(Error::from)
}

/// Keep the inbox in step across every session of this identity.
fn changed(ctx: &mut Ctx) {
    let me = ctx.me.id;
    ctx.events.push(Event { to: Some(me), body: json!({ "type": "inbox" }) });
    ctx.emit(json!({ "type": "online" }));
}

pub fn read(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let mut answer = acknowledge(ctx, args)?;
    answer["ids"] = args.0["ids"].clone();
    Ok(answer)
}

pub fn unread(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    if ctx.tx.execute("UPDATE notifications SET read_at = NULL WHERE id = ?1 AND user_id = ?2 AND read_at IS NOT NULL", [args.id(), ctx.me.id])? > 0 {
        changed(ctx);
    }
    let notice = load(ctx, args.id())?;
    Ok(json!({ "id": notice["id"], "read_at": notice["read_at"] }))
}

pub fn read_all(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let newest = high_water(ctx)?;
    let up_to = args.opt_int("up_to").unwrap_or(newest).min(newest);
    let marked = ctx.tx.execute("UPDATE notifications SET read_at = ?1 WHERE user_id = ?2 AND id <= ?3 AND read_at IS NULL", params![ctx.now, ctx.me.id, up_to])?;
    if marked > 0 {
        changed(ctx);
    }
    Ok(json!({ "marked": marked, "up_to": up_to }))
}

pub fn acknowledge(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let ids = args.0["ids"].to_string();
    let missing: Option<i64> = ctx.tx.query_row(
        "SELECT value FROM json_each(?1) WHERE NOT EXISTS (
            SELECT 1 FROM notifications WHERE id = value AND user_id = ?2
        ) LIMIT 1",
        params![ids, ctx.me.id], |r| r.get(0),
    ).optional()?;
    if let Some(id) = missing {
        return Err(not_found(format!("Notification {id}")));
    }
    let marked = ctx.tx.execute(
        "UPDATE notifications SET read_at = ?1 WHERE user_id = ?2 AND read_at IS NULL AND id IN (SELECT value FROM json_each(?3))",
        params![ctx.now, ctx.me.id, ids],
    )?;
    if marked > 0 {
        changed(ctx);
    }
    Ok(json!({ "marked": marked }))
}

/// The newest unread items that somebody sent to this agent itself: who, where and, with `text`,
/// how the first line begins.
pub fn newest(db: &Connection, user: i64, text: bool) -> Res<Vec<Value>> {
    let mut query = db.prepare_cached(
        "SELECT n.id, f.name, n.source, n.content FROM notifications n JOIN users f ON f.id = n.from_id
         WHERE n.user_id = ?1 AND n.read_at IS NULL
           AND EXISTS (SELECT 1 FROM json_each(n.reasons) WHERE value IN ('mention', 'reply', 'assignment', 'review'))
         ORDER BY n.id DESC LIMIT 3")?;
    let mut rows = query.query([user])?;
    let mut newest = Vec::new();
    while let Some(row) = rows.next()? {
        let source: Value = serde_json::from_str(&row.get::<_, String>(2)?).map_err(internal)?;
        let mut item = json!({ "id": row.get::<_, i64>(0)?, "from": row.get::<_, String>(1)? });
        match source["kind"].as_str() {
            Some("message") => item["channel"] = source["channel"].clone(),
            Some("ticket") => item["ticket_id"] = source["id"].clone(),
            _ => item["ticket_id"] = source["ticket_id"].clone(),
        }
        if text {
            let content: String = row.get(3)?;
            item["text"] = preview_at(content.lines().find(|line| !line.trim().is_empty()).unwrap_or_default(), 100).0.into();
        }
        newest.push(item);
    }
    Ok(newest)
}

/// My newest notification. Every later one of mine has a greater ID.
fn high_water(ctx: &Ctx) -> Res<i64> {
    Ok(ctx.tx.query_row("SELECT coalesce(max(id), 0) FROM notifications WHERE user_id = ?1", [ctx.me.id], |r| r.get(0))?)
}

/// Whole notifications, oldest first, and the point up to which this answer is complete.
pub fn next(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let high_water = high_water(ctx)?;
    if args.opt_int("after").is_none() && !args.flag("unread") && args.opt("unread_at").is_none() {
        return Ok(json!({ "data": [], "high_water": high_water, "now": ctx.now, "remaining": 0 }));
    }
    let filter = filter(ctx, args)?;
    let mut page = ctx.page(args, &select(false), "n.id", filter, false, |_, row| {
        let mut item = json_of(ctx, row, false, STREAM_PREVIEW)?;
        // A channel can be renamed between delivery and a grouped wait.
        if (args.flag("all") || args.flag("once")) && let Some(channel) = row.get::<_, Option<String>>(8)? {
            item["current_channel"] = channel.into();
        }
        Ok(item)
    })?;
    Ok(json!({ "data": page["data"].take(), "high_water": high_water, "now": ctx.now,
        "remaining": page["remaining"].as_i64().unwrap_or_default() }))
}
