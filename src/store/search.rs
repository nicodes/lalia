use super::*;

const HIT: &str = "SELECT d.id, d.kind, d.item_id, u.name, documents_fts.content, d.created_at,
    c.name, t.id, (c.archived_at IS NOT NULL OR t.archived_at IS NOT NULL OR b.archived_at IS NOT NULL),
    snippet(documents_fts, 0, char(30), char(31), ' … ', 20), t.closed_at IS NOT NULL
    FROM documents d JOIN documents_fts ON documents_fts.rowid = d.id JOIN users u ON u.id = d.author_id
    LEFT JOIN messages m ON d.kind = 'message' AND m.id = d.item_id
    LEFT JOIN channels c ON c.id = m.channel_id
    LEFT JOIN comments k ON d.kind = 'comment' AND k.id = d.item_id
    LEFT JOIN tickets t ON t.id = CASE d.kind WHEN 'ticket' THEN d.item_id WHEN 'comment' THEN k.ticket_id END
    LEFT JOIN boards b ON b.id = t.board_id";

fn search(ctx: &mut Ctx, args: &Args, kinds: &[&str]) -> Res<Value> {
    let mut filter = Filter::default();
    filter.and("documents_fts MATCH ?", words(args.str("query"))?);
    // The kinds are checked against a fixed list, so they are safe to splice in.
    filter.raw(format!("d.kind IN ('{}')", kinds.join("','")));
    if let Some(author) = args.opt("author") {
        filter.and("d.author_id = ?", ctx.user_id(author)?);
    }
    let ticket_scope = ["board", "ticket", "column", "assignee", "reviewer", "tags", "finished", "pr"].iter().any(|name| args.0.contains_key(*name));
    let channel = args.opt("channel").map(|name| ctx.container("channels", name)).transpose()?;
    if let Some(channel) = channel {
        if !ticket_scope { filter.raw("d.kind = 'message'"); }
        filter.and("(d.kind <> 'message' OR c.id = ?)", channel);
    }
    if ticket_scope && channel.is_none() { filter.raw("d.kind <> 'message'"); }
    let board = args.opt("board").map(|name| ctx.container("boards", name)).transpose()?;
    if let Some(board) = board {
        filter.and("(d.kind = 'message' OR t.board_id = ?)", board);
    }
    if let Some(column) = args.opt("column") {
        let board = board.ok_or_else(|| invalid("Give a board when filtering by column.").with("argument", "board"))?;
        filter.and("(d.kind = 'message' OR t.column_id = ?)", boards::find_column(ctx, board, column)?);
    }
    if let Some(ticket) = args.opt_int("ticket") {
        filter.and("(d.kind = 'message' OR t.id = ?)", ticket);
    }
    ticket_people::filter(ctx, args, &mut filter, true)?;
    if let Some(status) = ticket_status::filter(args) {
        filter.raw(format!("(d.kind = 'message' OR {status})"));
    }
    for tag in args.list("tags").unwrap_or_default() {
        filter.and("(d.kind = 'message' OR EXISTS (SELECT 1 FROM ticket_tags WHERE ticket_id = t.id AND tag = ?))", tag.to_owned());
    }
    if let Some(pr) = args.opt("pr") {
        filter.and("(d.kind = 'message' OR EXISTS (SELECT 1 FROM ticket_prs p WHERE p.ticket_id = t.id AND p.url = ?))", pr.to_owned());
    }
    filter.range(args, "d.item_id", "d.created_at");
    let full = args.flag("full");
    ctx.page(args, HIT, "d.id", filter, true, |ctx, r| {
        let kind: String = r.get(1)?;
        let id: i64 = r.get(2)?;
        let content: String = r.get(4)?;
        let (text, truncated) = if full { (content, false) } else {
            excerpt(&r.get::<_, String>(9)?, &content)
        };
        let status = if kind == "message" { None } else { Some(ticket_status::name(r.get(10)?)) };
        Ok(json!({
            "kind": kind, "status": status, "id": id, "author": r.get::<_, String>(3)?, "preview": text, "truncated": truncated,
            "channel": r.get::<_, Option<String>>(6)?, "ticket_id": r.get::<_, Option<i64>>(7)?, "created_at": r.get::<_, String>(5)?,
            "archived": r.get::<_, bool>(8)?,
            "files": attachments::list(ctx, &kind, id)?,
        }))
    })
}

