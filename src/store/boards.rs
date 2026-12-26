use super::*;
use super::ticket_people::{self, Role};

// Boards

const BOARD: &str = "SELECT b.id, b.name, b.description, u.name, b.created_at, b.archived_at FROM boards b JOIN users u ON u.id = b.created_by";
const COLUMN: &str = "SELECT id, board_id, name, position, description,
    (SELECT count(*) FROM tickets t WHERE t.column_id = columns.id AND t.archived_at IS NULL AND t.closed_at IS NULL),
    (SELECT count(*) FROM tickets t WHERE t.column_id = columns.id AND t.archived_at IS NOT NULL), finished
    FROM columns";

fn board_json(ctx: &Ctx, r: &Row) -> Res<Value> {
    let id: i64 = r.get(0)?;
    Ok(json!({
        "id": id, "name": r.get::<_, String>(1)?, "description": r.get::<_, String>(2)?, "columns": columns(ctx, id)?,
        "created_by": r.get::<_, String>(3)?, "created_at": r.get::<_, String>(4)?, "archived_at": r.get::<_, Option<String>>(5)?,
    }))
}

fn load_board(ctx: &Ctx, id: i64) -> Res<Value> {
    ctx.tx.query_row(&format!("{BOARD} WHERE b.id = ?1"), [id], |r| Ok(board_json(ctx, r)))?
}

fn column_json(r: &Row) -> rusqlite::Result<Value> {
    Ok(json!({
        "id": r.get::<_, i64>(0)?, "board_id": r.get::<_, i64>(1)?, "name": r.get::<_, String>(2)?,
        "position": r.get::<_, i64>(3)?, "description": r.get::<_, String>(4)?, "ticket_count": r.get::<_, i64>(5)?, "archived_count": r.get::<_, i64>(6)?,
        "finished": r.get::<_, bool>(7)?,
    }))
}

fn columns(ctx: &Ctx, board: i64) -> Res<Vec<Value>> {
    let mut statement = ctx.tx.prepare_cached(&format!("{COLUMN} WHERE board_id = ?1 ORDER BY position, id"))?;
    Ok(statement.query_map([board], column_json)?.collect::<Result<_, _>>()?)
}

fn load_column(ctx: &Ctx, id: i64) -> Res<Value> {
    ctx.tx.query_row(&format!("{COLUMN} WHERE id = ?1"), [id], column_json).optional()?.ok_or_else(|| not_found(format!("Column {id}")))
}

fn board_changed(ctx: &mut Ctx, board: i64) {
    ctx.emit(json!({ "type": "board", "board_id": board }));
}

