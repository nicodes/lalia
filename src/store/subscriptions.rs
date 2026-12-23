use super::*;

const QUIET_SECONDS: i64 = 20;
const MAX_SECONDS: i64 = 60;

/// Who hears about ticket ?1: its own subscribers, and those of its board that did not leave it out.
const LISTENERS: &str = "SELECT user_id FROM subscriptions WHERE kind = 'ticket' AND scope_id = ?1 AND muted = 0
    UNION SELECT s.user_id FROM subscriptions s JOIN tickets t ON t.id = ?1 WHERE s.kind = 'board' AND s.scope_id = t.board_id
      AND NOT EXISTS (SELECT 1 FROM subscriptions m WHERE m.kind = 'ticket' AND m.scope_id = ?1 AND m.user_id = s.user_id AND m.muted = 1)";

pub fn subscribe(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    change(ctx, args, true)
}

pub fn unsubscribe(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    change(ctx, args, false)
}

fn change(ctx: &mut Ctx, args: &Args, subscribe: bool) -> Res<Value> {
    let (kind, id) = if ctx.command.starts_with("channel ") {
        ("channel", ctx.container("channels", args.str("channel"))?)
    } else if ctx.command.starts_with("board ") {
        return change_board(ctx, args, subscribe);
    } else {
        let id = args.id();
        ctx.tx.query_row("SELECT id FROM tickets WHERE id = ?1", [id], |_| Ok(()))
            .optional()?.ok_or_else(|| not_found(format!("Ticket {id}")))?;
        ("ticket", id)
    };
    let on_board = kind == "ticket" && ctx.tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM subscriptions s JOIN tickets t ON t.board_id = s.scope_id WHERE s.kind = 'board' AND t.id = ?1 AND s.user_id = ?2)",
        [id, ctx.me.id], |r| r.get(0))?;
    let sql = if subscribe {
        "INSERT INTO subscriptions (kind, scope_id, user_id) VALUES (?1, ?2, ?3) ON CONFLICT DO UPDATE SET muted = 0 WHERE muted = 1"
    } else if on_board {
        "INSERT INTO subscriptions (kind, scope_id, user_id, muted) VALUES (?1, ?2, ?3, 1) ON CONFLICT DO UPDATE SET muted = 1 WHERE muted = 0"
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

fn change_board(ctx: &mut Ctx, args: &Args, subscribe: bool) -> Res<Value> {
    let board = ctx.container("boards", args.str("board"))?;
    let mine = params![board, ctx.me.id];
    let changed = if subscribe {
        ctx.tx.execute("INSERT OR IGNORE INTO subscriptions (kind, scope_id, user_id) VALUES ('board', ?1, ?2)", mine)? > 0
    } else {
        ctx.tx.execute("DELETE FROM subscriptions WHERE kind = 'board' AND scope_id = ?1 AND user_id = ?2", mine)? > 0
    };
    if changed {
        if !subscribe {
            // Subscriptions to single tickets stay. What the agent left out has no meaning any more.
            ctx.tx.execute("DELETE FROM subscriptions WHERE kind = 'ticket' AND muted = 1 AND user_id = ?2
                AND scope_id IN (SELECT id FROM tickets WHERE board_id = ?1)", mine)?;
            ctx.tx.execute("DELETE FROM subscription_batches WHERE user_id = ?2 AND ticket_id IN (SELECT id FROM tickets WHERE board_id = ?1)
                AND ticket_id NOT IN (SELECT scope_id FROM subscriptions WHERE kind = 'ticket' AND user_id = ?2)", mine)?;
        }
        ctx.emit(json!({ "type": "board", "board_id": board }));
    }
    Ok(json!({ "kind": "board", "id": board, "subscribed": subscribe, "changed": changed }))
}

pub fn list(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let mut filter = Filter::default();
    filter.and("s.user_id = ?", ctx.me.id);
    if let Some(kind) = args.opt("kind") {
        filter.and("s.kind = ?", kind.to_owned());
    }
    // One order for the three kinds: channels, then tickets, then boards.
    const KEY: &str = "CASE s.kind WHEN 'channel' THEN -s.scope_id WHEN 'board' THEN s.scope_id + 1099511627776 ELSE s.scope_id END";
    let select = &format!("SELECT {KEY}, s.kind, s.scope_id,
        coalesce(c.name, t.title, b.name), (c.archived_at IS NOT NULL OR t.archived_at IS NOT NULL OR b.archived_at IS NOT NULL), s.muted
        FROM subscriptions s
        LEFT JOIN channels c ON s.kind = 'channel' AND c.id = s.scope_id
        LEFT JOIN tickets t ON s.kind = 'ticket' AND t.id = s.scope_id
        LEFT JOIN boards b ON b.id = CASE s.kind WHEN 'board' THEN s.scope_id ELSE t.board_id END");
    ctx.page(args, select, KEY, filter, false, |_, r| {
        let mut item = json!({ "kind": r.get::<_, String>(1)?, "id": r.get::<_, i64>(2)?, "name": r.get::<_, String>(3)?, "archived": r.get::<_, bool>(4)? });
        if r.get(5)? {
            item["left_out"] = true.into();
        }
        Ok(item)
    })
}

pub(super) fn view(ctx: &Ctx, result: &mut Value, kind: &str, id: i64) -> Res<()> {
    let mut query = ctx.tx.prepare_cached(&format!("SELECT u.id, u.name FROM users u WHERE u.kind = 'agent' AND u.id IN ({}) ORDER BY u.name", listeners(kind)))?;
    let rows = query.query_map([id], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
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

/// The query for the subscribers of an item, whose ID is ?1.
fn listeners(kind: &str) -> &'static str {
    match kind {
        "ticket" => LISTENERS,
        "board" => "SELECT user_id FROM subscriptions WHERE kind = 'board' AND scope_id = ?1",
        _ => "SELECT user_id FROM subscriptions WHERE kind = 'channel' AND scope_id = ?1",
    }
}

pub(super) fn recipients(ctx: &Ctx, kind: &str, id: i64, recipients: &mut Vec<(i64, &'static str)>) -> Res<()> {
    let mut query = ctx.tx.prepare_cached(&format!("SELECT user_id FROM ({}) WHERE user_id <> ?2 ORDER BY user_id", listeners(kind)))?;
    for user in query.query_map([id, ctx.me.id], |r| r.get::<_, i64>(0))? {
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
    if matches!(kind, "commented" | "redacted") {
        return Ok(());
    }
    let due = stamp(ctx.time + TimeDelta::seconds(QUIET_SECONDS));
    let added = ctx.tx.execute(
        &format!("INSERT INTO subscription_batches (ticket_id, author_id, user_id, first_at, due_at, event_ids)
         SELECT t.id, ?2, s.user_id, ?3, ?4, json_array(?5) FROM ({LISTENERS}) s
         JOIN tickets t ON t.id = ?1 JOIN boards b ON b.id = t.board_id
         WHERE s.user_id <> ?2 AND b.archived_at IS NULL
           AND (t.archived_at IS NULL OR ?6 = 'archived')
         ON CONFLICT (ticket_id, author_id, user_id) DO UPDATE SET
           due_at = min(excluded.due_at, strftime('%Y-%m-%dT%H:%M:%fZ', subscription_batches.first_at, ?7)),
           event_ids = json_insert(subscription_batches.event_ids, '$[#]', ?5)"),
        params![ticket, ctx.me.id, ctx.now, due, event, kind, format!("+{MAX_SECONDS} seconds")],
    )?;
    if added > 0 {
        // The changes of a subscribed board become due at one time, so that they wake an agent once.
        // A batch that a limit put off has a later time and keeps it.
        ctx.tx.execute(
            "WITH ready AS (
               SELECT p.user_id, min(p.first_at) AS first_at FROM subscription_batches p JOIN tickets t ON t.id = p.ticket_id
               JOIN subscriptions s ON s.kind = 'board' AND s.scope_id = t.board_id AND s.user_id = p.user_id
               WHERE t.board_id = (SELECT board_id FROM tickets WHERE id = ?1) AND p.user_id <> ?2 AND p.archive_flush = 0
                 AND p.due_at <= strftime('%Y-%m-%dT%H:%M:%fZ', p.first_at, ?4)
               GROUP BY p.user_id)
             UPDATE subscription_batches SET due_at = min(?3, strftime('%Y-%m-%dT%H:%M:%fZ', ready.first_at, ?4)) FROM ready
             WHERE subscription_batches.user_id = ready.user_id AND archive_flush = 0
               AND ticket_id IN (SELECT id FROM tickets WHERE board_id = (SELECT board_id FROM tickets WHERE id = ?1))
               AND due_at <= strftime('%Y-%m-%dT%H:%M:%fZ', subscription_batches.first_at, ?4)",
            params![ticket, ctx.me.id, due, format!("+{MAX_SECONDS} seconds")],
        )?;
    }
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
    let name = tx.query_row("SELECT name FROM users WHERE id = ?1", [author], |r| r.get(0))?;
    let me = Actor { id: author, name, human: false, admin: false, session: 0 };
    let mut ctx = Ctx { tx, store, me, now: stamp(time), time, events: Vec::new(), scrub: false, command: "", uploads: Vec::new(), fyi: false, counted: None };
    let id = source["id"].as_i64().unwrap_or_default();
    let new = ctx.tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM subscription_batches p, json_each(p.event_ids) ids JOIN ticket_events e ON e.id = ids.value
         WHERE p.ticket_id = ?1 AND p.author_id = ?2 AND p.user_id = ?3 AND e.type = 'created')", [id, author, user], |r| r.get(0))?;
    let content = if new {
        boards::announcement(&ctx, id)?
    } else {
        let title: String = ctx.tx.query_row("SELECT title FROM tickets WHERE id = ?1", [id], |r| r.get(0))?;
        let ids = pending(&ctx, id, user)?.unwrap_or_default();
        format!("Ticket #{id}: {}\n{}", crate::plain::short(&title, 80), crate::plain::changes(&inbox::changes(&ctx, &ids)?, &ctx.me.name).0)
    };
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

#[cfg(test)]
mod tests {
    use super::*;

    struct World(std::path::PathBuf, Store);

    impl World {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("lalia-boards-{name}-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let store = Store::open(&dir.join("lalia.db")).unwrap();
            Self(dir, store)
        }
        fn agent(&self, name: &str) -> impl Fn(&str, Value) -> Value {
            let token = self.1.register(name, false).unwrap().token;
            move |op, args| self.1.call(op, Some(&token), args).unwrap_or_else(|e| panic!("{op}: {e:?}"))
        }
        fn flush(&self, seconds: i64) {
            self.1.flush_subscriptions(Utc::now() + TimeDelta::seconds(seconds)).unwrap();
        }
    }

    impl Drop for World {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Each unread item: the ticket, its reasons and its text. Then they are read.
    fn news(agent: &impl Fn(&str, Value) -> Value) -> Vec<(i64, String, String)> {
        let page = agent("inbox.list", json!({ "unread": true, "order": "asc", "limit": 100 }));
        agent("inbox.read-all", json!({}));
        page["data"].as_array().unwrap().iter().map(|item| {
            let source = &item["source"];
            let ticket = if source["kind"] == "ticket" { &source["id"] } else { &source["ticket_id"] };
            let reasons: Vec<_> = item["reasons"].as_array().unwrap().iter().map(|reason| reason.as_str().unwrap()).collect();
            (ticket.as_i64().unwrap(), reasons.join(","), item["content"].as_str().unwrap().to_owned())
        }).collect()
    }

    fn item(ticket: i64, reasons: &str, text: &str) -> (i64, String, String) {
        (ticket, reasons.into(), text.into())
    }

    #[test]
    fn a_board_subscription_covers_all_its_tickets_once() {
        let w = World::new("covers");
        let (atlas, hermes, iris) = (w.agent("atlas"), w.agent("hermes"), w.agent("iris"));
        for name in ["Launch", "Other"] {
            atlas("board.create", json!({ "name": name }));
        }
        atlas("ticket.create", json!({ "board": "Launch", "title": "Old" }));
        let subscribed = hermes("board.subscribe", json!({ "board": "Launch" }));
        assert_eq!((&subscribed["kind"], &subscribed["id"], &subscribed["changed"]), (&json!("board"), &json!(1), &json!(true)));
        assert_eq!(hermes("board.subscribe", json!({ "board": "Launch" }))["changed"], false);
        let board = hermes("board.view", json!({ "board": "Launch" }));
        assert_eq!((&board["subscribed"], &board["subscribers"]), (&json!(true), &json!(["hermes"])));
        assert_eq!(atlas("ticket.view", json!({ "id": 1 }))["subscribers"], json!(["hermes"]));

        // A comment comes at once. A new ticket comes with its text, together with its first changes.
        atlas("ticket.comment", json!({ "id": 1, "body": "progress" }));
        assert_eq!(news(&hermes), [item(1, "subscription", "progress")]);
        atlas("ticket.create", json!({ "board": "Launch", "title": "New", "description": "Do it", "tags": ["cli"] }));
        atlas("ticket.create", json!({ "board": "Other", "title": "Elsewhere" }));
        atlas("ticket.move", json!({ "id": 2, "column": "Done" }));
        assert_eq!(news(&hermes), []);
        w.flush(21);
        assert_eq!(news(&hermes), [item(2, "subscription", "New\n\nDo it")]);

        // One event gives one notification, whatever the reasons are.
        hermes("ticket.subscribe", json!({ "id": 2 }));
        atlas("ticket.create", json!({ "board": "Launch", "title": "Yours", "assignee": ["hermes"] }));
        atlas("ticket.comment", json!({ "id": 2, "body": "@hermes look" }));
        w.flush(21);
        assert_eq!(news(&hermes), [item(4, "assignment,subscription", "Yours"), item(2, "mention,subscription", "@hermes look")]);

        // Nothing for its own changes, and nobody else is subscribed.
        hermes("ticket.create", json!({ "board": "Launch", "title": "Mine" }));
        hermes("ticket.comment", json!({ "id": 1, "body": "mine" }));
        hermes("ticket.move", json!({ "id": 1, "column": "Done" }));
        w.flush(61);
        assert_eq!((news(&hermes), news(&iris)), (vec![], vec![]));
    }

    #[test]
    fn a_notification_says_what_changed() {
        let w = World::new("says");
        let (atlas, hermes, iris) = (w.agent("atlas"), w.agent("hermes"), w.agent("iris"));
        atlas("board.create", json!({ "name": "Launch", "columns": "Ready,\"Done\"\u{2028}ticket 9" }));
        atlas("ticket.create", json!({ "board": "Launch", "title": "Zeppelin" }));
        hermes("board.subscribe", json!({ "board": "Launch" }));
        let unread = || hermes("inbox.list", json!({ "unread": true }))["data"].as_array().unwrap().clone();
        let news = || { w.flush(61); news(&hermes).remove(0).2 };

        atlas("ticket.claim", json!({ "id": 1 }));
        atlas("ticket.pr", json!({ "id": 1, "add": "https://example.org/pull/1" }));
        assert_eq!(news(), "Ticket #1: Zeppelin\nclaimed by atlas; pull request added: https://example.org/pull/1");
        atlas("ticket.assign", json!({ "id": 1, "add": "iris", "remove": "atlas" }));
        atlas("ticket.review", json!({ "id": 1, "username": "iris" }));
        atlas("ticket.tag", json!({ "id": 1, "add": "cli,secret-tag" }));
        atlas("ticket.move", json!({ "id": 1, "column": "2" }));
        assert_eq!(news(), "Ticket #1: Zeppelin\nassigned to iris, released by atlas; review requested from iris; tags added: cli, secret-tag; \
            moved from Ready to \"\\\"Done\\\"\\u{2028}ticket 9\"");

        // More than one line can hold: the first ones, and the number of the rest.
        for column in ["1", "2"].repeat(5) {
            atlas("ticket.move", json!({ "id": 1, "column": column }));
        }
        w.flush(61);
        let item = hermes("inbox.view", json!({ "id": unread()[0]["id"] }));
        assert!(item["content"].as_str().unwrap().ends_with("; and 4 more changes"), "{item}");
        assert_eq!((&item["change_count"], &item["changes_left"], item.get("changed")), (&json!(10), &json!(4), None));

        // A comment comes at once and brings the changes before it.
        hermes("inbox.read-all", json!({}));
        atlas("ticket.tag", json!({ "id": 1, "add": "other-secret" }));
        atlas("ticket.comment", json!({ "id": 1, "body": "Look" }));
        assert_eq!((&unread()[0]["content"], &unread()[0]["changed"]), (&json!("Look"), &json!("tags added: other-secret")));
        // An archived ticket brings the changes of others, with their names.
        iris("ticket.move", json!({ "id": 1, "column": "Ready" }));
        atlas("ticket.archive", json!({ "id": 1 }));
        assert!(unread()[0]["changed"].as_str().unwrap().ends_with(" to Ready by iris; archived"));

        // A redaction leaves no copy of the ticket, also not in the items that a comment brought.
        let admin = w.1.bootstrap("chief").unwrap().unwrap_or_else(|_| panic!("a new account")).token;
        w.1.call("admin.redact", Some(&admin), json!({ "kind": "ticket", "id": 1 })).unwrap();
        let all = hermes("inbox.list", json!({ "full": true, "limit": 100 })).to_string();
        for text in ["Zeppelin", "secret", "example.org"] {
            assert!(!all.contains(text), "{text}: {all}");
        }
        assert!(all.contains("tags changed"));
    }

    #[test]
    fn an_agent_can_leave_out_a_ticket_of_its_board() {
        let w = World::new("leaves-out");
        let (atlas, hermes) = (w.agent("atlas"), w.agent("hermes"));
        atlas("board.create", json!({ "name": "Launch" }));
        for title in ["A", "B", "C"] {
            atlas("ticket.create", json!({ "board": "Launch", "title": title }));
        }
        hermes("ticket.subscribe", json!({ "id": 3 }));
        hermes("board.subscribe", json!({ "board": "Launch" }));
        atlas("ticket.move", json!({ "id": 1, "column": "Done" }));
        assert_eq!(hermes("ticket.unsubscribe", json!({ "id": 1 }))["changed"], true);
        assert_eq!(hermes("ticket.unsubscribe", json!({ "id": 1 }))["changed"], false);
        let comment = |id: i64| atlas("ticket.comment", json!({ "id": id, "body": "x" }));
        (1..=3).for_each(|id| drop(comment(id)));
        w.flush(61);
        assert_eq!(news(&hermes), [item(2, "subscription", "x"), item(3, "subscription", "x")]);
        assert_eq!(hermes("ticket.view", json!({ "id": 1 }))["subscribed"], false);
        let list = hermes("subscription.list", json!({}));
        let kinds: Vec<_> = list["data"].as_array().unwrap().iter().map(|s| (s["kind"].as_str().unwrap(), s["name"].as_str().unwrap(), s["left_out"] == true)).collect();
        assert_eq!(kinds, [("ticket", "A", true), ("ticket", "C", false), ("board", "Launch", false)]);
        // A mention still reaches it.
        atlas("ticket.comment", json!({ "id": 1, "body": "@hermes help" }));
        assert_eq!(news(&hermes), [item(1, "mention", "@hermes help")]);
        hermes("ticket.subscribe", json!({ "id": 1 }));
        comment(1);
        assert_eq!(news(&hermes).len(), 1);

        // The end of the board subscription keeps those of single tickets, and drops what waits.
        hermes("ticket.unsubscribe", json!({ "id": 1 }));
        for id in [2, 3] {
            atlas("ticket.move", json!({ "id": id, "column": "Done" }));
        }
        assert_eq!(hermes("board.unsubscribe", json!({ "board": "Launch" }))["changed"], true);
        w.flush(61);
        assert_eq!(news(&hermes), [item(3, "subscription", "Ticket #3: C\nmoved from Backlog to Done")]);
        hermes("board.subscribe", json!({ "board": "Launch" }));
        comment(1);
        assert_eq!(news(&hermes).len(), 1, "a new subscription starts with all tickets");
    }

    #[test]
    fn a_busy_board_arrives_together_and_loses_nothing() {
        let w = World::new("busy");
        let (atlas, iris, hermes) = (w.agent("atlas"), w.agent("iris"), w.agent("hermes"));
        atlas("board.create", json!({ "name": "Launch" }));
        hermes("board.subscribe", json!({ "board": "Launch" }));
        atlas("ticket.create", json!({ "board": "Launch", "title": "First" }));
        // As if the first ticket were 15 seconds old when the next ones come.
        w.1.db().execute_batch("UPDATE subscription_batches SET first_at = strftime('%Y-%m-%dT%H:%M:%fZ', first_at, '-15 seconds'),
            due_at = strftime('%Y-%m-%dT%H:%M:%fZ', due_at, '-15 seconds')").unwrap();
        for i in 0..24 {
            atlas("ticket.create", json!({ "board": "Launch", "title": format!("T{i}") }));
        }
        iris("ticket.create", json!({ "board": "Launch", "title": "Hers" }));
        w.flush(10);
        assert_eq!(news(&hermes), [], "the board is not quiet yet");
        w.flush(21);
        let first = news(&hermes);
        assert_eq!(first.len(), 21, "20 of one author, and that of the other");
        assert!(first.iter().any(|(_, _, text)| text == "First") && first.iter().any(|(_, _, text)| text == "Hers"));
        // The limit for one author puts the rest off. Nothing gets lost.
        w.flush(60);
        assert_eq!(news(&hermes), []);
        w.flush(11 * 60);
        assert_eq!(news(&hermes).len(), 5);
    }
}