/// Keep the first match visible even when a few long words use up the byte budget.
pub(super) fn excerpt(snippet: &str, full: &str) -> (String, bool) {
    const MAX: usize = 220;
    let start = if snippet.len() > MAX {
        snippet.floor_char_boundary(snippet.find('\u{1e}').unwrap_or_default().saturating_sub(65))
    } else {
        0
    };
    let end = snippet.floor_char_boundary((start + MAX).min(snippet.len()));
    let mut text = snippet[start..end].replace(['\u{1e}', '\u{1f}'], "");
    if start > 0 { text.insert_str(0, "… "); }
    if end < snippet.len() { text.push_str(" …"); }
    let truncated = text != full;
    (text, truncated)
}

pub fn all(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    search(ctx, args, &args.list("type").unwrap_or(vec!["message", "ticket", "comment"]))
}

pub fn in_messages(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    search(ctx, args, &["message"])
}

pub fn in_tickets(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    search(ctx, args, &["ticket", "comment"])
}

pub(super) const ERASED: &str = "[redacted by an administrator]";

/// Erase an item's text everywhere it was copied: the item, the search indexes, every
/// inbox and the stored retry results. The one exception to permanent snapshots.
pub fn redact(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let (kind, id) = (args.str("kind"), args.id());
    if kind == "file" {
        return attachments::redact(ctx, id);
    }
    if kind == "notice" {
        return notices::redact(ctx, id);
    }
    if kind == "feedback" {
        return feedback::redact(ctx, id);
    }
    if kind == "direct" {
        return direct::redact(ctx, id);
    }
    let sql = match kind {
        "message" => "UPDATE messages SET body = CASE WHEN deleted_at IS NULL THEN ?1 ELSE '' END, redacted_at = coalesce(redacted_at, ?2) WHERE id = ?3",
        "ticket" => "UPDATE tickets SET title = ?1, description = '', redacted_at = coalesce(redacted_at, ?2), updated_at = ?2 WHERE id = ?3",
        _ => "UPDATE comments SET body = ?1, correction = 0, redacted_at = coalesce(redacted_at, ?2) WHERE id = ?3",
    };
    if ctx.tx.execute(sql, params![ERASED, ctx.now, id])? == 0 {
        return Err(not_found(format!("The {kind} {id}")));
    }
    let files_redacted = attachments::redact_post(ctx, kind, id)?;
    reactions::erase(ctx, kind, id)?;
    if kind == "ticket" {
        ctx.tx.execute("DELETE FROM ticket_tags WHERE ticket_id = ?1", [id])?;
        ctx.tx.execute("DELETE FROM ticket_work WHERE ticket_id = ?1", [id])?;
        ctx.tx.execute("DELETE FROM ticket_prs WHERE ticket_id = ?1", [id])?;
    }
    ctx.index(kind, id, ctx.me.id, &ctx.now, "")?;

    let copies = erase_notifications(ctx, kind, id)?;
    erase_copies(ctx.tx, kind, id, &ctx.now)?;

    match kind {
        "message" => ctx.emit(json!({ "type": "message", "id": id, "channel_id": messages::load(ctx, id)?["channel_id"] })),
        "ticket" => boards::record(ctx, id, "redacted", json!({ "kind": "ticket" }))?,
        _ => {
            let ticket: i64 = ctx.tx.query_row("SELECT ticket_id FROM comments WHERE id = ?1", [id], |r| r.get(0))?;
            boards::record(ctx, ticket, "redacted", json!({ "kind": "comment", "id": id }))?;
        }
    }
    ctx.emit(json!({ "type": "redacted" }));
    ctx.scrub = true;
    // The caller fills in `erased_from_disk` once this is committed.
    Ok(json!({ "kind": kind, "id": id, "notifications_redacted": copies, "files_redacted": files_redacted, "erased_from_disk": false }))
}

