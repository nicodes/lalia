use super::*;

const QUIET_SECONDS: i64 = 20;
const MAX_SECONDS: i64 = 60;

pub fn subscribe(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    change(ctx, args, true)
}

pub fn unsubscribe(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    change(ctx, args, false)
}

fn change(ctx: &mut Ctx, args: &Args, subscribe: bool) -> Res<Value> {
    let (kind, id) = if ctx.command.starts_with("channel ") {
        ("channel", ctx.container("channels", args.str("channel"))?)
    } else {
        let id = args.id();
        ctx.tx.query_row("SELECT id FROM tickets WHERE id = ?1", [id], |_| Ok(()))
            .optional()?.ok_or_else(|| not_found(format!("Ticket {id}")))?;
        ("ticket", id)
    };
    let sql = if subscribe {
        "INSERT OR IGNORE INTO subscriptions VALUES (?1, ?2, ?3)"
    } else {
        "DELETE FROM subscriptions WHERE kind = ?1 AND scope_id = ?2 AND user_id = ?3"
    };
    let changed = ctx.tx.execute(sql, params![kind, id, ctx.me.id])? > 0;
    if changed && kind == "ticket" {
        if !subscribe {
            ctx.tx.execute("DELETE FROM subscription_batches WHERE ticket_id = ?1 AND user_id = ?2", params![id, ctx.me.id])?;
        }
        let board: i64 = ctx.tx.query_row("SELECT board_id FROM tickets WHERE id = ?1", [id], |r| r.get(0))?;
        ctx.emit(json!({ "type": "ticket", "id": id, "board_id": board }));
    }
    if changed && kind == "channel" {
        ctx.emit(json!({ "type": "channels" }));
    }
    Ok(json!({ "kind": kind, "id": id, "subscribed": subscribe, "changed": changed }))
}

pub fn list(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let mut filter = Filter::default();
    filter.and("s.user_id = ?", ctx.me.id);
    if let Some(kind) = args.opt("kind") {
        filter.and("s.kind = ?", kind.to_owned());
    }
    let select = "SELECT CASE s.kind WHEN 'channel' THEN -s.scope_id ELSE s.scope_id END, s.kind, s.scope_id,
        coalesce(c.name, t.title), (c.archived_at IS NOT NULL OR t.archived_at IS NOT NULL OR b.archived_at IS NOT NULL)
        FROM subscriptions s
        LEFT JOIN channels c ON s.kind = 'channel' AND c.id = s.scope_id
        LEFT JOIN tickets t ON s.kind = 'ticket' AND t.id = s.scope_id
        LEFT JOIN boards b ON b.id = t.board_id";
    ctx.page(args, select, "CASE s.kind WHEN 'channel' THEN -s.scope_id ELSE s.scope_id END", filter, false, |_, r| {
        Ok(json!({ "kind": r.get::<_, String>(1)?, "id": r.get::<_, i64>(2)?, "name": r.get::<_, String>(3)?, "archived": r.get::<_, bool>(4)? }))
    })
}

