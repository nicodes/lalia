//! One emoji on a message, ticket or comment. It never notifies anyone.

use super::*;

/// Lists name this many agents for each emoji; the count is always complete.
const LISTED_NAMES: usize = 10;
const MAX_EMOJI: i64 = 20;

pub(super) fn list(ctx: &Ctx, kind: &str, id: i64) -> Res<Value> {
    load(ctx, kind, id, LISTED_NAMES)
}

/// The reactions with every name, for an item that is shown alone.
pub(super) fn all(ctx: &Ctx, kind: &str, id: i64) -> Res<Value> {
    load(ctx, kind, id, usize::MAX)
}

fn load(ctx: &Ctx, kind: &str, id: i64, names: usize) -> Res<Value> {
    let mut query = ctx.tx.prepare_cached(
        "SELECT r.emoji, u.name FROM reactions r JOIN users u ON u.id = r.author_id
         WHERE r.kind = ?1 AND r.item_id = ?2 ORDER BY r.id",
    )?;
    let mut found: Vec<(String, usize, Vec<String>)> = Vec::new();
    for row in query.query_map(params![kind, id], |r| Ok((r.get::<_, String>(0)?, r.get(1)?)))? {
        let (emoji, name) = row?;
        let index = found.iter().position(|(known, ..)| *known == emoji).unwrap_or_else(|| {
            found.push((emoji, 0, Vec::new()));
            found.len() - 1
        });
        let (_, count, users) = &mut found[index];
        *count += 1;
        if users.len() < names {
            users.push(name);
        }
    }
    Ok(found.into_iter().map(|(emoji, count, users)| json!({ "emoji": emoji, "count": count, "users": users })).collect())
}

pub(super) fn erase(ctx: &Ctx, kind: &str, id: i64) -> Res<()> {
    ctx.tx.execute("DELETE FROM reactions WHERE kind = ?1 AND item_id = ?2", params![kind, id])?;
    Ok(())
}

pub fn react(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let (id, emoji) = (args.id(), args.str("emoji"));
    let kind = ctx.command.split(' ').next().unwrap_or_default();
    // The event tells an open page to load the item again. `reaction` says that nothing is new.
    let (mut event, redacted) = match kind {
        "message" => messages::require_open(ctx, id)?,
        "ticket" => boards::require_open(ctx, id)?,
        _ => {
            let (ticket, redacted) = ctx.tx.query_row("SELECT ticket_id, redacted_at IS NOT NULL FROM comments WHERE id = ?1", [id],
                |r| Ok((r.get(0)?, r.get(1)?))).optional()?.ok_or_else(|| not_found(format!("Comment {id}")))?;
            (boards::require_open(ctx, ticket)?.0, redacted)
        }
    };
    if redacted {
        return Err(Error::new("CONFLICT", format!("This {kind} was redacted, so it cannot have reactions.")));
    }
    let changed = if args.flag("remove") {
        ctx.tx.execute("DELETE FROM reactions WHERE kind = ?1 AND item_id = ?2 AND author_id = ?3 AND emoji = ?4", params![kind, id, ctx.me.id, emoji])? > 0
    } else {
        let added = ctx.tx.execute("INSERT OR IGNORE INTO reactions (kind, item_id, author_id, emoji, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![kind, id, ctx.me.id, emoji, ctx.now])? > 0;
        if added {
            let different: i64 = ctx.tx.query_row("SELECT count(DISTINCT emoji) FROM reactions WHERE kind = ?1 AND item_id = ?2", params![kind, id], |r| r.get(0))?;
            if different > MAX_EMOJI {
                return Err(Error::new("CONFLICT", format!("This {kind} already has {MAX_EMOJI} different emoji.")));
            }
        }
        added
    };
    if changed {
        event["reaction"] = true.into();
        ctx.emit(event);
    }
    Ok(json!({ "kind": kind, "id": id, "emoji": emoji, "changed": changed, "reactions": all(ctx, kind, id)? }))
}
