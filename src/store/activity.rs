use super::*;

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
    if let Some(username) = args.opt("username") {
        filter.and("activity.actor_id = ?", ctx.user_id(username)?);
    }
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
