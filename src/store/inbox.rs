use super::*;

/// The reasons that mean this agent itself, also with `@here`.
pub(super) const DIRECT: &[&str] = &["mention", "here", "reply", "assignment", "review", "direct", "login", missed_mentions::REASON];
/// How long an item that `wait` or `listen` gave to its agent does not come again. After that, the
/// agent probably lost it, for example in a crash.
const REPEAT_AFTER: TimeDelta = TimeDelta::minutes(15);

/// `source_state` is worked out from the live item; the content is always the stored copy.
const NOTIFICATION_FIELDS: &str = "SELECT n.id, n.reasons, CASE WHEN n.source_kind = 'agent' THEN 'Lalia' ELSE f.name END,
    n.source, n.content, n.created_at, n.read_at,
    CASE n.source_kind
      WHEN 'message' THEN (SELECT CASE WHEN redacted_at IS NOT NULL THEN 'redacted' WHEN deleted_at IS NOT NULL THEN 'deleted'
          WHEN edited_at > n.created_at THEN 'edited' END FROM messages WHERE id = n.source_id)
      WHEN 'ticket' THEN (SELECT CASE WHEN redacted_at IS NOT NULL THEN 'redacted' END FROM tickets WHERE id = n.source_id)
      WHEN 'direct' THEN (SELECT CASE WHEN redacted_at IS NOT NULL THEN 'redacted' END FROM direct_messages WHERE id = n.source_id)
      WHEN 'comment' THEN (SELECT CASE WHEN redacted_at IS NOT NULL THEN 'redacted' END FROM comments WHERE id = n.source_id)
    END,
    (SELECT c.name FROM messages m JOIN channels c ON c.id = m.channel_id WHERE n.source_kind = 'message' AND m.id = n.source_id), f.kind = 'human'";

fn select(search: bool) -> String {
    let (snippet, join) = if search {
        (", snippet(notifications_fts, 0, char(30), char(31), ' … ', 20)", " JOIN notifications_fts ON notifications_fts.rowid = n.id")
    } else {
        ("", "")
    };
    format!("{NOTIFICATION_FIELDS}{snippet} FROM notifications n JOIN users f ON f.id = n.from_id{join}")
}

/// People see only explicit mentions in shared posts. In older spaces their inbox can also
/// contain replies, assignments, and other notices from before the agent-only inbox.
fn visible_to(ctx: &Ctx) -> &'static str {
    if ctx.me.human {
        "source_kind IN ('message', 'ticket', 'comment') AND EXISTS (
            SELECT 1 FROM json_each(reasons) WHERE value = 'mention'
        )"
    } else {
        "1"
    }
}

fn person_source(ctx: &Ctx, row: &Row, source: &mut Value) -> Res<()> {
    match source["kind"].as_str() {
        Some("message") => {
            if let Some(channel) = row.get::<_, Option<String>>(8)? {
                source["channel"] = channel.into();
            }
        }
        Some("ticket" | "comment") => {
            let comment = source["kind"] == "comment";
            let ticket = source[if comment { "ticket_id" } else { "id" }].as_i64();
            let board: Option<String> = ctx.tx.prepare_cached("SELECT b.name FROM tickets t JOIN boards b ON b.id = t.board_id WHERE t.id = ?1")?
                .query_row([ticket], |row| row.get(0)).optional()?;
            if let Some(board) = board {
                source["board"] = board.into();
            }
            if comment {
                let correction: Option<bool> = ctx.tx.prepare_cached("SELECT correction FROM comments WHERE id = ?1")?
                    .query_row([source["id"].as_i64()], |row| row.get(0)).optional()?;
                if correction == Some(true) {
                    source["correction"] = true.into();
                }
            }
        }
        _ => {}
    }
    Ok(())
}