fn add_column(ctx: &Ctx, board: i64, name: &str, description: &str, finished: bool) -> Res<i64> {
    check_container_name(name, false)?;
    // `board create --columns` supplies a list rather than a single line.
    if name.len() > 80 || name.chars().any(char::is_control) {
        return Err(invalid("Each column name must be one line of at most 80 bytes."));
    }
    let count: i64 = ctx.tx.query_row("SELECT count(*) FROM columns WHERE board_id = ?1", [board], |r| r.get(0))?;
    if count >= 30 {
        return Err(invalid("A board can have at most 30 columns."));
    }
    ctx.tx.execute("INSERT INTO columns (board_id, name, position, description, finished) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![board, name, count, description, finished]).map_err(taken("Column", name))?;
    Ok(ctx.tx.last_insert_rowid())
}

pub fn create(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let name = args.str("name");
    check_container_name(name, false)?;
    archives::reserve_name(ctx, "boards", name, "Board")?;
    ctx.tx
        .execute("INSERT INTO boards (name, description, created_by, created_at) VALUES (?1, ?2, ?3, ?4)", params![name, args.str("description"), ctx.me.id, ctx.now])
        .map_err(taken("Board", name))?;
    let id = ctx.tx.last_insert_rowid();
    let columns = args.list("columns").unwrap_or(vec!["Backlog", "In Progress", "Done"]);
    let finished = args.list("finished_columns").unwrap_or_default();
    for column in &finished {
        if !columns.iter().any(|name| name.eq_ignore_ascii_case(column)) {
            return Err(invalid(format!("No column named `{column}` in this board.")).with("argument", "finished_columns"));
        }
    }
    for column in columns {
        add_column(ctx, id, column, "", finished.iter().any(|name| name.eq_ignore_ascii_case(column)))?;
    }
    ticket_status::ensure_workflow(ctx.tx, id)?;
    board_changed(ctx, id);
    load_board(ctx, id)
}

pub fn list(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let mut filter = Filter::default();
    filter.raw(archives::state("b.archived_at", args.flag("archived")));
    ctx.page(args, BOARD, "b.id", filter, false, board_json)
}

pub fn view(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let id = ctx.container("boards", args.str("board"))?;
    let mut board = load_board(ctx, id)?;
    subscriptions::view(ctx, &mut board, "board", id)?;
    Ok(board)
}

pub fn update(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let id = ctx.container("boards", args.str("board"))?;
    ctx.manage("boards", id)?;
    archives::require_active(ctx, "boards", id, "This board")?;
    if let Some(name) = args.opt("name") {
        check_container_name(name, false)?;
        archives::reserve_name(ctx, "boards", name, "Board")?;
        ctx.tx.execute("UPDATE boards SET name = ?1 WHERE id = ?2", params![name, id]).map_err(taken("Board", name))?;
    }
    if let Some(description) = args.opt("description") {
        ctx.tx.execute("UPDATE boards SET description = ?1 WHERE id = ?2", params![description, id])?;
    }
    board_changed(ctx, id);
    load_board(ctx, id)
}

fn set_archived(ctx: &mut Ctx, args: &Args, archived: bool) -> Res<Value> {
    let board = ctx.container("boards", args.str("board"))?;
    if archives::set_container(ctx, "boards", board, archived)? {
        if archived {
            subscriptions::flush_on_archive(ctx, subscriptions::ArchiveScope::Board(board))?;
        } else {
            release_human_holds(ctx.tx, &ctx.now, Some(board), None)?;
        }
        board_changed(ctx, board);
    }
    load_board(ctx, board)
}

pub fn archive(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    set_archived(ctx, args, true)
}

pub fn restore(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    set_archived(ctx, args, false)
}

pub fn create_column(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let board = ctx.container("boards", args.str("board"))?;
    ctx.manage("boards", board)?;
    archives::require_active(ctx, "boards", board, "This board")?;
    let id = add_column(ctx, board, args.str("name"), args.str("description"), args.flag("finished"))?;
    board_changed(ctx, board);
    load_column(ctx, id)
}

pub fn list_columns(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let board = ctx.container("boards", args.str("board"))?;
    Ok(json!({ "data": columns(ctx, board)?, "next_cursor": null }))
}

/// The column and its board ID, if I may change it.
fn managed_column(ctx: &Ctx, id: i64) -> Res<(i64, Value)> {
    let column = load_column(ctx, id)?;
    let board = column["board_id"].as_i64().unwrap_or_default();
    ctx.manage("boards", board)?;
    archives::require_active(ctx, "boards", board, "This board")?;
    Ok((board, column))
}

pub fn update_column(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let id = args.id();
    let (board, column) = managed_column(ctx, id)?;
    let (name, description, finished) = (args.opt("name"), args.opt("description"), args.opt_bool("finished"));
    if name.is_none() && description.is_none() && finished.is_none() {
        return Err(invalid("Give a `name`, `description`, or `finished` mark."));
    }
    if let Some(name) = name {
        check_container_name(name, false)?;
        ctx.tx.execute("UPDATE columns SET name = ?1 WHERE id = ?2", params![name, id]).map_err(taken("Column", name))?;
    }
    if let Some(description) = description {
        ctx.tx.execute("UPDATE columns SET description = ?1 WHERE id = ?2", params![description, id])?;
    }
    if let Some(finished) = finished {
        let was_finished = column["finished"] == true;
        if was_finished && !finished {
            return Err(Error::new("CONFLICT", "A legacy closure destination cannot become a workflow column."));
        }
        if finished && !was_finished {
            if ctx.tx.prepare_cached("SELECT 1 FROM tickets WHERE column_id = ?1 LIMIT 1")?.exists([id])? {
                return Err(Error::new("CONFLICT", "Move the tickets out of this column before marking it as a legacy closure destination."));
            }
            require_other_workflow_column(ctx, board, id)?;
            ctx.tx.execute("UPDATE columns SET finished = 1 WHERE id = ?1", [id])?;
        }
    }
    board_changed(ctx, board);
    load_column(ctx, id)
}

pub fn move_column(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let id = args.id();
    let (board, _) = managed_column(ctx, id)?;
    place(ctx, "columns", "board_id", board, id, args.opt_int("position"))?;
    board_changed(ctx, board);
    load_column(ctx, id)
}

fn require_other_workflow_column(ctx: &Ctx, board: i64, id: i64) -> Res<()> {
    if !ctx.tx.prepare_cached("SELECT 1 FROM columns WHERE board_id = ?1 AND id <> ?2 AND NOT finished LIMIT 1")?.exists([board, id])? {
        return Err(Error::new("CONFLICT", "A board must keep at least one workflow column."));
    }
    Ok(())
}

pub fn delete_column(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let id = args.id();
    let (board, column) = managed_column(ctx, id)?;
    require_other_workflow_column(ctx, board, id)?;
    let ticket_count: i64 = ctx.tx.query_row("SELECT count(*) FROM tickets WHERE column_id = ?1 AND archived_at IS NULL", [id], |r| r.get(0))?;
    let archived_count = column["archived_count"].as_i64().unwrap_or_default();
    if let Some(reference) = args.opt("move_to") {
        let target = find_column(ctx, board, reference)?;
        if target == id {
            return Err(invalid("Choose a different destination column."));
        }
        let destination = load_column(ctx, target)?;
        if destination["finished"] == true {
            return Err(invalid("Choose a workflow column as the destination."));
        }
        let moved: Vec<(i64, i64, bool)> = ctx.tx.prepare_cached("SELECT id, position, archived_at IS NOT NULL FROM tickets WHERE column_id = ?1 ORDER BY position, id")?
            .query_map([id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<Result<_, _>>()?;
        let mut active: i64 = ctx.tx.query_row("SELECT count(*) FROM tickets WHERE column_id = ?1 AND archived_at IS NULL", [target], |r| r.get(0))?;
        let mut archived = destination["archived_count"].as_i64().unwrap_or_default();
        let mut update = ctx.tx.prepare_cached("UPDATE tickets SET column_id = ?1, position = ?2 WHERE id = ?3")?;
        for (ticket, position, is_archived) in moved {
            let end = if is_archived { &mut archived } else { &mut active };
            update.execute([target, *end, ticket])?;
            record(ctx, ticket, "moved", json!({ "from": column["name"], "to": destination["name"], "from_column_id": id, "to_column_id": target,
                "from_position": position, "to_position": *end }))?;
            *end += 1;
        }
    } else if ticket_count + archived_count > 0 {
        return Err(Error::new("CONFLICT", "Choose where to move the column's tickets before removing it.")
            .with("ticket_count", ticket_count).with("archived_count", archived_count));
    }
    ctx.tx.execute("DELETE FROM columns WHERE id = ?1", [id])?;
    ctx.tx.execute("UPDATE columns SET position = position - 1 WHERE board_id = ?1 AND position > ?2", params![board, column["position"].as_i64()])?;
    board_changed(ctx, board);
    load_board(ctx, board)
}

/// Put `id` at `position` among its siblings and renumber them from 0.
fn place(ctx: &Ctx, table: &str, parent: &str, parent_id: i64, id: i64, position: Option<i64>) -> Res<()> {
    let active = if table == "tickets" { " AND archived_at IS NULL" } else { "" };
    let mut order: Vec<i64> = ctx
        .tx
        .prepare_cached(&format!("SELECT id FROM {table} WHERE {parent} = ?1 AND id <> ?2{active} ORDER BY position, id"))?
        .query_map([parent_id, id], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    let index = position.map_or(order.len(), |p| (p.max(0) as usize).min(order.len()));
    order.insert(index, id);
    let mut update = ctx.tx.prepare_cached(&format!("UPDATE {table} SET position = ?1 WHERE id = ?2 AND position <> ?1"))?;
    for (i, id) in order.iter().enumerate() {
        update.execute([i as i64, *id])?;
    }
    Ok(())
}

// Tickets

const TICKET: &str = "SELECT t.id, b.name, t.board_id, c.name, t.column_id, t.position, t.title, t.description,
    (SELECT json_group_array(pu.name ORDER BY p.id) FROM ticket_people p JOIN users pu ON pu.id = p.user_id WHERE p.ticket_id = t.id AND p.role = 'assignee'),
    u.name, (SELECT count(*) FROM comments k WHERE k.ticket_id = t.id), t.created_at, t.updated_at, t.redacted_at,
    (SELECT json_group_array(p.user_id ORDER BY p.id) FROM ticket_people p WHERE p.ticket_id = t.id AND p.role = 'assignee'), t.author_id,
    (SELECT json_group_array(tag ORDER BY tag) FROM ticket_tags WHERE ticket_id = t.id), t.archived_at, b.archived_at, t.closed_at,
    (SELECT json_group_array(pu.name ORDER BY p.id) FROM ticket_people p JOIN users pu ON pu.id = p.user_id WHERE p.ticket_id = t.id AND p.role = 'reviewer'),
    (SELECT json_group_array(url ORDER BY id) FROM ticket_prs WHERE ticket_id = t.id)
    FROM tickets t JOIN boards b ON b.id = t.board_id JOIN columns c ON c.id = t.column_id
    JOIN users u ON u.id = t.author_id";

fn ticket_json(ctx: &Ctx, r: &Row, full: bool) -> Res<Value> {
    let id: i64 = r.get(0)?;
    let (description, truncated) = preview(&r.get::<_, String>(7)?, full);
    let closed_at: Option<String> = r.get(19)?;
    let mut ticket = json!({
        "id": id, "board": r.get::<_, String>(1)?, "board_id": r.get::<_, i64>(2)?, "column": r.get::<_, String>(3)?,
        "column_id": r.get::<_, i64>(4)?, "position": r.get::<_, i64>(5)?, "title": r.get::<_, String>(6)?, "description": description, "truncated": truncated,
        "assignees": serde_json::from_str::<Value>(&r.get::<_, String>(8)?).map_err(internal)?,
        "reviewers": serde_json::from_str::<Value>(&r.get::<_, String>(20)?).map_err(internal)?,
        "prs": serde_json::from_str::<Value>(&r.get::<_, String>(21)?).map_err(internal)?,
        "created_by": r.get::<_, String>(9)?, "comment_count": r.get::<_, i64>(10)?,
        "created_at": r.get::<_, String>(11)?, "updated_at": r.get::<_, String>(12)?, "redacted_at": r.get::<_, Option<String>>(13)?,
        "tags": serde_json::from_str::<Value>(&r.get::<_, String>(16)?).map_err(internal)?,
        "archived_at": r.get::<_, Option<String>>(17)?, "board_archived_at": r.get::<_, Option<String>>(18)?,
        "status": ticket_status::name(closed_at.is_some()), "closed_at": closed_at, "finished": closed_at.is_some(),
        "files": attachments::list(ctx, "ticket", id)?, "reactions": reactions::list(ctx, "ticket", id)?,
    });
    if let Some(command) = read_corrections(ctx, id)? {
        ticket["read_corrections"] = command.into();
    }
    Ok(ticket)
}

/// The command that shows the corrections of a ticket, if it has any.
pub(super) fn read_corrections(ctx: &Ctx, ticket: i64) -> Res<Option<String>> {
    let any = ctx.tx.prepare_cached("SELECT 1 FROM comments WHERE ticket_id = ?1 AND correction")?.exists([ticket])?;
    Ok(any.then(|| format!("lalia ticket view {ticket}")))
}

struct Ticket {
    id: i64,
    json: Value,
    board: i64,
    column: i64,
    assignees: Vec<i64>,
    author: i64,
}

impl Ticket {
    fn archived(&self) -> bool {
        !self.json["archived_at"].is_null()
    }

    fn require_active_board(&self) -> Res<()> {
        if !self.json["board_archived_at"].is_null() {
            return Err(archives::readonly("This ticket's board"));
        }
        Ok(())
    }

    fn require_active(&self) -> Res<()> {
        self.require_active_board()?;
        if self.archived() {
            return Err(archives::readonly("This ticket"));
        }
        Ok(())
    }

    fn text(&self, field: &str) -> &str {
        self.json[field].as_str().unwrap_or_default()
    }
    fn source(&self) -> Value {
        json!({ "kind": "ticket", "id": self.id, "board": self.json["board"] })
    }
    /// What a notification about the ticket keeps.
    fn snapshot(&self) -> String {
        match self.text("description") {
            "" => self.text("title").into(),
            description => format!("{}\n\n{description}", self.text("title")),
        }
    }
}

fn load(ctx: &Ctx, id: i64) -> Res<Ticket> {
    ctx.tx
        .query_row(&format!("{TICKET} WHERE t.id = ?1"), [id], |r| {
            Ok(ticket_json(ctx, r, true).and_then(|json| Ok(Ticket {
                id, json, board: r.get(2)?, column: r.get(4)?,
                assignees: serde_json::from_str(&r.get::<_, String>(14)?).map_err(internal)?, author: r.get(15)?,
            })))
        })
        .optional()?
        .ok_or_else(|| not_found(format!("Ticket {id}")))?
}

/// Check that the ticket is not archived. Return the event for a change to it or its
/// comments, and whether its own text was redacted.
pub(super) fn require_open(ctx: &Ctx, id: i64) -> Res<(Value, bool)> {
    let ticket = load(ctx, id)?;
    ticket.require_active()?;
    Ok((json!({ "type": "ticket", "id": id, "board_id": ticket.board }), !ticket.json["redacted_at"].is_null()))
}

/// Add to a ticket's history and tell everyone watching.
pub fn record(ctx: &mut Ctx, ticket: i64, kind: &str, data: Value) -> Res<()> {
    ctx.tx.execute(
        "INSERT INTO ticket_events (ticket_id, actor_id, type, data, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![ticket, ctx.me.id, kind, data.to_string(), ctx.now],
    )?;
    subscriptions::queue(ctx, ticket, kind, ctx.tx.last_insert_rowid())?;
    touched(ctx, ticket)
}

fn touched(ctx: &mut Ctx, ticket: i64) -> Res<()> {
    let board: i64 = ctx.tx.query_row("UPDATE tickets SET updated_at = ?1 WHERE id = ?2 RETURNING board_id", params![ctx.now, ticket], |r| r.get(0))?;
    ctx.emit(json!({ "type": "ticket", "id": ticket, "board_id": board }));
    Ok(())
}

pub(super) fn find_column(ctx: &Ctx, board: i64, reference: &str) -> Res<i64> {
    let by = if reference.bytes().all(|b| b.is_ascii_digit()) { "id" } else { "name" };
    ctx.tx
        .query_row(&format!("SELECT id FROM columns WHERE board_id = ?1 AND {by} = ?2"), params![board, reference], |r| r.get(0))
        .optional()?
        .ok_or_else(|| {
            let names: Vec<Value> = columns(ctx, board).unwrap_or_default().iter().map(|c| c["name"].clone()).collect();
            not_found(format!("Column `{reference}`")).with("columns", names)
        })
}

pub fn create_ticket(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    if ctx.me.human && let Some(argument) = args.0.keys()
        .find(|name| !matches!(name.as_str(), "board" | "title" | "description"))
    {
        return Err(Error::new("FORBIDDEN", format!("Only agents can set `{argument}` when creating a ticket."))
            .with("argument", argument.as_str()));
    }
    let board = ctx.container("boards", args.str("board"))?;
    archives::require_active(ctx, "boards", board, "This board")?;
    ctx.throttle("tickets")?;
    let requested = args.opt("column").map(|column| find_column(ctx, board, column)).transpose()?;
    let legacy = match requested {
        Some(column) => is_legacy_destination(ctx, column)?,
        None => false,
    };
    let column = match requested {
        Some(column) if !legacy => column,
        _ => ctx.tx.query_row("SELECT id FROM columns WHERE board_id = ?1 AND NOT finished ORDER BY position, id LIMIT 1", [board], |r| r.get(0))?,
    };
    let assignees = resolve_agents(ctx, args.list("assignee").unwrap_or_default())?;
    let reviewers = resolve_agents(ctx, args.list("reviewer").unwrap_or_default())?;
    ctx.tx.execute(
        "INSERT INTO tickets (board_id, column_id, position, title, description, author_id, created_at, updated_at) VALUES (?1, ?2, 0, ?3, ?4, ?5, ?6, ?6)",
        params![board, column, args.str("title"), args.str("description"), ctx.me.id, ctx.now],
    )?;
    let id = ctx.tx.last_insert_rowid();
    ctx.attach("ticket", id)?;
    let assignees = ticket_people::add(ctx, id, Role::Assignee, assignees)?;
    let reviewers = ticket_people::add(ctx, id, Role::Reviewer, reviewers)?;
    place(ctx, "tickets", "column_id", column, id, None)?;
    let created = load(ctx, id)?.json;
    record(ctx, id, "created", json!({ "column": created["column"], "column_id": column,
        "assignees": created["assignees"], "reviewers": created["reviewers"] }))?;
    if legacy {
        set_status(ctx, &load(ctx, id)?, true)?;
    }
    tags::change(ctx, id, &[], args.list("tags").unwrap_or_default(), vec![])?;
    ticket_prs::change(ctx, id, args.list("pr").unwrap_or_default(), vec![])?;
    let recipients = assignees.into_iter().map(|u| (u, Role::Assignee.reason()))
        .chain(reviewers.into_iter().map(|u| (u, Role::Reviewer.reason()))).collect();
    describe(ctx, id, recipients)
}

/// The text of a new ticket for those who subscribed to its board.
pub(super) fn announcement(ctx: &Ctx, id: i64) -> Res<String> {
    Ok(load(ctx, id)?.snapshot())
}

/// Index a ticket's text and notify anyone it newly mentions, along with `to`.
fn describe(ctx: &mut Ctx, id: i64, mut to: Vec<(i64, &'static str)>) -> Res<Value> {
    let ticket = load(ctx, id)?;
    let text = ticket.snapshot();
    ctx.index("ticket", id, ticket.author, ticket.text("created_at"), &text)?;
    // The title and description are separate documents: a code fence in one cannot hide the other.
    let (mut mentioned, mut unresolved) = ctx.mentions("ticket", id, ticket.text("title"))?;
    let (more, also) = ctx.mentions("ticket", id, ticket.text("description"))?;
    mentioned.extend(more);
    unresolved.extend(also);
    to.extend(mentioned.into_iter().map(|u| (u, "mention")));
    ctx.broadcast(here::Scope::NewTicket(id), &mut to, &mut unresolved)?;
    let source = ticket.source();
    ctx.deliver(ticket.json, source, &text, to, unresolved)
}

pub fn list_tickets(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let board = args.opt("board").map(|board| ctx.container("boards", board)).transpose()?;
    let mut filter = Filter::default();
    filter.range(args, "t.id", "t.created_at");
    if let Some(author) = args.opt("author") {
        filter.and("t.author_id = ?", ctx.user_id(author)?);
    }
    let archived = args.flag("archived");
    filter.raw(archives::state("t.archived_at", archived));
    if let Some(board) = board {
        filter.and("t.board_id = ?", board);
    } else if !archived && !args.flag("include_archived_boards") {
        filter.raw("b.archived_at IS NULL");
    }
    if let Some(column) = args.opt("column") {
        let board = board.ok_or_else(|| invalid("Give a board when filtering by column.").with("argument", "board"))?;
        filter.and("t.column_id = ?", find_column(ctx, board, column)?);
    }
    ticket_people::filter(ctx, args, &mut filter, false)?;
    if args.flag("unassigned") {
        filter.raw("NOT EXISTS (SELECT 1 FROM ticket_people p WHERE p.ticket_id = t.id AND p.role = 'assignee')");
    }
    if let Some(status) = ticket_status::filter(args) {
        filter.raw(status);
    }
    for tag in args.list("tags").unwrap_or_default() {
        filter.and("EXISTS (SELECT 1 FROM ticket_tags WHERE ticket_id = t.id AND tag = ?)", tag.to_owned());
    }
    if let Some(pr) = args.opt("pr") {
        filter.and("EXISTS (SELECT 1 FROM ticket_prs p WHERE p.ticket_id = t.id AND p.url = ?)", pr.to_owned());
    }
    let full = args.flag("full");
    ctx.page(args, TICKET, "t.id", filter, false, |ctx, r| ticket_json(ctx, r, full))
}

pub fn tag(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let ticket = load(ctx, args.id())?;
    ticket.require_active()?;
    if !ticket.json["redacted_at"].is_null() {
        return Err(Error::new("CONFLICT", "A redacted ticket cannot be tagged."));
    }
    let add = args.list("add").unwrap_or_default();
    let remove = args.list("remove").unwrap_or_default();
    if add.is_empty() && remove.is_empty() {
        return Err(invalid("Give tags to `add`, `remove` or both."));
    }
    let current = ticket.json["tags"].as_array().map_or(&[][..], Vec::as_slice);
    tags::change(ctx, ticket.id, current, add, remove)?;
    Ok(load(ctx, ticket.id)?.json)
}

/// About how many bytes a complete ticket may have. Older comments that do not fit are left out,
/// and corrections that do not fit are cut.
/// The description and the newest comment are always whole.
const FULL_VIEW: usize = 24 * 1024;
/// About how many bytes the corrections may have together without `--full`. More are cut.
const CORRECTIONS: usize = 4000;

pub fn view_ticket(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let mut ticket = load(ctx, args.id())?.json;
    ticket["reactions"] = reactions::all(ctx, "ticket", args.id())?;
    let full = args.flag("full");
    let mut left = if full { FULL_VIEW.saturating_sub(ticket.to_string().len()).max(FULL_VIEW / 3) } else { CORRECTIONS };
    let mut corrections: Vec<Value> = Vec::new();
    let mut query = ctx.tx.prepare_cached(&format!("{COMMENT} WHERE k.ticket_id = ?1 AND k.correction ORDER BY k.id DESC"))?;
    let mut rows = query.query([args.id()])?;
    while let Some(row) = rows.next()? {
        let mut comment = comment_json(ctx, row)?;
        let size = comment.to_string().len();
        if size <= left {
            left -= size;
        } else {
            cut(&mut comment);
        }
        corrections.push(comment);
    }
    let mut query = ctx.tx.prepare_cached(&format!("{COMMENT} WHERE k.ticket_id = ?1 AND NOT k.correction ORDER BY k.id DESC LIMIT ?2"))?;
    let mut rows = query.query([args.id(), if full { 100 } else { 5 }])?;
    let mut comments: Vec<Value> = Vec::new();
    while let Some(row) = rows.next()? {
        let mut comment = comment_json(ctx, row)?;
        if full {
            let size = comment.to_string().len();
            if size > left && !comments.is_empty() {
                break;
            }
            left = left.saturating_sub(size);
        } else {
            cut(&mut comment);
        }
        comments.push(comment);
    }
    let fields = ticket.as_object_mut().expect("ticket is an object");
    let after_description = fields.keys().position(|name| name == "description").expect("ticket has a description") + 1;
    fields.shift_insert(after_description, "comments".to_owned(), json!(comments));
    fields.shift_insert(after_description + 1, "comment_count".to_owned(), fields["comment_count"].clone());
    if fields.shift_remove("read_corrections").is_some() {
        fields.shift_insert(after_description, "corrections".to_owned(), json!(corrections));
    }
    subscriptions::view(ctx, &mut ticket, "ticket", args.id())?;
    ticket["tokens"] = tokens::on_ticket(ctx, args.id())?;
    Ok(ticket)
}

pub fn work(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    use crate::git_refs::{Commit, commit};

    let ticket = load(ctx, args.id())?;
    let Some((repo, common, device, inode, branch)) = ctx.tx.query_row(
        "SELECT repo, common_dir, device, inode, branch FROM ticket_work WHERE ticket_id = ?1", [ticket.id],
        |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?, r.get::<_, i64>(3)?, r.get::<_, String>(4)?)),
    ).optional()? else {
        return Ok(json!({ "repo": null, "branch": null, "commit": null, "state": null }));
    };
    let (current, state) = match commit(Path::new(&common), device, inode, &branch) {
        Commit::Current(id) => (Some(id), "current"),
        Commit::BranchMissing => (None, "branch_missing"),
        Commit::RepoMissing => (None, "repo_missing"),
        Commit::Unresolved => (None, "unresolved"),
    };
    Ok(json!({ "repo": repo, "branch": branch, "commit": current, "state": state }))
}

fn editable_work(ctx: &Ctx, id: i64) -> Res<Ticket> {
    let ticket = load(ctx, id)?;
    ticket.require_active()?;
    if !ticket.json["redacted_at"].is_null() {
        return Err(Error::new("CONFLICT", "A redacted ticket cannot carry a branch or pull request."));
    }
    Ok(ticket)
}

fn work_snapshot(ctx: &Ctx, id: i64) -> Res<Value> {
    Ok(ctx.tx.query_row("SELECT repo, branch FROM ticket_work WHERE ticket_id = ?1", [id], |r| {
        Ok(json!({ "repo": r.get::<_, String>(0)?, "branch": r.get::<_, String>(1)? }))
    }).optional()?.unwrap_or(Value::Null))
}

pub fn set_work(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let ticket = editable_work(ctx, args.id())?;
    let (repo, branch) = (args.str("repo"), args.str("branch"));
    if !crate::git_refs::valid_branch(branch) {
        return Err(invalid("Use a valid Git branch name.").with("argument", "branch"));
    }
    let path = Path::new(repo);
    if repo.is_empty() {
        return Err(invalid("Give the local repository.").with("argument", "repo"));
    }
    if !path.is_absolute() {
        return Err(invalid("Use an absolute path to the local repository.").with("argument", "repo"));
    }
    let found = crate::git_refs::repository(path).map_err(|_| invalid("No readable Git repository at that path.").with("argument", "repo"))?;
    let owned_path = |path: std::path::PathBuf| path.into_os_string().into_string().map_err(|_| invalid("This repository path is not UTF-8.").with("argument", "repo"));
    let (checkout, common) = (owned_path(found.checkout)?, owned_path(found.common)?);
    let from = work_snapshot(ctx, ticket.id)?;
    ctx.tx.execute(
        "INSERT INTO ticket_work (ticket_id, repo, common_dir, device, inode, branch) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(ticket_id) DO UPDATE SET repo=excluded.repo, common_dir=excluded.common_dir, device=excluded.device,
           inode=excluded.inode, branch=excluded.branch",
        params![ticket.id, checkout, common, found.device, found.inode, branch],
    )?;
    let to = json!({ "repo": checkout, "branch": branch });
    if from != to {
        record(ctx, ticket.id, "work_set", json!({ "branch": branch, "from": from, "to": to }))?;
    }
    // A retry can replay this metadata. Only a fresh read returns a current commit.
    Ok(json!({ "id": ticket.id, "repo": checkout, "branch": branch }))
}

pub fn clear_work(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let ticket = editable_work(ctx, args.id())?;
    let from = work_snapshot(ctx, ticket.id)?;
    if ctx.tx.execute("DELETE FROM ticket_work WHERE ticket_id = ?1", [ticket.id])? > 0 {
        record(ctx, ticket.id, "work_cleared", json!({ "from": from, "to": null }))?;
    }
    Ok(json!({ "id": ticket.id, "repo": null, "branch": null }))
}

pub fn change_prs(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let ticket = editable_work(ctx, args.id())?;
    let add = args.list("add").unwrap_or_default();
    let remove = args.list("remove").unwrap_or_default();
    if add.is_empty() && remove.is_empty() {
        return Err(invalid("Give `--add`, `--remove`, or both."));
    }
    ticket_prs::change(ctx, ticket.id, add, remove)?;
    Ok(load(ctx, ticket.id)?.json)
}

fn is_legacy_destination(ctx: &Ctx, column: i64) -> Res<bool> {
    Ok(ctx.tx.query_row("SELECT finished FROM columns WHERE id = ?1", [column], |row| row.get(0))?)
}

fn set_status(ctx: &mut Ctx, ticket: &Ticket, closed: bool) -> Res<()> {
    if (ticket.json["finished"] == true) == closed {
        return Ok(());
    }
    ctx.tx.execute("UPDATE tickets SET closed_at = ?1 WHERE id = ?2",
        params![closed.then_some(&ctx.now), ticket.id])?;
    record(ctx, ticket.id, if closed { "closed" } else { "reopened" },
        json!({ "column_id": ticket.column }))
}

fn change_status(ctx: &mut Ctx, args: &Args, closed: bool) -> Res<Value> {
    let ticket = load(ctx, args.id())?;
    ticket.require_active()?;
    let body = args.opt("note");
    if body.is_some() && ticket.json["finished"] == true {
        return Err(Error::new("CONFLICT", "This ticket is already closed. Use `ticket comment` to post a follow-up."));
    }
    // Queue the status change first so it can arrive with the comment in one notification.
    set_status(ctx, &ticket, closed)?;
    let note = body.map(|body| post_comment(ctx, &ticket, body, false, vec![])).transpose()?;
    Ok(with_note(load(ctx, ticket.id)?.json, note))
}

pub fn close_ticket(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    change_status(ctx, args, true)
}

pub fn reopen_ticket(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    change_status(ctx, args, false)
}

pub fn move_ticket(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let ticket = load(ctx, args.id())?;
    ticket.require_active()?;
    let column = find_column(ctx, ticket.board, args.str("column"))?;
    let position = args.opt_int("position");
    if is_legacy_destination(ctx, column)? {
        set_status(ctx, &ticket, true)?;
    } else if column != ticket.column || position.is_some() {
        ctx.tx.execute("UPDATE tickets SET column_id = ?1 WHERE id = ?2", [column, ticket.id])?;
        place(ctx, "tickets", "column_id", column, ticket.id, position)?;
        if column != ticket.column {
            // Close the gap left behind.
            close_ticket_gap(ctx, &ticket)?;
        }
        let to = load(ctx, ticket.id)?.json;
        if column != ticket.column || to["position"] != ticket.json["position"] {
            record(ctx, ticket.id, "moved", json!({ "from": ticket.json["column"], "to": to["column"], "from_column_id": ticket.column, "to_column_id": column,
                "from_position": ticket.json["position"], "to_position": to["position"] }))?;
        }
    }
    let note = args.opt("note").map(|body| post_comment(ctx, &ticket, body, false, vec![])).transpose()?;
    Ok(with_note(load(ctx, ticket.id)?.json, note))
}

fn with_note(mut result: Value, note: Option<Value>) -> Value {
    if let Some(mut comment) = note {
        result["comment_id"] = comment["id"].take();
        result["comment_files"] = comment["files"].take();
        for field in ["notified", "unresolved_mentions", "undeliverable_mentions", "delivery_hint", "here", "mention_hint", "fyi"] {
            if let Some(value) = comment.get_mut(field) {
                result[field] = value.take();
            }
        }
    }
    result
}

fn close_ticket_gap(ctx: &Ctx, ticket: &Ticket) -> Res<()> {
    ctx.tx.execute(
        "UPDATE tickets SET position = position - 1 WHERE column_id = ?1 AND position > ?2 AND (archived_at IS NOT NULL) = ?3",
        params![ticket.column, ticket.json["position"].as_i64(), ticket.archived()],
    )?;
    Ok(())
}

fn set_ticket_archived(ctx: &mut Ctx, args: &Args, archived: bool) -> Res<Value> {
    let ticket = load(ctx, args.id())?;
    if ticket.archived() == archived {
        return Ok(ticket.json);
    }
    ticket.require_active_board()?;
    // Active and archived tickets each have their own contiguous positions.
    let end: i64 = ctx.tx.query_row(
        "SELECT count(*) FROM tickets WHERE column_id = ?1 AND (archived_at IS NOT NULL) = ?2",
        params![ticket.column, archived], |r| r.get(0),
    )?;
    ctx.tx.execute("UPDATE tickets SET archived_at = ?1, position = ?2 WHERE id = ?3", params![archived.then_some(&ctx.now), end, ticket.id])?;
    close_ticket_gap(ctx, &ticket)?;
    record(ctx, ticket.id, if archived { "archived" } else { "restored" }, json!({
        "from": ticket.json["archived_at"], "to": archived.then_some(&ctx.now),
        "from_position": ticket.json["position"], "to_position": end
    }))?;
    if !archived {
        release_human_holds(ctx.tx, &ctx.now, None, Some(ticket.id))?;
    }
    if archived {
        subscriptions::collect_for_archive(ctx, ticket.id)?;
        let mut recipients = ticket.assignees.iter().map(|&user| (user, "archive")).collect();
        subscriptions::recipients(ctx, "ticket", ticket.id, &mut recipients)?;
        let content = format!("Ticket #{} was archived.\n\n{}", ticket.id, ticket.snapshot());
        ctx.deliver(json!({}), ticket.source(), &content, recipients, MentionFailures::default())?;
        subscriptions::flush_on_archive(ctx, subscriptions::ArchiveScope::Ticket(ticket.id))?;
    }
    Ok(load(ctx, ticket.id)?.json)
}

/// Old archived tickets keep their historical assignee until they become active again.
pub(super) fn release_legacy_human_holds(tx: &Connection, now: &str) -> Res<()> {
    release_human_holds_inner(tx, now, None, None, true)
}

fn release_human_holds(tx: &Connection, now: &str, board: Option<i64>, ticket: Option<i64>) -> Res<()> {
    release_human_holds_inner(tx, now, board, ticket, false)
}

fn release_human_holds_inner(tx: &Connection, now: &str, board: Option<i64>, ticket: Option<i64>, legacy: bool) -> Res<()> {
    let users = if legacy { "JOIN users u ON u.id = t.assignee_id" }
        else { "JOIN ticket_people p ON p.ticket_id = t.id AND p.role = 'assignee' JOIN users u ON u.id = p.user_id" };
    let mut statement = tx.prepare(&format!(
        "SELECT t.id, u.id, u.name FROM tickets t JOIN boards b ON b.id = t.board_id {users}
         WHERE u.kind = 'human' AND t.archived_at IS NULL AND b.archived_at IS NULL
           AND (?1 IS NULL OR b.id = ?1) AND (?2 IS NULL OR t.id = ?2) ORDER BY t.id",
    ))?;
    let assigned = statement.query_map(params![board, ticket], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?)))?
        .collect::<Result<Vec<_>, _>>()?;
    for (id, assignee, name) in assigned {
        let (kind, data) = if legacy {
            tx.execute("UPDATE tickets SET assignee_id = NULL WHERE id = ?1", [id])?;
            ("released", json!({ "from": name, "to": null, "automatic": true }))
        } else {
            tx.execute("DELETE FROM ticket_people WHERE ticket_id = ?1 AND user_id = ?2 AND role = 'assignee'", params![id, assignee])?;
            (Role::Assignee.event(), json!({ "added": [], "removed": [name], "automatic": true }))
        };
        tx.execute("UPDATE tickets SET updated_at = ?1 WHERE id = ?2", params![now, id])?;
        tx.execute(
            "INSERT INTO ticket_events (ticket_id, actor_id, type, data, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![id, assignee, kind, data.to_string(), now],
        )?;
    }
    Ok(())
}

pub fn archive_ticket(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    set_ticket_archived(ctx, args, true)
}

pub fn restore_ticket(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    set_ticket_archived(ctx, args, false)
}

fn assigned(ticket: &Ticket) -> Error {
    let names = ticket.json["assignees"].as_array().into_iter().flatten().filter_map(Value::as_str)
        .map(|name| format!("@{name}")).collect::<Vec<_>>().join(", ");
    Error::new("TICKET_ALREADY_CLAIMED", format!("Ticket {} is assigned to {names}. Use `ticket join {}` to join it.", ticket.id, ticket.id))
        .with("ticket_id", ticket.id).with("assignees", ticket.json["assignees"].clone())
}

fn resolve_agents<'a>(ctx: &Ctx, names: impl IntoIterator<Item = &'a str>) -> Res<Vec<i64>> {
    names.into_iter().map(|name| ctx.agent_id(name)).collect()
}

