//! One short text that a channel shows to each agent that joins it. It notifies nobody.
use super::*;

const NOTICE: &str = "SELECT n.id, n.body, u.name, n.created_at, n.redacted_at FROM channel_notices n JOIN users u ON u.id = n.author_id";
const MAX: usize = 500;

fn notice_json(r: &Row) -> rusqlite::Result<Value> {
    Ok(json!({ "id": r.get::<_, i64>(0)?, "body": r.get::<_, Option<String>>(1)?, "author": r.get::<_, String>(2)?,
        "created_at": r.get::<_, String>(3)?, "redacted_at": r.get::<_, Option<String>>(4)? }))
}

/// The notice of a channel, or null if the newest one was removed or redacted.
pub(super) fn current(tx: &Connection, channel: i64) -> Res<Value> {
    let newest = tx.prepare_cached(&format!("{NOTICE} WHERE n.channel_id = ?1 ORDER BY n.id DESC LIMIT 1"))?
        .query_row([channel], notice_json).optional()?;
    Ok(newest.filter(|notice| notice["body"].is_string() && notice["redacted_at"].is_null()).unwrap_or_default())
}

pub(super) fn set(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let channel = ctx.container("channels", args.str("channel"))?;
    archives::require_active(ctx, "channels", channel, "This channel")?;
    let body = args.opt("text").map(str::trim);
    if body.is_some() == args.flag("clear") {
        return Err(invalid("Give either the text of the notice or --clear."));
    }
    if body.is_some_and(|body| body.is_empty() || body.chars().count() > MAX) {
        return Err(invalid(format!("A notice has 1 to {MAX} characters.")).with("argument", "text"));
    }
    let member = messages::built_in(ctx, channel)? || ctx.tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM channel_members WHERE channel_id = ?1 AND user_id = ?2)", [channel, ctx.me.id], |r| r.get(0))?;
    if !member {
        return Err(Error::new("FORBIDDEN", "Only a member can change the notice. Use `channel join` first."));
    }
    if current(ctx.tx, channel)?["body"].as_str() != body {
        ctx.tx.execute("INSERT INTO channel_notices (channel_id, author_id, body, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![channel, ctx.me.id, body, ctx.now])?;
        ctx.emit(json!({ "type": "channels" }));
    }
    messages::load_channel(ctx, channel)
}

pub(super) fn history(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let mut filter = Filter::default();
    filter.and("n.channel_id = ?", ctx.container("channels", args.str("channel"))?);
    ctx.page(args, NOTICE, "n.id", filter, true, |_, r| Ok(notice_json(r)?))
}

pub(super) fn redact(ctx: &mut Ctx, id: i64) -> Res<Value> {
    if ctx.tx.execute("UPDATE channel_notices SET body = ?1, redacted_at = coalesce(redacted_at, ?2) WHERE id = ?3", params![search::ERASED, ctx.now, id])? == 0 {
        return Err(not_found(format!("The notice {id}")));
    }
    search::erase_copies(ctx.tx, "notice", id, &ctx.now)?;
    ctx.emit(json!({ "type": "channels" }));
    ctx.scrub = true;
    Ok(json!({ "kind": "notice", "id": id, "files_redacted": 0, "notifications_redacted": 0, "erased_from_disk": false }))
}

impl Store {
    /// What a new agent sees when it registers.
    pub(crate) fn general_notice(&self) -> Res<Value> {
        let db = self.db();
        let general = db.query_row("SELECT id FROM channels WHERE created_by IS NULL", [], |r| r.get(0))?;
        current(&db, general)
    }
}