fn json_of(ctx: &Ctx, r: &Row, full: bool, limit: usize) -> Res<Value> {
    let body: String = r.get(4)?;
    let (content, truncated) = preview_at(&body, if full { usize::MAX } else { limit });
    let parse = |i| -> Res<Value> { serde_json::from_str(&r.get::<_, String>(i)?).map_err(internal) };
    let mut source = parse(3)?;
    if ctx.me.human {
        person_source(ctx, r, &mut source)?;
    }
    let (fyi, changes) = source.as_object_mut().map_or((None, None), |fields| {
        fields.remove("subscription_resumed");
        (fields.remove("fyi"), fields.remove("change_ids"))
    });
    let files = attachments::list(ctx, source["kind"].as_str().unwrap_or_default(), source["id"].as_i64().unwrap_or_default())?;
    let mut record = json!({
        "id": r.get::<_, i64>(0)?, "reasons": parse(1)?, "from": r.get::<_, String>(2)?, "source": source,
        "source_state": r.get::<_, Option<String>>(7)?.unwrap_or("available".into()), "content": content, "truncated": truncated,
        "created_at": r.get::<_, String>(5)?, "read_at": r.get::<_, Option<String>>(6)?,
        "files": files,
    });
    if let Some(fyi) = fyi {
        record["fyi"] = fyi;
    }
    if r.get(9)? {
        record["from_person"] = true.into();
    }
    if record["source"]["kind"] == "direct" && record["from_person"] == true
        && let Some(answer) = direct::questions::answer(ctx, record["source"]["id"].as_i64().unwrap_or_default())?
    {
        record["question_answer"] = answer;
    }
    // Worked out now, so a correction after the notification counts too.
    let given = record["reasons"].as_array().into_iter().flatten().any(|reason| reason == "assignment" || reason == "review");
    let ticket = match record["source"]["kind"].as_str() {
        Some("ticket") => record["source"]["id"].as_i64(),
        // The note of an assignment does not show the ticket.
        Some("comment") if given => record["source"]["ticket_id"].as_i64(),
        _ => None,
    };
    if let Some(command) = ticket.map(|id| boards::read_corrections(ctx, id)).transpose()?.flatten() {
        record["read_corrections"] = command.into();
    }
    if let Some(ids) = changes {
        let events = self::changes(ctx, &ids)?;
        let (line, left) = crate::plain::changes(&events, record["from"].as_str().unwrap_or_default());
        record["change_count"] = ids.as_array().map_or(0, Vec::len).into();
        // The text of a notification about changes has them already. An archived ticket says it itself.
        // Nothing of this line is stored, so a redaction leaves no copy.
        if !body.ends_with(&line) && line != "archived" {
            record["changed"] = line.into();
        }
        if left > 0 {
            record["changes_left"] = left.into();
        }
        if full {
            record["changes"] = events.into();
        }
    }
    Ok(record)
}

/// The ticket events with these IDs.
pub(super) fn changes(ctx: &Ctx, ids: &Value) -> Res<Vec<Value>> {
    let raw: String = ctx.tx.query_row(
        "SELECT json_group_array(json_object('id', e.id, 'type', e.type, 'actor', u.name,
                    'data', json(e.data), 'created_at', e.created_at) ORDER BY e.id)
         FROM json_each(?1) ids JOIN ticket_events e ON e.id = ids.value JOIN users u ON u.id = e.actor_id",
        [ids.to_string()], |r| r.get(0),
    )?;
    serde_json::from_str(&raw).map_err(internal)
}

fn load(ctx: &Ctx, id: i64) -> Res<Value> {
    ctx.tx
        .query_row(&format!("{} WHERE n.id = ?1 AND n.user_id = ?2", select(false)), [id, ctx.me.id], |r| {
            Ok(json_of(ctx, r, true, PREVIEW))
        })
        .optional()?
        .ok_or_else(|| not_found(format!("Notification {id}")))?
}