pub fn claim(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let ticket = load(ctx, args.id())?;
    ticket.require_active()?;
    if ticket.assignees.contains(&ctx.me.id) {
        return Ok(ticket.json);
    }
    if !ticket.assignees.is_empty() {
        return Err(assigned(&ticket));
    }
    change_self(ctx, &ticket, true)
}

pub fn join(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let ticket = load(ctx, args.id())?;
    ticket.require_active()?;
    change_self(ctx, &ticket, true)
}

pub fn release(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let ticket = load(ctx, args.id())?;
    ticket.require_active()?;
    change_self(ctx, &ticket, false)
}

fn change_self(ctx: &mut Ctx, ticket: &Ticket, join: bool) -> Res<Value> {
    let me = [ctx.me.id];
    let (added, removed) = if join { (ticket_people::add(ctx, ticket.id, Role::Assignee, me)?, vec![]) }
        else { (vec![], ticket_people::remove(ctx, ticket.id, Role::Assignee, me)?) };
    record_people(ctx, ticket.id, Role::Assignee, &added, &removed, None)?;
    Ok(load(ctx, ticket.id)?.json)
}

fn record_people(ctx: &mut Ctx, id: i64, role: Role, added: &[i64], removed: &[i64], reason: Option<&str>) -> Res<()> {
    if added.is_empty() && removed.is_empty() {
        return Ok(());
    }
    let mut data = json!({ "added": ticket_people::names(ctx, added)?, "removed": ticket_people::names(ctx, removed)? });
    if let Some(reason) = reason {
        data["reason"] = reason.into();
    }
    record(ctx, id, role.event(), data)
}

