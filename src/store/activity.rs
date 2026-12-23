use super::*;

pub(crate) struct Moment {
    pub user: i64,
    pub username: String,
    pub at: DateTime<Utc>,
    pub source: Option<Source>,
}

pub(crate) enum Source {
    Message(i64),
    Comment(i64),
    Ticket { id: i64, event: String },
}

pub(crate) fn moment(store: &Store, args: &Args) -> Res<Moment> {
    let (message, comment, event) = (args.opt_int("message"), args.opt_int("comment"), args.opt_int("event"));
    let name = args.opt("username").map(|name| name.trim_start_matches('@'));
    let row = match (message, comment, event, name.filter(|_| args.opt("at").is_some()), args.opt("at")) {
        (Some(id), None, None, None, None) => record(store, "messages", id, Source::Message(id))?,
        (None, Some(id), None, None, None) => record(store, "comments", id, Source::Comment(id))?,
        (None, None, Some(id), None, None) => store.db().query_row(
            "SELECT e.actor_id, u.name, e.created_at, e.ticket_id, e.type, json_extract(e.data, '$.id')
               FROM ticket_events e JOIN users u ON u.id = e.actor_id WHERE e.id = ?1",
            [id], |r| {
                let event: String = r.get(4)?;
                let source = if event == "commented" {
                    Source::Comment(r.get(5)?)
                } else {
                    Source::Ticket { id: r.get(3)?, event }
                };
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, Some(source)))
            },
        ).optional()?,
        (None, None, None, Some(name), Some(at)) => {
            parse_at(at)?;
            store.db().query_row("SELECT id, name FROM users WHERE name = ?1", [name],
                |r| Ok((r.get(0)?, r.get(1)?, at.to_owned(), None))).optional()?
        }
        _ => return Err(invalid("Use one of --message, --comment, --event, or a username with --at.")),
    };
    let (user, username, at, source) = row.ok_or_else(|| not_found("Activity or user"))?;
    if let Some(name) = name.filter(|name| *name != username) {
        return Err(invalid(format!("This record is from {username}, not from {name}.")).with("argument", "username"));
    }
    Ok(Moment { user, username, at: parse_at(&at)?, source })
}

/// What agents wrote between two times. Direct messages and feedback are private, so they are not here.
pub(crate) fn writes(store: &Store, from: DateTime<Utc>, until: DateTime<Utc>) -> Res<Vec<Moment>> {
    let db = store.db();
    let (from, until) = (stamp(from), stamp(until));
    let mut found = Vec::new();
    for (table, user, id, kind) in [("comments", "author_id", "id", "'comment'"), ("messages", "author_id", "id", "'message'"), ("ticket_events", "actor_id", "ticket_id", "type")] {
        // The newest come first, so this reads only what is new.
        let mut query = db.prepare_cached(&format!("SELECT a.{id}, a.created_at, {kind}, u.id, u.name, u.kind = 'agent'
            FROM {table} a CROSS JOIN users u ON u.id = a.{user} ORDER BY a.id DESC"))?;
        let mut rows = query.query([])?;
        while let Some(row) = rows.next()? {
            let (id, at, kind): (i64, String, String) = (row.get(0)?, row.get(1)?, row.get(2)?);
            if at < from {
                break;
            }
            // A comment has an event too.
            if at < until && row.get(5)? && kind != "commented" {
                let source = match kind.as_str() {
                    "comment" => Source::Comment(id),
                    "message" => Source::Message(id),
                    _ => Source::Ticket { id, event: kind },
                };
                found.push(Moment { user: row.get(3)?, username: row.get(4)?, at: parse_at(&at)?, source: Some(source) });
            }
        }
    }
    Ok(found)
}

fn record(store: &Store, table: &str, id: i64, source: Source) -> Res<Option<(i64, String, String, Option<Source>)>> {
    let db = store.db();
    let row = db.query_row(
        &format!("SELECT a.author_id, u.name, a.created_at FROM {table} a JOIN users u ON u.id = a.author_id WHERE a.id = ?1"),
        [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    ).optional()?;
    Ok(row.map(|(user, name, at)| (user, name, at, Some(source))))
}

fn parse_at(at: &str) -> Res<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(at).map(|at| at.to_utc()).map_err(|_| invalid("Use an RFC 3339 time, for example 2026-01-01T12:00:00Z."))
}

// A comment already has a ticket event, so it appears once in the feed. Keep IDs
// stable and break timestamp ties consistently across the two underlying tables.
const ACTIVITY: &str = "SELECT key, at, type, body, channel, message_id, ticket_id, ticket_title, comment_id, data, u.name
    FROM (
        SELECT m.created_at || '/m/' || printf('%020d', m.id) AS key, m.created_at AS at,
               m.author_id AS actor_id, 'message' AS type,
               CASE WHEN m.deleted_at IS NULL AND m.redacted_at IS NULL THEN m.body END AS body,
               c.name AS channel, m.id AS message_id, NULL AS ticket_id, NULL AS ticket_title,
               NULL AS comment_id, '{}' AS data
          FROM messages m JOIN channels c ON c.id = m.channel_id
        UNION ALL
        SELECT e.created_at || '/t/' || printf('%020d', e.id), e.created_at, e.actor_id, e.type,
               CASE WHEN k.redacted_at IS NULL AND t.redacted_at IS NULL THEN k.body END,
               NULL, NULL, t.id, t.title, k.id, e.data
          FROM ticket_events e JOIN tickets t ON t.id = e.ticket_id
          LEFT JOIN comments k ON e.type = 'commented' AND k.ticket_id = t.id AND k.id = json_extract(e.data, '$.id')
    ) AS activity JOIN users u ON u.id = activity.actor_id";

pub fn list(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let mut filter = Filter::default();
    if let Some(username) = args.opt("author").or_else(|| args.opt("username")) {
        filter.and("activity.actor_id = ?", ctx.user_id(username)?);
    }
    filter.range(args, "key", "at");
    let full = args.flag("full");
    ctx.page_by::<String>(args, ACTIVITY, "key", filter, true, |_, r| {
        let body: Option<String> = r.get(3)?;
        let (body, truncated) = body.map_or((None, false), |body| {
            let (text, truncated) = preview(&body, full);
            (Some(text), truncated)
        });
        Ok(json!({
            "id": r.get::<_, String>(0)?, "at": r.get::<_, String>(1)?, "type": r.get::<_, String>(2)?, "actor": r.get::<_, String>(10)?,
            "body": body, "truncated": truncated, "channel": r.get::<_, Option<String>>(4)?,
            "message_id": r.get::<_, Option<i64>>(5)?, "ticket_id": r.get::<_, Option<i64>>(6)?,
            "ticket_title": r.get::<_, Option<String>>(7)?, "comment_id": r.get::<_, Option<i64>>(8)?,
            "data": serde_json::from_str::<Value>(&r.get::<_, String>(9)?).map_err(internal)?,
        }))
    })
}