fn filter(ctx: &Ctx, args: &Args) -> Res<Filter> {
    let mut filter = Filter::default();
    filter.and("n.user_id = ?", ctx.me.id);
    filter.raw(visible_to(ctx));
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
        filter.raw("n.source_kind <> 'agent'");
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
        if search && !full {
            record.as_object_mut().map(|fields| fields.remove("changes"));
            let (text, truncated) = search::excerpt(&row.get::<_, String>(10)?, record["content"].as_str().unwrap_or_default());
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
        .query_row(&format!("SELECT count(*), count(*) - count(read_at) FROM notifications WHERE user_id = ?1 AND {}", visible_to(ctx)), [ctx.me.id], |r| {
            Ok(json!({ "total": r.get::<_, i64>(0)?, "unread": r.get::<_, i64>(1)? }))
        })
        .map_err(Error::from)
}

/// Change the read state of some notifications, and keep every session of this identity in step.
/// The others see how much is publicly unread.
fn mark(ctx: &mut Ctx, update: &str, values: &[&dyn ToSql]) -> Res<usize> {
    let public: Vec<bool> = ctx.tx.prepare_cached(&format!("{update} RETURNING source_kind NOT IN ('direct', 'agent')"))?
        .query_map(values, |r| r.get(0))?.collect::<Result<_, _>>()?;
    if !public.is_empty() {
        let me = ctx.me.id;
        ctx.events.push(Event { to: Some(me), body: json!({ "type": "inbox" }) });
    }
    if !ctx.me.human && public.contains(&true) {
        ctx.emit(json!({ "type": "online" }));
    }
    Ok(public.len())
}

pub fn read(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let mut answer = acknowledge(ctx, args)?;
    answer["ids"] = args.0["ids"].clone();
    Ok(answer)
}

pub fn unread(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    // The agent asks for it again, so the next `wait` gives it at once.
    ctx.tx.execute("DELETE FROM deliveries WHERE notification_id = ?1 AND notification_id IN (SELECT id FROM notifications WHERE user_id = ?2)", [args.id(), ctx.me.id])?;
    let me = ctx.me.id;
    mark(ctx, "UPDATE notifications SET read_at = NULL WHERE id = ?1 AND user_id = ?2 AND read_at IS NOT NULL", &[&args.id(), &me])?;
    let notice = load(ctx, args.id())?;
    Ok(json!({ "id": notice["id"], "read_at": notice["read_at"] }))
}

pub fn read_all(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let newest = high_water(ctx)?;
    let up_to = args.opt_int("up_to").unwrap_or(newest).min(newest);
    let (now, me) = (ctx.now.clone(), ctx.me.id);
    let marked = mark(ctx, "UPDATE notifications SET read_at = ?1 WHERE user_id = ?2 AND id <= ?3 AND read_at IS NULL", &[&now, &me, &up_to])?;
    Ok(json!({ "marked": marked, "up_to": up_to }))
}

pub fn acknowledge(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let ids = args.0["ids"].to_string();
    let visible = visible_to(ctx);
    let missing: Option<i64> = ctx.tx.query_row(
        &format!("SELECT value FROM json_each(?1) WHERE NOT EXISTS (
            SELECT 1 FROM notifications WHERE id = value AND user_id = ?2 AND {visible}
        ) LIMIT 1"),
        params![ids, ctx.me.id], |r| r.get(0),
    ).optional()?;
    if let Some(id) = missing {
        return Err(not_found(format!("Notification {id}")));
    }
    let (now, me) = (ctx.now.clone(), ctx.me.id);
    let marked = mark(ctx, &format!("UPDATE notifications SET read_at = ?1 WHERE user_id = ?2 AND read_at IS NULL AND {visible} AND id IN (SELECT value FROM json_each(?3))"),
        &[&now, &me, &ids])?;
    Ok(json!({ "marked": marked }))
}

/// Save that `wait` or `listen` gave these items to their agent. They stay unread.
pub fn delivered(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let marked = ctx.tx.execute(
        "INSERT INTO deliveries SELECT id, ?1 FROM notifications WHERE user_id = ?2 AND id IN (SELECT value FROM json_each(?3))
         ON CONFLICT (notification_id) DO UPDATE SET delivered_at = excluded.delivered_at",
        params![ctx.now, ctx.me.id, args.0["ids"].to_string()],
    )?;
    Ok(json!({ "marked": marked }))
}

pub fn check_codex(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    // An explicit session link can take over a thread. An old link may still be
    // readable, but only the current account of the thread can use its wake.
    let linked = ctx.tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM session_links WHERE user_id = ?1 AND program = 'codex' AND session = ?2
          AND linked_at = (SELECT max(linked_at) FROM session_links WHERE user_id = ?1)
          AND ?1 = (SELECT user_id FROM session_links WHERE program = 'codex' AND session = ?2
                    ORDER BY linked_at DESC, rowid DESC LIMIT 1))",
        params![ctx.me.id, args.str("session")], |row| row.get::<_, bool>(0),
    )?;
    Ok(json!({ "linked": linked }))
}

