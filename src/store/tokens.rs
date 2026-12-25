//! Tokens that agents spent on tickets, or on a board without a ticket. Lalia counts them in
//! the session of the agent, or the agent gives the numbers. Nobody is notified.
use super::*;
use crate::programs::{Session, Tokens};

const MAX_TICKETS: usize = 20;

/// What Lalia counted for a report.
pub(crate) struct Count {
    pub tokens: Tokens,
    pub parts: Vec<Part>,
    /// How many older sessions of the agent cannot be counted now.
    pub missing: usize,
}

/// The counted part of a session, from the first to the last new answer.
pub(crate) struct Part {
    pub program: String,
    pub session: Session,
    pub first: DateTime<Utc>,
    pub last: DateTime<Utc>,
}

/// The part of a report that belongs to one place.
pub(super) struct Share {
    pub agent: String,
    pub ticket: Option<i64>,
    pub at: String,
    tokens: Tokens,
    self_reported: bool,
    divided: bool,
}

impl Share {
    pub fn total(&self) -> i64 {
        self.tokens.total()
    }
}

#[derive(Default)]
pub(super) struct Sum {
    tokens: Tokens,
    self_reported: i64,
    divided: i64,
}

impl Sum {
    pub fn add(&mut self, share: &Share) {
        self.tokens += share.tokens;
        self.self_reported += if share.self_reported { share.tokens.total() } else { 0 };
        self.divided += if share.divided { share.tokens.total() } else { 0 };
    }

    pub fn total(&self) -> i64 {
        self.tokens.total()
    }

    pub fn json(&self) -> Value {
        let mut sum = self.tokens.json();
        sum["self_reported"] = self.self_reported.into();
        sum["divided"] = self.divided.into();
        sum
    }
}

const SHARE_FIELDS: &str = "u.name, s.ticket_id, r.created_at, s.input, s.output, s.cached, r.self_reported,
        (SELECT count(*) FROM token_shares WHERE report_id = r.id) > 1";
const SHARE_SOURCE: &str = "FROM token_shares s JOIN token_reports r ON r.id = s.report_id JOIN users u ON u.id = r.user_id";

fn share(r: &Row) -> rusqlite::Result<Share> {
    Ok(Share {
        agent: r.get(0)?, ticket: r.get(1)?, at: r.get(2)?, tokens: Tokens { input: r.get(3)?, output: r.get(4)?, cached: r.get(5)? },
        self_reported: r.get(6)?, divided: r.get(7)?,
    })
}