pub(super) fn view(ctx: &Ctx, result: &mut Value, kind: &str, id: i64) -> Res<()> {
    let mut query = ctx.tx.prepare_cached(
        "SELECT u.id, u.name FROM subscriptions s JOIN users u ON u.id = s.user_id
         WHERE s.kind = ?1 AND s.scope_id = ?2 AND u.kind = 'agent' ORDER BY u.name",
    )?;
    let rows = query.query_map(params![kind, id], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
    let mut names = Vec::new();
    let mut subscribed = false;
    for row in rows {
        let (user, name) = row?;
        subscribed |= user == ctx.me.id;
        names.push(name);
    }
    result["subscribed"] = subscribed.into();
    result["subscribers"] = json!(names);
    Ok(())
}

pub(super) fn recipients(ctx: &Ctx, kind: &str, id: i64, recipients: &mut Vec<(i64, &'static str)>) -> Res<()> {
    let mut query = ctx.tx.prepare_cached(
        "SELECT user_id FROM subscriptions WHERE kind = ?1 AND scope_id = ?2 AND user_id <> ?3 ORDER BY user_id",
    )?;
    for user in query.query_map(params![kind, id, ctx.me.id], |r| r.get::<_, i64>(0))? {
        recipients.push((user?, "subscription"));
    }
    Ok(())
}

pub(super) struct Stream {
    scope: i64,
    item: i64,
    is_channel: bool,
}

impl Stream {
    pub(super) fn of(source: &Value, result: &Value) -> Option<Self> {
        let (scope, is_channel) = match source["kind"].as_str()? {
            "message" => (result["channel_id"].as_i64()?, true),
            "comment" => (source["ticket_id"].as_i64()?, false),
            _ => return None,
        };
        Some(Self { scope, item: source["id"].as_i64()?, is_channel })
    }

    pub(super) fn catch_up(&self, ctx: &Ctx, user: i64, source: &Value) -> Res<Option<String>> {
        let (table, scope_column, kind, command, items, location) = if self.is_channel {
            let channel = source["channel"].as_str().unwrap_or_default();
            ("messages", "channel_id", "message", "message list", "messages", format!("in #{channel}"))
        } else {
            ("comments", "ticket_id", "comment", "ticket comments", "comments", format!("on ticket #{}", self.scope))
        };
        let mut query = ctx.tx.prepare_cached(&format!(
            "SELECT n.source_id, coalesce(json_extract(n.source, '$.subscription_overflow'), 0)
             FROM notifications n JOIN {table} item ON item.id = n.source_id
             WHERE n.user_id = ?1 AND n.from_id = ?2 AND item.{scope_column} = ?3 AND n.source_kind = ?4
               AND (n.reasons = '[\"subscription\"]' OR json_extract(n.source, '$.subscription_resumed') = 1
                 OR (?5 AND EXISTS (SELECT 1 FROM json_each(n.reasons) WHERE value = 'subscription')))
             ORDER BY n.id DESC LIMIT 1",
        ))?;
        let mut last = |include_direct| -> Res<Option<(i64, bool)>> {
            Ok(query.query_row(params![user, ctx.me.id, self.scope, kind, include_direct], |r| Ok((r.get(0)?, r.get(1)?))).optional()?)
        };
        if last(false)?.is_some_and(|(_, overflow)| overflow) {
            return Ok(None);
        }
        let after = last(true)?.map_or(self.item - 1, |(id, _)| id);
        let after = if after > 0 { format!(" --after {after}") } else { String::new() };
        let author = &ctx.me.name;
        Ok(Some(format!("More new {items} from @{author} {location}. Read them with `lalia {command} {} --author {author}{after} --order asc`.", self.scope)))
    }
}

pub(super) fn queue(ctx: &Ctx, ticket: i64, kind: &str, event: i64) -> Res<()> {
    if matches!(kind, "created" | "commented" | "redacted") {
        return Ok(());
    }
    let due = stamp(ctx.time + TimeDelta::seconds(QUIET_SECONDS));
    ctx.tx.execute(
        "INSERT INTO subscription_batches (ticket_id, author_id, user_id, first_at, due_at, event_ids)
         SELECT s.scope_id, ?2, s.user_id, ?3, ?4, json_array(?5) FROM subscriptions s
         JOIN tickets t ON t.id = s.scope_id JOIN boards b ON b.id = t.board_id
         WHERE s.kind = 'ticket' AND s.scope_id = ?1 AND s.user_id <> ?2 AND b.archived_at IS NULL
           AND (t.archived_at IS NULL OR ?6 = 'archived')
         ON CONFLICT (ticket_id, author_id, user_id) DO UPDATE SET
           due_at = min(excluded.due_at, strftime('%Y-%m-%dT%H:%M:%fZ', subscription_batches.first_at, ?7)),
           event_ids = json_insert(subscription_batches.event_ids, '$[#]', ?5)",
        params![ticket, ctx.me.id, ctx.now, due, event, kind, format!("+{MAX_SECONDS} seconds")],
    )?;
    Ok(())
}

pub(super) fn pending(ctx: &Ctx, ticket: i64, user: i64) -> Res<Option<Value>> {
    ctx.tx.query_row(
        "SELECT event_ids FROM subscription_batches WHERE ticket_id = ?1 AND author_id = ?2 AND user_id = ?3",
        params![ticket, ctx.me.id, user], |r| r.get::<_, String>(0),
    ).optional()?.map(|ids| serde_json::from_str(&ids).map_err(internal)).transpose()
}

pub(super) fn clear(ctx: &Ctx, ticket: i64, user: i64) -> Res<()> {
    ctx.tx.execute("DELETE FROM subscription_batches WHERE ticket_id = ?1 AND author_id = ?2 AND user_id = ?3",
        params![ticket, ctx.me.id, user])?;
    Ok(())
}

pub(super) fn retry(ctx: &Ctx, ticket: i64, user: i64, seconds: i64) -> Res<()> {
    let next = stamp(ctx.time + TimeDelta::seconds(seconds));
    ctx.tx.execute("UPDATE subscription_batches SET due_at = ?1 WHERE ticket_id = ?2 AND author_id = ?3 AND user_id = ?4",
        params![next, ticket, ctx.me.id, user])?;
    Ok(())
}

/// Fold every pending change into the archive notice for each of its recipients.
pub(super) fn collect_for_archive(ctx: &Ctx, ticket: i64) -> Res<()> {
    let pending: Vec<(i64, String)> = ctx.tx.prepare_cached(
        "SELECT user_id, json_group_array(DISTINCT ids.value ORDER BY ids.value)
         FROM subscription_batches p, json_each(p.event_ids) ids
         WHERE p.ticket_id = ?1 AND p.user_id <> ?2 GROUP BY user_id",
    )?.query_map(params![ticket, ctx.me.id], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<Result<_, _>>()?;
    ctx.tx.execute("DELETE FROM subscription_batches WHERE ticket_id = ?1 AND user_id <> ?2", params![ticket, ctx.me.id])?;
    for (user, changes) in pending {
        ctx.tx.execute(
            "INSERT INTO subscription_batches (ticket_id, author_id, user_id, first_at, due_at, event_ids, archive_flush)
             VALUES (?1, ?2, ?3, ?4, ?4, ?5, 1)",
            params![ticket, ctx.me.id, user, ctx.now, changes],
        )?;
    }
    Ok(())
}

pub(super) enum ArchiveScope {
    Ticket(i64),
    Board(i64),
}

/// Flush older changes at the archive boundary. If delivery is limited, the
/// worker can still retry these batches after the scope becomes read-only.
pub(super) fn flush_on_archive(ctx: &mut Ctx, scope: ArchiveScope) -> Res<()> {
    let (ticket, board) = match scope {
        ArchiveScope::Ticket(ticket) => (Some(ticket), None),
        ArchiveScope::Board(board) => (None, Some(board)),
    };
    let batches: Vec<(i64, i64, i64, String)> = ctx.tx.prepare_cached(
        "SELECT p.ticket_id, p.author_id, p.user_id, b.name
         FROM subscription_batches p JOIN tickets t ON t.id = p.ticket_id JOIN boards b ON b.id = t.board_id
         WHERE p.archive_flush = 0 AND (?1 IS NULL OR p.ticket_id = ?1) AND (?2 IS NULL OR b.id = ?2)
         ORDER BY p.first_at, p.ticket_id, p.author_id, p.user_id",
    )?.query_map(params![ticket, board], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect::<Result<_, _>>()?;
    for (ticket, author, user, board) in batches {
        ctx.tx.execute("UPDATE subscription_batches SET archive_flush = 1 WHERE ticket_id = ?1 AND author_id = ?2 AND user_id = ?3",
            params![ticket, author, user])?;
        let source = json!({ "kind": "ticket", "id": ticket, "board": board });
        ctx.events.extend(deliver_batch(ctx.store, ctx.tx, ctx.time, author, user, source)?);
    }
    Ok(())
}

fn deliver_batch(store: &Store, tx: &Transaction, time: DateTime<Utc>, author: i64, user: i64, source: Value) -> Res<Vec<Event>> {
    let me = Actor { id: author, name: String::new(), human: false, admin: false, session: 0 };
    let mut ctx = Ctx { tx, store, me, now: stamp(time), time, events: Vec::new(), scrub: false, command: "", uploads: Vec::new(), fyi: false, counted: None };
    let content = format!("Ticket #{} changed.", source["id"]);
    ctx.deliver(json!({}), source, &content, vec![(user, "subscription")], MentionFailures::default())?;
    Ok(ctx.events)
}

impl Store {
    pub(crate) fn flush_subscriptions(&self, time: DateTime<Utc>) -> Res<()> {
        const DUE: &str = "FROM subscription_batches p JOIN tickets t ON t.id = p.ticket_id JOIN boards b ON b.id = t.board_id
            WHERE p.due_at <= ?1 AND (p.archive_flush = 1 OR (t.archived_at IS NULL AND b.archived_at IS NULL))";
        let mut db = self.db();
        let now = stamp(time);
        if !db.query_row(&format!("SELECT EXISTS (SELECT 1 {DUE})"), [&now], |row| row.get::<_, bool>(0))? {
            return Ok(());
        }
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let due: Vec<(i64, i64, i64, String)> = tx.prepare_cached(&format!(
            "SELECT p.ticket_id, p.author_id, p.user_id, b.name {DUE} ORDER BY p.due_at LIMIT 100",
        ))?.query_map([&now], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect::<Result<_, _>>()?;
        let mut events = Vec::new();
        for (ticket, author, user, board) in due {
            let source = json!({ "kind": "ticket", "id": ticket, "board": board });
            events.extend(deliver_batch(self, &tx, time, author, user, source)?);
        }
        tx.commit()?;
        for event in events {
            let _ = self.events.send(event);
        }
        Ok(())
    }
}