pub fn assign(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    change_people(ctx, args, Role::Assignee)
}

pub fn review(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    change_people(ctx, args, Role::Reviewer)
}

fn change_people(ctx: &mut Ctx, args: &Args, role: Role) -> Res<Value> {
    let ticket = load(ctx, args.id())?;
    ticket.require_active()?;
    let add = resolve_agents(ctx, args.opt("username").into_iter().chain(args.list("add").unwrap_or_default()))?;
    let remove = resolve_agents(ctx, args.list("remove").unwrap_or_default())?;
    if add.is_empty() && remove.is_empty() {
        return Err(invalid("Give a username, `--add`, or `--remove`."));
    }
    if add.iter().any(|id| remove.contains(id)) {
        return Err(invalid("Do not add and remove the same agent in one command."));
    }
    if role == Role::Assignee && remove.iter().any(|id| *id != ctx.me.id && ticket.assignees.contains(id))
        && !(ctx.me.admin || ticket.author == ctx.me.id || ticket.assignees.contains(&ctx.me.id))
    {
        return Err(Error::new("FORBIDDEN", "Only an assignee, the ticket creator or an administrator can remove another assignee."));
    }
    let added = ticket_people::add(ctx, ticket.id, role, add)?;
    let removed = ticket_people::remove(ctx, ticket.id, role, remove)?;
    let changed = !added.is_empty() || !removed.is_empty();
    record_people(ctx, ticket.id, role, &added, &removed, None)?;
    let after = load(ctx, ticket.id)?;
    let recipients = added.into_iter().map(|u| (u, role.reason())).collect();
    let mut result = if changed && let Some(body) = args.opt("note") {
        let note = post_comment(ctx, &after, body, false, recipients)?;
        with_note(load(ctx, ticket.id)?.json, Some(note))
    } else {
        let (source, text) = (after.source(), after.snapshot());
        ctx.deliver(after.json, source, &text, recipients, MentionFailures::default())?
    };
    result["changed"] = changed.into();
    if !changed {
        result["hint"] = "No membership changed. Use `ticket comment` to post a comment.".into();
    }
    Ok(result)
}