/// Erase an item's text in every inbox. Returns how many copies there were.
pub(super) fn erase_notifications(ctx: &Ctx, kind: &str, id: i64) -> Res<usize> {
    // A subscription catch-up notice contains a list command and no copied text.
    let copies: Vec<i64> = ctx
        .tx
        .prepare("UPDATE notifications SET content = ?1 WHERE source_kind = ?2 AND source_id = ?3
                  AND json_extract(source, '$.subscription_overflow') IS NULL RETURNING id")?
        .query_map(params![ERASED, kind, id], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    for copy in &copies {
        ctx.tx.execute("DELETE FROM notifications_fts WHERE rowid = ?1", [copy])?;
    }
    Ok(copies.len())
}

/// Erase an item's text from the results kept for retries and from ticket history, as far
/// as they were written by `until`.
pub(super) fn erase_copies(tx: &Connection, kind: &str, id: i64, until: &str) -> Res<()> {
    let stored: Vec<(i64, String, String, String)> = tx
        .prepare("SELECT user_id, op, key, result FROM idempotency WHERE created_at <= ?1")?
        .query_map([until], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect::<Result<_, _>>()?;
    for (user, op, key, result) in stored {
        let mut result: Value = serde_json::from_str(&result).map_err(internal)?;
        if erase_result(&mut result, &op, kind, id) {
            tx.execute("UPDATE idempotency SET result = ?1 WHERE user_id = ?2 AND op = ?3 AND key = ?4", params![result.to_string(), user, op, key])?;
        }
    }
    if kind == "ticket" {
        tx.execute(
            "UPDATE ticket_events SET data = json_set(data, '$.reason', ?1)
             WHERE ticket_id = ?2 AND type IN ('force_released', 'assignees_changed') AND json_extract(data, '$.reason') IS NOT NULL AND created_at <= ?3",
            params![ERASED, id, until],
        )?;
        tx.execute(
            "UPDATE ticket_events SET data = '{\"added\":[],\"removed\":[]}'
             WHERE ticket_id = ?1 AND type IN ('tagged', 'prs_changed') AND created_at <= ?2",
            params![id, until],
        )?;
        tx.execute(
            "UPDATE ticket_events SET data = '{\"branch\":null}'
             WHERE ticket_id = ?1 AND type = 'work_set' AND created_at <= ?2",
            params![id, until],
        )?;
        tx.execute(
            "UPDATE ticket_events SET data = '{}' WHERE ticket_id = ?1 AND type = 'work_cleared' AND created_at <= ?2",
            params![id, until],
        )?;
    }
    Ok(())
}

/// A stored result holds text of the item if it is that item, a message quoting it, or a
/// notification about it.
fn erase_result(result: &mut Value, op: &str, kind: &str, id: i64) -> bool {
    let holds = match op {
        "ticket.comment" => "comment",
        "admin.release" => "ticket",
        _ => op.split('.').next().unwrap_or_default(),
    };
    if holds == "inbox" {
        if result["source"]["kind"] != kind || result["source"]["id"] != id || result["source"]["subscription_overflow"] == true {
            return false;
        }
        result["content"] = ERASED.into();
        return true;
    }
    if kind == "notice" && holds == "channel" && result["notice"]["id"] == id {
        result["notice"] = Value::Null;
        return true;
    }
    if holds != kind {
        return false;
    }
    if result["id"] == id {
        let Some(fields) = result.as_object_mut() else { return false };
        for (name, erased) in [("title", json!(ERASED)), ("description", json!("")), ("body", json!(ERASED)), ("unresolved_mentions", json!([])),
            ("undeliverable_mentions", json!([])), ("tags", json!([])),
            ("repo", Value::Null), ("branch", Value::Null), ("pr", Value::Null), ("prs", json!([])), ("reactions", json!([])), ("emoji", json!(""))] {
            if let Some(value) = fields.get_mut(name) {
                *value = erased;
            }
        }
        return true;
    }
    if result["reply_to"]["id"] == id {
        result["reply_to"]["body"] = ERASED.into();
        return true;
    }
    false
}

/// Version 1 left copies behind when it redacted. Erase those, but nothing written since.
pub fn erase_leftovers(tx: &Connection) -> Res<()> {
    for (kind, table) in [("message", "messages"), ("ticket", "tickets"), ("comment", "comments")] {
        let redacted: Vec<(i64, String)> = tx
            .prepare(&format!("SELECT id, redacted_at FROM {table} WHERE redacted_at IS NOT NULL"))?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?;
        for (id, at) in redacted {
            erase_copies(tx, kind, id, &at)?;
        }
    }
    Ok(())
}