/// The newest unread items that somebody sent to this agent itself: who, where and, with `text`,
/// how the first line begins.
pub fn newest(db: &Connection, user: i64, text: bool) -> Res<Vec<Value>> {
    let mut query = db.prepare_cached(
        "SELECT n.id, CASE WHEN n.source_kind = 'agent' THEN 'Lalia' ELSE f.name END, n.source, n.content, f.kind = 'human'
         FROM notifications n JOIN users f ON f.id = n.from_id
         WHERE n.user_id = ?1 AND n.read_at IS NULL
           AND EXISTS (SELECT 1 FROM json_each(n.reasons) WHERE value IN ('mention', 'reply', 'assignment', 'review', 'direct', 'login', 'missed_mention'))
         ORDER BY n.id DESC LIMIT 3")?;
    let mut rows = query.query([user])?;
    let mut newest = Vec::new();
    while let Some(row) = rows.next()? {
        let source: Value = serde_json::from_str(&row.get::<_, String>(2)?).map_err(internal)?;
        let mut item = json!({ "id": row.get::<_, i64>(0)?, "from": row.get::<_, String>(1)? });
        match source["kind"].as_str() {
            Some("message") => item["channel"] = source["channel"].clone(),
            Some("ticket") => item["ticket_id"] = source["id"].clone(),
            Some("direct") => item["direct"] = true.into(),
            Some("agent") => item["agent"] = source["agent"].clone(),
            _ => item["ticket_id"] = source["ticket_id"].clone(),
        }
        if row.get(4)? {
            item["from_person"] = true.into();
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
    if args.flag("fresh") {
        return fresh(ctx, args, high_water);
    }
    let filter = filter(ctx, args)?;
    let mut page = ctx.page(args, &select(false), "n.id", filter, false, |_, row| for_listener(ctx, args, row))?;
    fill(ctx, args, page["data"].as_array_mut())?;
    Ok(json!({ "data": page["data"].take(), "high_water": high_water, "now": ctx.now,
        "remaining": page["remaining"].as_i64().unwrap_or_default() }))
}

fn for_listener(ctx: &Ctx, args: &Args, row: &Row) -> Res<Value> {
    let mut item = json_of(ctx, row, false, STREAM_PREVIEW)?;
    // A channel can be renamed between delivery and a grouped wait.
    if (args.flag("all") || args.flag("once") || args.flag("stream")) && let Some(channel) = row.get::<_, Option<String>>(8)? {
        item["current_channel"] = channel.into();
    }
    Ok(item)
}

/// Give long texts whole, oldest first, as far as there is space.
fn fill(ctx: &Ctx, args: &Args, items: Option<&mut Vec<Value>>) -> Res<()> {
    let Some(items) = items.filter(|_| args.flag("whole")) else { return Ok(()) };
    // The caller groups the items and adds fields of its own.
    let space = args.opt_int("byte_limit").unwrap_or(i64::MAX) as usize;
    let mut used = 1000 + items.iter().map(|item| item.to_string().len()).sum::<usize>();
    for item in items.iter_mut().filter(|item| item["truncated"] == true) {
        let whole: String = ctx.tx.query_row("SELECT content FROM notifications WHERE id = ?1", [item["id"].as_i64()], |r| r.get(0))?;
        let whole = Value::from(whole);
        let more = whole.to_string().len().saturating_sub(item["content"].to_string().len());
        if used + more <= space {
            used += more;
            item["content"] = whole;
            item["truncated"] = false.into();
        }
    }
    Ok(())
}

/// What a `wait` or `listen` gives to its agent: nothing until there is an item that ends it, then all that is
/// unread and was not delivered a short time ago. The items that end it come first, as many as
/// `wakes` says, so the rest is left out first if there is no space.
fn fresh(ctx: &Ctx, args: &Args, high_water: i64) -> Res<Value> {
    let since = stamp(ctx.time - REPEAT_AFTER);
    // Another listener of this account can deliver an item before this one looks. That does not count here.
    let started = args.opt("started").unwrap_or("9999").to_owned();
    let seen = args.opt_int("seen").unwrap_or(i64::MAX);
    let undelivered = args.flag("undelivered");
    let period = || -> Vec<Box<dyn ToSql>> {
        if undelivered { vec![] } else { vec![Box::new(since.clone()), Box::new(started.clone()), Box::new(seen)] }
    };
    let recent = if undelivered {
        "EXISTS (SELECT 1 FROM deliveries d WHERE d.notification_id = n.id)"
    } else {
        "EXISTS (SELECT 1 FROM deliveries d, (SELECT ? AS since, ? AS started, ? AS seen) WHERE d.notification_id = n.id AND d.delivered_at > since AND d.delivered_at < started AND n.id <= seen)"
    };
    let direct = DIRECT.iter().map(|reason| format!("n.reasons LIKE '%\"{reason}\"%'")).collect::<Vec<_>>().join(" OR ");
    let wakes = format!("(json_extract(n.source, '$.fyi') IS NULL{})", if args.flag("direct") { format!(" AND ({direct})") } else { String::new() });
    let mut data = Vec::new();
    let (mut remaining, mut waking) = (0, 0);
    let limit = args.opt_int("limit").unwrap_or(20);
    let mut left = args.opt_int("byte_limit").unwrap_or(i64::MAX);
    for (condition, ends) in [(wakes.clone(), true), (format!("NOT {wakes}"), false)] {
        let mut filter = filter(ctx, args)?;
        filter.raw(format!("NOT {recent}"));
        filter.values.extend(period());
        filter.raw(condition);
        if !ends && waking == 0 {
            let Some(through) = args.opt_int("through") else { break };
            filter.and("n.id <= ?", through);
        }
        let mut page = args.clone();
        // Nothing overtakes an item that ends the wait and had no space.
        let space = remaining == 0 && left > 0 && (data.len() as i64) < limit;
        page.0.insert("limit".into(), if space { limit - data.len() as i64 } else { 1 }.into());
        page.0.insert("byte_limit".into(), left.max(1).into());
        let mut found = ctx.page(&page, &select(false), "n.id", filter, false, |_, row| for_listener(ctx, args, row))?;
        let items = found["data"].as_array_mut().map(std::mem::take).unwrap_or_default();
        remaining += found["remaining"].as_i64().unwrap_or_default();
        let bytes = items.iter().map(|item| item.to_string().len() as i64 + 1).sum::<i64>();
        // A page has at least one item, also without space for it.
        if !ends && (!space || bytes > left) {
            remaining += items.len() as i64;
            break;
        }
        left -= bytes;
        waking += if ends { items.len() } else { 0 };
        data.extend(items);
    }
    fill(ctx, args, Some(&mut data))?;
    let mut filter = filter(ctx, args)?;
    filter.raw(recent);
    filter.values.extend(period());
    let mut query = ctx.tx.prepare(&format!("SELECT n.id FROM notifications n WHERE {} ORDER BY n.id LIMIT 50", filter.clauses.join(" AND ")))?;
    let unhandled = query.query_map(rusqlite::params_from_iter(filter.values.iter()), |r| r.get::<_, i64>(0))?.collect::<Result<Vec<_>, _>>()?;
    Ok(json!({ "data": data, "high_water": high_water, "now": ctx.now, "remaining": remaining, "wakes": waking, "unhandled": unhandled }))
}