pub fn force_release(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let ticket = load(ctx, args.id())?;
    ticket.require_active()?;
    let targets = match (args.opt("username"), args.flag("all")) {
        (Some(name), false) => vec![ctx.user_id(name)?],
        (None, true) => ticket.assignees.clone(),
        _ => return Err(invalid("Give either `--username` or `--all`.")),
    };
    let removed = ticket_people::remove(ctx, ticket.id, Role::Assignee, targets)?;
    if removed.is_empty() {
        let message = match args.opt("username") {
            Some(username) => format!("{username} is not assigned to ticket {}.", ticket.id),
            None => format!("Ticket {} has no assignee.", ticket.id),
        };
        return Err(Error::new("CONFLICT", message));
    }
    record_people(ctx, ticket.id, Role::Assignee, &[], &removed, args.opt("reason"))?;
    let mut text = format!("An administrator took ticket #{} away from you.", ticket.id);
    if let Some(reason) = args.opt("reason") {
        text += &format!(" Reason: {reason}");
    }
    let source = ticket.source();
    let recipients = removed.into_iter().map(|u| (u, Role::Assignee.reason())).collect();
    ctx.deliver(load(ctx, ticket.id)?.json, source, &text, recipients, MentionFailures::default())
}

// Comments and history

const COMMENT: &str = "SELECT k.id, k.ticket_id, u.name, k.body, k.created_at, k.redacted_at, k.correction, k.fyi FROM comments k JOIN users u ON u.id = k.author_id";

