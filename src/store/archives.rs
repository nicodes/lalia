use super::*;

pub fn readonly(what: &str) -> Error {
    Error::new("CONFLICT", format!("{what} is archived. Restore it first.")).with("archived", true)
}

pub fn state(column: &str, archived: bool) -> String {
    format!("{column} IS {}NULL", if archived { "NOT " } else { "" })
}

pub fn require_active(ctx: &Ctx, table: &str, id: i64, what: &str) -> Res<()> {
    let archived: bool = ctx.tx.query_row(&format!("SELECT archived_at IS NOT NULL FROM {table} WHERE id = ?1"), [id], |r| r.get(0))?;
    if archived {
        return Err(readonly(what));
    }
    Ok(())
}

pub fn reserve_name(ctx: &Ctx, table: &str, name: &str, what: &str) -> Res<()> {
    let reserved: bool = ctx.tx.query_row(&format!("SELECT EXISTS (SELECT 1 FROM {table} WHERE name = ?1 AND archived_at IS NOT NULL)"), [name], |r| r.get(0))?;
    if reserved {
        return Err(Error::new("NAME_TAKEN", format!("{what} `{name}` is archived and still holds this name.")).with("archived", true));
    }
    Ok(())
}

pub fn set_container(ctx: &Ctx, table: &str, id: i64, archived: bool) -> Res<bool> {
    ctx.manage(table, id)?;
    let sql = format!("UPDATE {table} SET archived_at = ?1 WHERE id = ?2 AND {}", state("archived_at", !archived));
    Ok(ctx.tx.execute(&sql, params![archived.then_some(&ctx.now), id])? > 0)
}
