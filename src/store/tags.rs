use super::*;

/// Apply the actual changes and record them together with the new tag set.
pub fn change(ctx: &mut Ctx, ticket: i64, current: &[Value], add: Vec<&str>, remove: Vec<&str>) -> Res<()> {
    if add.iter().any(|tag| remove.contains(tag)) {
        return Err(invalid("A tag cannot be added and removed in the same request."));
    }
    let added: Vec<_> = add.into_iter().filter(|tag| !current.iter().any(|value| value == *tag)).collect();
    let removed: Vec<_> = remove.into_iter().filter(|tag| current.iter().any(|value| value == *tag)).collect();
    if current.len() + added.len() - removed.len() > 20 {
        return Err(invalid("A ticket can have at most 20 tags."));
    }
    if added.is_empty() && removed.is_empty() {
        return Ok(());
    }
    let mut delete = ctx.tx.prepare_cached("DELETE FROM ticket_tags WHERE ticket_id = ?1 AND tag = ?2")?;
    for tag in &removed {
        delete.execute(params![ticket, tag])?;
    }
    let mut insert = ctx.tx.prepare_cached("INSERT INTO ticket_tags (ticket_id, tag) VALUES (?1, ?2)")?;
    for tag in &added {
        insert.execute(params![ticket, tag])?;
    }
    let mut to: Vec<_> = current.iter().filter_map(Value::as_str).filter(|tag| !removed.contains(tag)).collect();
    to.extend(added.iter().copied());
    to.sort_unstable();
    boards::record(ctx, ticket, "tagged", json!({ "added": added, "removed": removed, "from": current, "to": to }))
}

pub fn list(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let scope = match args.opt("board") {
        // Resolve to an integer ID before inserting it into the grouping query.
        Some(board) => format!("AND t.board_id = {}", ctx.container("boards", board)?),
        None => String::new(),
    };
    let status = ticket_status::filter(args).unwrap_or("1");
    let select = format!("SELECT tag, ticket_count FROM (
        SELECT tag, count(*) AS ticket_count FROM ticket_tags tt JOIN tickets t ON t.id = tt.ticket_id JOIN boards b ON b.id = t.board_id
        WHERE t.archived_at IS NULL AND b.archived_at IS NULL AND {status} {scope} GROUP BY tag)");
    ctx.page_by::<String>(args, &select, "tag", Filter::default(), false, |_, r| {
        Ok(json!({ "tag": r.get::<_, String>(0)?, "ticket_count": r.get::<_, i64>(1)? }))
    })
}