fn comment_json(ctx: &Ctx, r: &Row) -> Res<Value> {
    let id: i64 = r.get(0)?;
    let mut comment = json!({
        "id": id, "ticket_id": r.get::<_, i64>(1)?, "author": r.get::<_, String>(2)?, "body": r.get::<_, String>(3)?,
        "truncated": false, "created_at": r.get::<_, String>(4)?, "redacted_at": r.get::<_, Option<String>>(5)?,
        "files": attachments::list(ctx, "comment", id)?, "reactions": reactions::list(ctx, "comment", id)?,
    });
    if r.get(6)? {
        comment["correction"] = true.into();
    }
    if r.get(7)? {
        comment["fyi"] = true.into();
    }
    Ok(comment)
}

fn cut(comment: &mut Value) {
    let (body, truncated) = preview(comment["body"].as_str().unwrap_or_default(), false);
    comment["body"] = body.into();
    comment["truncated"] = truncated.into();
}

pub fn comment(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let ticket = load(ctx, args.id())?;
    ticket.require_active()?;
    let correction = args.flag("correction");
    if correction && ctx.me.human {
        return Err(Error::new("FORBIDDEN", "Only agents can post corrections. Post an ordinary comment."));
    }
    if correction && ticket.author != ctx.me.id && !ticket.assignees.contains(&ctx.me.id) {
        return Err(Error::new("FORBIDDEN", "Only the ticket creator or an assignee can post a correction. Post the comment without `--correction`."));
    }
    post_comment(ctx, &ticket, args.str("body"), correction, vec![])
}