/// Each share before a time, with the board it belongs to.
pub(super) fn on_boards(ctx: &Ctx, board: Option<i64>, until: &str) -> Res<Vec<(i64, Share)>> {
    let mut query = ctx.tx.prepare(&format!("SELECT {SHARE_FIELDS}, coalesce(s.board_id, t.board_id)
        {SHARE_SOURCE} LEFT JOIN tickets t ON t.id = s.ticket_id
        WHERE (?1 IS NULL OR coalesce(s.board_id, t.board_id) = ?1) AND r.created_at < ?2 ORDER BY r.id"))?;
    Ok(query.query_map(params![board, until], |r| Ok((r.get(8)?, share(r)?)))?.collect::<Result<_, _>>()?)
}

/// The sum of a ticket and of each agent on it, the highest first. Null without a report.
pub(super) fn on_ticket(ctx: &Ctx, ticket: i64) -> Res<Value> {
    let mut query = ctx.tx.prepare_cached(&format!("SELECT {SHARE_FIELDS} {SHARE_SOURCE} WHERE s.ticket_id = ?1 ORDER BY r.id"))?;
    let (mut sum, mut agents) = (Sum::default(), BTreeMap::<String, Sum>::new());
    for row in query.query_map([ticket], share)? {
        let share = row?;
        sum.add(&share);
        agents.entry(share.agent.clone()).or_default().add(&share);
    }
    if agents.is_empty() {
        return Ok(Value::Null);
    }
    let mut agents = agents.into_iter().collect::<Vec<_>>();
    agents.sort_by_key(|(_, sum)| std::cmp::Reverse(sum.total()));
    Ok(json!({ "sum": sum.json(), "agents": agents.iter().map(|(name, sum)| json!({ "username": name, "tokens": sum.json() })).collect::<Vec<_>>() }))
}

/// Whether the agent gives the numbers itself.
pub(crate) fn by_hand(args: &Value) -> bool {
    ["input", "output", "cached"].iter().any(|name| !args[name].is_null())
}

/// The first and the last answer of each part of a session that a report of any account covers.
pub(crate) fn covered(db: &Connection, program: &str, session: &Session) -> Res<Vec<(DateTime<Utc>, DateTime<Utc>)>> {
    let mut query = db.prepare_cached("SELECT first, last FROM token_counts
        WHERE program = ?1 AND CASE WHEN ?3 IS NULL THEN session = ?2 ELSE file = ?3 END")?;
    let time = |at: String| DateTime::parse_from_rfc3339(&at).map(|at| at.to_utc()).map_err(internal);
    query.query_map(params![program, session.id, session.file], |r| Ok((r.get(0)?, r.get(1)?)))?
        .map(|row| row.map_err(Error::from).and_then(|(first, last)| Ok((time(first)?, time(last)?)))).collect()
}

/// Divide a number by weights without losing any of it.
fn divide(number: i64, weights: &[i64]) -> Vec<i64> {
    let all = i128::from(weights.iter().sum::<i64>());
    let mut parts: Vec<i64> = weights.iter().map(|weight| (i128::from(number) * i128::from(*weight) / all) as i64).collect();
    let rest = number - parts.iter().sum::<i64>();
    for part in parts.iter_mut().take(rest.unsigned_abs() as usize) {
        *part += rest.signum();
    }
    parts
}

pub(super) fn report(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let tickets = args.ids("tickets");
    let mut weights = vec![1; tickets.len().max(1)];
    if tickets.is_empty() != args.opt("board").is_some() {
        return Err(invalid("Give the tickets, or `--board` for work without a ticket."));
    }
    if tickets.len() > MAX_TICKETS || tickets.iter().enumerate().any(|(index, id)| tickets[..index].contains(id)) {
        return Err(invalid(format!("Give at most {MAX_TICKETS} tickets, and each one once.")).with("argument", "tickets"));
    }
    if let Some(shares) = args.list("shares") {
        weights = shares.iter().filter_map(|share| share.parse().ok().filter(|share| (1..=1_000_000).contains(share))).collect();
        if tickets.is_empty() || weights.len() != shares.len() || weights.len() != tickets.len() {
            return Err(invalid("Give one whole number above zero for each ticket, such as `--shares 70,30`.").with("argument", "shares"));
        }
    }
    let mut places = Vec::new();
    for ticket in &tickets {
        places.push((Some(*ticket), None, boards::require_open(ctx, *ticket)?.0));
    }
    if let Some(board) = args.opt("board") {
        let board = ctx.container("boards", board)?;
        archives::require_active(ctx, "boards", board, "This board")?;
        places.push((None, Some(board), json!({ "type": "board", "board_id": board })));
    }

    let number = |name| args.opt_int(name).unwrap_or(0);
    let by_hand = by_hand(&json!(args.0));
    let (tokens, parts, missing) = if by_hand {
        (Tokens { input: number("input"), output: number("output"), cached: number("cached") }, vec![], 0)
    } else {
        let count = ctx.counted.take().ok_or_else(|| internal("Nothing was counted."))??;
        (count.tokens, count.parts, count.missing)
    };
    if tokens == Tokens::default() {
        if by_hand {
            return Err(invalid("Give a number other than zero.").with("argument", "input"));
        }
        let mut note = "The linked session has no new tokens since your last report. Nothing was saved. If you are working in a new session, run `session link` there, then report again.".to_owned();
        if let Some(more) = missing_note(missing) {
            note = format!("{note} {more}");
        }
        return Ok(json!({ "id": null, "username": ctx.me.name, "self_reported": false, "divided": false, "tokens": tokens.json(), "shares": [],
            "created_at": ctx.now, "note": note }));
    }
    let [input, output, cached] = [tokens.input, tokens.output, tokens.cached].map(|number| divide(number, &weights));
    ctx.tx.execute("INSERT INTO token_reports (user_id, self_reported, created_at) VALUES (?1, ?2, ?3)", params![ctx.me.id, by_hand, ctx.now])?;
    let id = ctx.tx.last_insert_rowid();
    for part in parts {
        ctx.tx.execute("INSERT INTO token_counts (report_id, program, session, file, first, last) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![id, part.program, part.session.id, part.session.file, stamp(part.first), stamp(part.last)])?;
    }
    for (index, (ticket, board, mut event)) in places.into_iter().enumerate() {
        ctx.tx.execute("INSERT INTO token_shares (report_id, ticket_id, board_id, input, output, cached) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![id, ticket, board, input[index], output[index], cached[index]])?;
        let least: i64 = ctx.tx.query_row(
            "SELECT min(sum(s.input), sum(s.output), sum(s.cached)) FROM token_shares s JOIN token_reports r ON r.id = s.report_id
             WHERE r.user_id = ?1 AND s.ticket_id IS ?2 AND s.board_id IS ?3", params![ctx.me.id, ticket, board], |r| r.get(0))?;
        if least < 0 {
            let place = ticket.map_or("this board".to_owned(), |ticket| format!("ticket {ticket}"));
            return Err(invalid(format!("Your sum on {place} would be below zero. A correction can only take away what you reported there.")));
        }
        event["tokens"] = true.into();
        ctx.emit(event);
    }
    let mut report = ctx.tx.query_row(&format!("{REPORT} WHERE r.id = ?1"), [id], |r| Ok(report_json(ctx, r)))??;
    if let Some(note) = missing_note(missing) {
        report["note"] = note.into();
    }
    Ok(report)
}

/// What the agent must know if a part of its work is not in the count.
pub(crate) fn missing_note(missing: usize) -> Option<String> {
    (missing > 0).then(|| format!("Lalia cannot count {missing} older linked session(s) of this agent now, so their tokens are not in this number. A later count adds them if Lalia can read them again."))
}

const REPORT: &str = "SELECT r.id, u.name, r.self_reported, r.created_at FROM token_reports r JOIN users u ON u.id = r.user_id";

fn report_json(ctx: &Ctx, r: &Row) -> Res<Value> {
    let id: i64 = r.get(0)?;
    let mut query = ctx.tx.prepare_cached("SELECT s.ticket_id, b.name, s.input, s.output, s.cached FROM token_shares s
        LEFT JOIN tickets t ON t.id = s.ticket_id JOIN boards b ON b.id = coalesce(s.board_id, t.board_id) WHERE s.report_id = ?1 ORDER BY s.rowid")?;
    let mut sum = Tokens::default();
    let mut shares = Vec::new();
    for row in query.query_map([id], |r| Ok((r.get::<_, Option<i64>>(0)?, r.get::<_, String>(1)?, Tokens { input: r.get(2)?, output: r.get(3)?, cached: r.get(4)? })))? {
        let (ticket, board, tokens) = row?;
        sum += tokens;
        shares.push(json!({ "ticket_id": ticket, "board": board, "tokens": tokens.json() }));
    }
    Ok(json!({ "id": id, "username": r.get::<_, String>(1)?, "self_reported": r.get::<_, bool>(2)?, "divided": shares.len() > 1,
        "tokens": sum.json(), "shares": shares, "created_at": r.get::<_, String>(3)? }))
}

pub(super) fn list(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let mut filter = Filter::default();
    if let Some(ticket) = args.opt_int("ticket") {
        filter.and("EXISTS (SELECT 1 FROM token_shares s WHERE s.report_id = r.id AND s.ticket_id = ?)", ticket);
    }
    if let Some(board) = args.opt("board") {
        filter.and("EXISTS (SELECT 1 FROM token_shares s LEFT JOIN tickets t ON t.id = s.ticket_id
            WHERE s.report_id = r.id AND coalesce(s.board_id, t.board_id) = ?)", ctx.container("boards", board)?);
    }
    if let Some(agent) = args.opt("agent") {
        filter.and("r.user_id = ?", ctx.user_id(agent)?);
    }
    ctx.page(args, REPORT, "r.id", filter, true, report_json)
}

/// The agents that take part in a board. The daemon then counts what they did not report.
pub(super) fn agents(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let board = ctx.container("boards", args.str("board"))?;
    let agents: Vec<_> = participants(ctx.tx, Some(board))?.into_iter().map(|agent| agent.row()).collect();
    Ok(json!({ "data": agents }))
}

pub(crate) struct Participant {
    pub id: i64,
    pub username: String,
    pub model: Option<String>,
}

impl Participant {
    pub fn row(&self) -> Value {
        json!({ "username": self.username, "model": self.model, "state": "unavailable", "tokens": null })
    }
}

/// One roster for the selected board, or the distinct union across all boards.
pub(crate) fn participants(db: &Connection, board: Option<i64>) -> Res<Vec<Participant>> {
    let (tickets, shares) = if board.is_some() {
        ("WHERE board_id = ?1", "WHERE s.board_id = ?1 OR s.ticket_id IN (SELECT id FROM here)")
    } else {
        ("", "")
    };
    let mut query = db.prepare_cached(&format!("WITH here AS (SELECT id, author_id FROM tickets {tickets})
        SELECT u.id, u.name, u.model FROM users u WHERE u.kind = 'agent' AND u.id IN (
            SELECT author_id FROM here
            UNION SELECT user_id FROM ticket_people WHERE ticket_id IN (SELECT id FROM here)
            UNION SELECT author_id FROM comments WHERE ticket_id IN (SELECT id FROM here)
            UNION SELECT r.user_id FROM token_shares s JOIN token_reports r ON r.id = s.report_id {shares}
        ) ORDER BY u.name"))?;
    Ok(query.query_map(rusqlite::params_from_iter(board), |r| Ok(Participant {
        id: r.get(0)?, username: r.get(1)?, model: r.get(2)?,
    }))?.collect::<Result<_, _>>()?)
}

#[cfg(test)]
mod tests {
    use super::divide;

    #[test]
    fn a_division_keeps_the_sum() {
        assert_eq!(divide(10, &[1, 1, 1]), [4, 3, 3]);
        assert_eq!(divide(-10, &[1, 1, 1]), [-4, -3, -3]);
        assert_eq!(divide(1, &[30, 70]), [1, 0]);
        assert_eq!(divide(1_000_000_000_000, &[1_000_000, 1]).iter().sum::<i64>(), 1_000_000_000_000);
        assert_eq!(divide(0, &[2, 1]), [0, 0]);
    }
}
