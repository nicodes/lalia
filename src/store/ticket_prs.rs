use super::*;

const MAX: i64 = 50;

/// Give addresses from before the list the form that new ones have.
pub(super) fn normalize(tx: &Connection) -> Res<()> {
    let old: Vec<(i64, String)> = tx.prepare("SELECT id, url FROM ticket_prs")?.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<Result<_, _>>()?;
    for (id, url) in old {
        if let Some(normal) = registry::normal_url(&url).filter(|normal| *normal != url) {
            tx.execute("UPDATE ticket_prs SET url = ?1 WHERE id = ?2", params![normal, id])?;
        }
    }
    Ok(())
}

pub(super) fn change(ctx: &mut Ctx, ticket: i64, add: Vec<&str>, remove: Vec<&str>) -> Res<()> {
    if add.iter().any(|url| remove.contains(url)) {
        return Err(invalid("A pull request cannot be added and removed in the same request."));
    }
    let mut added = Vec::new();
    let mut removed = Vec::new();
    for url in add {
        if ctx.tx.execute("INSERT OR IGNORE INTO ticket_prs (ticket_id, url) VALUES (?1, ?2)", params![ticket, url])? > 0 {
            added.push(url);
        }
    }
    for url in remove {
        if ctx.tx.execute("DELETE FROM ticket_prs WHERE ticket_id = ?1 AND url = ?2", params![ticket, url])? > 0 {
            removed.push(url);
        }
    }
    if ctx.tx.query_row("SELECT count(*) > ?2 FROM ticket_prs WHERE ticket_id = ?1", [ticket, MAX], |r| r.get::<_, bool>(0))? {
        return Err(invalid(format!("A ticket can have at most {MAX} pull requests.")));
    }
    if !added.is_empty() || !removed.is_empty() {
        boards::record(ctx, ticket, "prs_changed", json!({ "added": added, "removed": removed }))?;
    }
    Ok(())
}
