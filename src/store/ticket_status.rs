use super::*;

pub(super) fn name(closed: bool) -> &'static str {
    if closed { "closed" } else { "open" }
}

/// A predicate on a joined ticket, if the caller requested a status filter.
pub(super) fn filter(args: &Args) -> Option<&'static str> {
    match (args.opt("status"), args.opt_bool("finished")) {
        (Some("all"), _) => None,
        (Some("closed"), _) | (_, Some(true)) => Some("t.closed_at IS NOT NULL"),
        (Some("open"), _) | (_, Some(false)) => Some("t.closed_at IS NULL"),
        _ => None,
    }
}

/// Every board needs a visible column, including a board with only legacy destinations.
pub(super) fn ensure_workflow(conn: &Connection, board: i64) -> Res<i64> {
    let mut query = conn.prepare_cached(
        "SELECT id, name, position, finished FROM columns WHERE board_id = ?1 ORDER BY position, id")?;
    let mut columns = query.query([board])?;
    let mut names = std::collections::HashSet::new();
    let mut position = 0;
    while let Some(row) = columns.next()? {
        if !row.get::<_, bool>(3)? {
            return Ok(row.get(0)?);
        }
        names.insert(row.get::<_, String>(1)?.to_ascii_lowercase());
        position = position.max(row.get::<_, i64>(2)? + 1);
    }
    let name = if names.contains("workflow") {
        (2..).map(|i| format!("Workflow {i}"))
            .find(|name| !names.contains(&name.to_ascii_lowercase())).expect("there are finitely many columns")
    } else {
        "Workflow".into()
    };
    conn.execute("INSERT INTO columns (board_id, name, position, description) VALUES (?1, ?2, ?3, '')",
        params![board, name, position])?;
    Ok(conn.last_insert_rowid())
}

struct Column {
    id: i64,
    name: String,
    finished: bool,
}

fn endpoint<'a>(columns: &'a [Column], data: &Value, id: &str, label: &str) -> Option<&'a Column> {
    if let Some(id) = data[id].as_i64() {
        columns.iter().find(|column| column.id == id)
    } else {
        let name = data[label].as_str()?;
        columns.iter().find(|column| column.name.eq_ignore_ascii_case(name))
    }
}

fn backfill_board(tx: &Transaction, board: i64) -> Res<()> {
    let columns: Vec<Column> = tx.prepare_cached("SELECT id, name, finished FROM columns WHERE board_id = ?1 ORDER BY position, id")?
        .query_map([board], |r| Ok(Column { id: r.get(0)?, name: r.get(1)?, finished: r.get(2)? }))?
        .collect::<Result<_, _>>()?;
    let fallback = match columns.iter().find(|column| !column.finished) {
        Some(column) => column.id,
        None => ensure_workflow(tx, board)?,
    };
    let tickets: Vec<(i64, i64, bool, String)> = tx.prepare_cached(
        "SELECT t.id, t.column_id, t.archived_at IS NOT NULL, t.updated_at
         FROM tickets t JOIN columns c ON c.id = t.column_id WHERE t.board_id = ?1 AND c.finished
         ORDER BY c.position, c.id, t.position, t.id")?
        .query_map([board], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))?
        .collect::<Result<_, _>>()?;
    let mut history = tx.prepare_cached("SELECT type, data, created_at FROM ticket_events
        WHERE ticket_id = ?1 AND type IN ('created', 'moved') ORDER BY id")?;
    for (ticket_id, previous, archived, updated) in tickets {
        let mut workflow = fallback;
        let mut last_column = None;
        let mut closed_at = None;
        let mut events = history.query([ticket_id])?;
        while let Some(event) = events.next()? {
            let kind: String = event.get(0)?;
            let data: Value = serde_json::from_str(&event.get::<_, String>(1)?).map_err(internal)?;
            let at: String = event.get(2)?;
            let destination = if kind == "created" {
                endpoint(&columns, &data, "column_id", "column")
            } else {
                let from = endpoint(&columns, &data, "from_column_id", "from");
                if let Some(column) = from.filter(|column| !column.finished) {
                    workflow = column.id;
                }
                if !from.is_some_and(|column| column.finished) {
                    closed_at = None;
                }
                endpoint(&columns, &data, "to_column_id", "to")
            };
            last_column = destination.map(|column| column.id);
            match destination {
                Some(column) if column.finished => { closed_at.get_or_insert(at); }
                Some(column) => {
                    workflow = column.id;
                    closed_at = None;
                }
                None => closed_at = None,
            }
        }
        // If the recorded terminal column differs from the stored column, the history
        // cannot establish when the ticket entered its current run of closed columns.
        let closed_at = closed_at.filter(|_| last_column == Some(previous)).unwrap_or(updated);
        tx.execute("INSERT INTO legacy_ticket_status VALUES (?1, ?2, ?3, ?4)",
            params![ticket_id, previous, workflow, closed_at])?;
        tx.execute("UPDATE tickets SET column_id = ?1, closed_at = ?2, position = (
            SELECT coalesce(max(position) + 1, 0) FROM tickets WHERE column_id = ?1 AND (archived_at IS NOT NULL) = ?3
        ) WHERE id = ?4", params![workflow, closed_at, archived, ticket_id])?;
    }
    Ok(())
}

pub(super) fn migrate(tx: &Transaction) -> Res<()> {
    tx.execute_batch(include_str!("migrations/0031_ticket_status.sql"))?;
    let boards: Vec<i64> = tx.prepare("SELECT DISTINCT board_id FROM legacy_finished_columns")?
        .query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?;
    for board in boards {
        backfill_board(tx, board)?;
    }
    Ok(())
}
