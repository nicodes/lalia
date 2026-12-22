use super::*;

const HIT: &str = "SELECT d.id, d.kind, d.item_id, u.name, f.content, d.created_at,
    (SELECT c.name FROM messages m JOIN channels c ON c.id = m.channel_id WHERE d.kind = 'message' AND m.id = d.item_id),
    CASE d.kind WHEN 'ticket' THEN d.item_id WHEN 'comment' THEN (SELECT ticket_id FROM comments WHERE id = d.item_id) END
    FROM documents d JOIN documents_fts f ON f.rowid = d.id JOIN users u ON u.id = d.author_id";

fn search(ctx: &mut Ctx, args: &Args, kinds: &[&str]) -> Res<Value> {
    let mut filter = Filter::default();
    filter.and("d.id IN (SELECT rowid FROM documents_fts WHERE documents_fts MATCH ?)", words(args.str("query"))?);
    // The kinds are checked against a fixed list, so they are safe to splice in.
    filter.raw(format!("d.kind IN ('{}')", kinds.join("','")));
    if let Some(from) = args.opt("from") {
        filter.and("d.author_id = ?", ctx.user_id(from)?);
    }
    filter.range(args, "d.item_id", "d.created_at");
    let full = args.flag("full");
    ctx.page(args, HIT, "d.id", filter, true, |_, r| {
        let (text, truncated) = preview(&r.get::<_, String>(4)?, full);
        Ok(json!({
            "kind": r.get::<_, String>(1)?, "id": r.get::<_, i64>(2)?, "author": r.get::<_, String>(3)?, "preview": text, "truncated": truncated,
            "channel": r.get::<_, Option<String>>(6)?, "ticket_id": r.get::<_, Option<i64>>(7)?, "created_at": r.get::<_, String>(5)?,
        }))
    })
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

const ERASED: &str = "[redacted by an administrator]";

/// Erase an item's text everywhere it was copied: the item, the search indexes, every
/// inbox and the stored retry results. The one exception to permanent snapshots.
pub fn redact(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let (kind, id) = (args.str("kind"), args.id());
    let sql = match kind {
        "message" => "UPDATE messages SET body = CASE WHEN deleted_at IS NULL THEN ?1 ELSE '' END, redacted_at = ?2 WHERE id = ?3",
        "ticket" => "UPDATE tickets SET title = ?1, description = '', redacted_at = ?2, updated_at = ?2 WHERE id = ?3",
        _ => "UPDATE comments SET body = ?1, redacted_at = ?2 WHERE id = ?3",
    };
    if ctx.tx.execute(sql, params![ERASED, ctx.now, id])? == 0 {
        return Err(not_found(format!("The {kind} {id}")));
    }
    ctx.index(kind, id, ctx.me.id, &ctx.now, "")?;

    let copies: Vec<i64> = ctx
        .tx
        .prepare("UPDATE notifications SET content = ?1 WHERE source_kind = ?2 AND source_id = ?3 RETURNING id")?
        .query_map(params![ERASED, kind, id], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    for copy in &copies {
        ctx.tx.execute("DELETE FROM notifications_fts WHERE rowid = ?1", [copy])?;
    }

    // Stored results are whole items, and a reply's result also quotes its original.
    let scope = match kind {
        "message" => "op LIKE 'message.%' AND (json_extract(result, '$.id') = ?1 OR json_extract(result, '$.reply_to.id') = ?1)",
        "ticket" => "(op LIKE 'ticket.%' OR op = 'admin.release') AND op <> 'ticket.comment' AND json_extract(result, '$.id') = ?1",
        _ => "op = 'ticket.comment' AND json_extract(result, '$.id') = ?1",
    };
    let stored: Vec<(i64, String, String, String)> = ctx
        .tx
        .prepare(&format!("SELECT user_id, op, key, result FROM idempotency WHERE {scope}"))?
        .query_map([id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect::<Result<_, _>>()?;
    for (user, op, key, result) in stored {
        let mut result: Value = serde_json::from_str(&result).map_err(internal)?;
        if result["id"] == id {
            for field in ["title", "description", "body"] {
                if result.get(field).is_some() {
                    result[field] = ERASED.into();
                }
            }
        } else {
            result["reply_to"]["body"] = ERASED.into();
        }
        ctx.tx.execute("UPDATE idempotency SET result = ?1 WHERE user_id = ?2 AND op = ?3 AND key = ?4", params![result.to_string(), user, op, key])?;
    }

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
    Ok(json!({ "kind": kind, "id": id, "notifications_redacted": copies.len() }))
}