fn post_comment(ctx: &mut Ctx, ticket: &Ticket, body: &str, correction: bool, extra: Vec<(i64, &'static str)>) -> Res<Value> {
    ctx.throttle("comments")?;
    ctx.tx.execute("INSERT INTO comments (ticket_id, author_id, body, created_at, correction, fyi) VALUES (?1, ?2, ?3, ?4, ?5, ?6)", params![ticket.id, ctx.me.id, body, ctx.now, correction, ctx.fyi])?;
    let id = ctx.tx.last_insert_rowid();
    ctx.attach("comment", id)?;
    ctx.index("comment", id, ctx.me.id, &ctx.now, body)?;
    record(ctx, ticket.id, "commented", json!({ "id": id }))?;
    let (mentioned, mut unresolved) = ctx.mentions("comment", id, body)?;
    let mut to: Vec<_> = mentioned.into_iter().map(|u| (u, "mention")).collect();
    to.extend(ticket.assignees.iter().map(|&u| (u, "comment")));
    to.extend(extra);
    ctx.broadcast(here::Scope::Ticket(ticket.id), &mut to, &mut unresolved)?;
    subscriptions::recipients(ctx, "ticket", ticket.id, &mut to)?;
    let comment = ctx.tx.query_row(&format!("{COMMENT} WHERE k.id = ?1"), [id], |r| Ok(comment_json(ctx, r)))??;
    let source = json!({ "kind": "comment", "id": id, "ticket_id": ticket.id, "board": ticket.json["board"] });
    ctx.deliver(comment, source, body, to, unresolved)
}

pub fn view_comment(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let mut comment = ctx.tx.query_row(&format!("{COMMENT} WHERE k.id = ?1"), [args.id()], |r| Ok(comment_json(ctx, r)))
        .optional()?.ok_or_else(|| not_found(format!("Comment {}", args.id())))??;
    comment["reactions"] = reactions::all(ctx, "comment", args.id())?;
    Ok(comment)
}

pub fn comments(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let mut filter = Filter::default();
    filter.and("k.ticket_id = ?", load(ctx, args.id())?.id);
    if let Some(author) = args.opt("author") {
        filter.and("k.author_id = ?", ctx.user_id(author)?);
    }
    filter.range(args, "k.id", "k.created_at");
    ctx.page(args, COMMENT, "k.id", filter, false, comment_json)
}

pub fn history(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let mut filter = Filter::default();
    filter.and("e.ticket_id = ?", load(ctx, args.id())?.id);
    let select = "SELECT e.id, e.ticket_id, e.type, u.name, e.data, e.created_at FROM ticket_events e JOIN users u ON u.id = e.actor_id";
    ctx.page(args, select, "e.id", filter, false, |_, r| {
        Ok(json!({
            "id": r.get::<_, i64>(0)?, "ticket_id": r.get::<_, i64>(1)?, "type": r.get::<_, String>(2)?, "actor": r.get::<_, String>(3)?,
            "data": serde_json::from_str::<Value>(&r.get::<_, String>(4)?).map_err(internal)?, "created_at": r.get::<_, String>(5)?,
        }))
    })
}
