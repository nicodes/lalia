//! Board analytics replays recorded ticket history in one transaction.
mod history;
mod report;
mod tokens;

use super::*;
use chrono::{Datelike, Days, MappedLocalTime, Months, NaiveDate, TimeZone, Timelike};
use chrono_tz::Tz;
use std::collections::{BTreeMap, BTreeSet};

type Time = DateTime<Utc>;

fn time(value: &str) -> Res<Time> {
    DateTime::parse_from_rfc3339(value).map(|t| t.to_utc()).map_err(internal)
}

fn seconds(milliseconds: i64) -> f64 {
    milliseconds as f64 / 1000.0
}

struct Period {
    since: Time,
    until: Time,
}

impl Period {
    fn contains(&self, at: Time) -> bool {
        self.since <= at && at < self.until
    }

    fn overlaps(&self, start: Time, end: Time) -> bool {
        start < self.until && end > self.since && start < end
    }
}

#[derive(Default)]
struct Filter<'a> {
    agents: Vec<&'a str>,
    models: Vec<&'a str>,
    tags: Vec<&'a str>,
}

impl Filter<'_> {
    fn by_person(&self) -> bool {
        !self.agents.is_empty() || !self.models.is_empty()
    }

    fn matches(&self, agent: &str, model: Option<&str>) -> bool {
        (self.agents.is_empty() || self.agents.iter().any(|name| name.eq_ignore_ascii_case(agent)))
            && (self.models.is_empty() || model.is_some_and(|model| self.models.contains(&model)))
    }
}

struct Options<'a> {
    period: Period,
    filter: Filter<'a>,
    work: Option<i64>,
    review: Option<i64>,
    detailed: bool,
    interval: Option<&'a str>,
    timezone: Tz,
    portfolio: bool,
}

struct Board {
    id: i64,
    name: String,
    archived_at: Option<String>,
}

fn selected_boards(ctx: &Ctx, board: Option<i64>) -> Res<Vec<Board>> {
    let mut query = ctx.tx.prepare(
        "SELECT id, name, archived_at FROM boards WHERE ?1 IS NULL OR id = ?1 ORDER BY id",
    )?;
    Ok(query.query_map([board], |r| Ok(Board { id: r.get(0)?, name: r.get(1)?, archived_at: r.get(2)? }))?
        .collect::<Result<_, _>>()?)
}

fn first_activity(ctx: &Ctx, board: Option<i64>) -> Res<Option<String>> {
    let first = if let Some(board) = board {
        ctx.tx.query_row(
            "SELECT coalesce((SELECT min(created_at) FROM tickets WHERE board_id = ?1), created_at)
             FROM boards WHERE id = ?1",
            [board], |r| r.get(0),
        )?
    } else {
        ctx.tx.query_row(
            "SELECT coalesce(min(at), (SELECT min(created_at) FROM boards)) FROM (
                 SELECT min(created_at) AS at FROM tickets
                 UNION ALL
                 SELECT min(r.created_at) FROM token_reports r
                 WHERE EXISTS (SELECT 1 FROM token_shares s WHERE s.report_id = r.id)
             )",
            [], |r| r.get(0),
        )?
    };
    Ok(first)
}

fn options<'a>(ctx: &Ctx, args: &'a Args, board: Option<i64>) -> Res<Options<'a>> {
    let drilldown = args.opt("drilldown");
    if args.flag("unreported") && drilldown.is_some() {
        return Err(invalid("Use `unreported` without `drilldown`.").with("argument", "unreported"));
    }
    if drilldown.is_none() && (args.opt_int("after_id").is_some() || args.opt_int("limit").is_some()) {
        return Err(invalid("Use `after_id` and `limit` with `drilldown`."));
    }
    // The store records milliseconds. Include events at the current millisecond in the default window.
    let now = time(&ctx.now)? + TimeDelta::milliseconds(1);
    let until = args.opt("until").map(time).transpose()?.unwrap_or(now).min(now);
    let since = match args.opt("since") {
        Some(since) => time(since)?,
        None => first_activity(ctx, board)?.as_deref().map(time).transpose()?.unwrap_or(until).min(until),
    };
    if since > until || (since == until && args.opt("since").is_some() && drilldown.is_none()) {
        return Err(invalid("The start of the period must be before its end.").with("argument", "since"));
    }
    Ok(Options {
        period: Period { since, until },
        filter: Filter {
            agents: args.list("agents").unwrap_or_default(),
            models: args.list("models").unwrap_or_default(),
            tags: args.list("tags").unwrap_or_default(),
        },
        work: board.zip(args.opt("work_column")).map(|(id, name)| boards::find_column(ctx, id, name)).transpose()?,
        review: board.zip(args.opt("review_column")).map(|(id, name)| boards::find_column(ctx, id, name)).transpose()?,
        detailed: args.flag("full") || args.flag("unreported") || drilldown.is_some(),
        interval: args.opt("interval"),
        timezone: args.opt("timezone").map_or(Ok(Tz::UTC), |name| {
            Tz::from_str_insensitive(name).map_err(|_| invalid(format!("There is no time zone `{name}`. Use a name such as America/Los_Angeles or UTC.")).with("argument", "timezone"))
        })?,
        portfolio: board.is_none(),
    })
}

pub(super) fn stats(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let board_id = args.opt("board").map(|name| ctx.container("boards", name)).transpose()?;
    let options = options(ctx, args, board_id)?;
    let boards = selected_boards(ctx, board_id)?;
    let status = history::StatusHistory::load(ctx)?;
    let mut histories = Vec::with_capacity(boards.len());
    let mut board_columns = Vec::with_capacity(boards.len());
    for board in &boards {
        let tickets = history::load_tickets(ctx, board.id, &options)?;
        board_columns.push(history::Columns::load(ctx, board.id, &tickets, &status, options.portfolio)?);
        histories.push(tickets);
    }
    let people = if options.detailed || options.filter.by_person() { history::People::load(ctx)? } else { history::People::default() };
    let columns = board_columns.iter().flat_map(|columns| &columns.list).collect();
    let mut report = report::Report::new(&options, columns, &people, args)?;
    let spends = options.detailed && args.opt("drilldown").is_none();
    let mut spent = tokens::Tickets::default();
    let mut rows = Vec::new();
    // Each board replays local column indexes. The report uses one list of all columns.
    let mut offset = 0;
    for ((board, columns), tickets) in boards.iter().zip(&board_columns).zip(histories) {
        let mut summary = (options.portfolio && options.detailed).then(|| report::Summary::new(&format!("board:{}", board.id)));
        for ticket in tickets {
            if spends {
                spent.tags.insert(ticket.id, ticket.tags(options.period.until));
            }
            if let Some(facts) = history::replay(ticket, &options, columns, &people, &status) {
                if spends && !facts.closures.is_empty() {
                    spent.finished.insert(facts.id);
                }
                report.add(facts, offset, summary.as_mut());
            }
        }
        if let Some(mut summary) = summary {
            rows.push(json!({
                "id": board.id, "name": board.name, "archived_at": board.archived_at,
                "ticket_count": summary.ticket_count, "summary": summary.json(),
            }));
        }
        offset += columns.list.len();
    }
    let name = if options.portfolio { "All boards" } else { &boards[0].name };
    let mut result = report.finish(board_id, name, rows)?;
    if spends {
        tokens::add(ctx, board_id, &options, &people, &spent, &mut result)?;
    }
    Ok(result)
}

pub(super) fn ticket_column_times(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let ticket = history::load_ticket(ctx, args.id())?;
    let status = history::StatusHistory::load(ctx)?;
    let columns = history::Columns::load(ctx, ticket.board_id, std::slice::from_ref(&ticket), &status, false)?;
    let as_of = time(&ctx.now)?;
    let options = Options {
        period: Period { since: ticket.created.min(as_of), until: as_of + TimeDelta::milliseconds(1) },
        filter: Filter::default(), work: None, review: None, detailed: true,
        interval: None, timezone: Tz::UTC, portfolio: false,
    };
    let mut totals = vec![0; columns.list.len()];
    let mut active = None;
    if let Some(facts) = history::replay(ticket, &options, &columns, &history::People::default(), &status) {
        for interval in facts.intervals.iter().filter(|interval| interval.open) {
            // Replay includes events at as_of. The duration ends at the exact response time.
            totals[interval.column] += (interval.end.min(as_of) - interval.start).num_milliseconds().max(0);
        }
        active = facts.waiting.filter(|waiting| waiting.open).map(|waiting| waiting.column);
    }
    let mut order: Vec<_> = columns.list.iter().enumerate().collect();
    let current = order.partition_point(|(_, column)| column.position.is_some());
    order[current..].sort_unstable_by(|(_, a), (_, b)| (&a.name, &a.key).cmp(&(&b.name, &b.key)));
    let rows: Vec<_> = order.into_iter().filter_map(|(index, column)| {
        let active = active == Some(index);
        (active || totals[index] > 0).then(|| json!({ "key": column.key, "column_id": column.id.or(column.historical_id),
            "name": column.name, "seconds": seconds(totals[index]), "active": active }))
    }).collect();
    Ok(json!({ "ticket_id": args.id(), "as_of": ctx.now, "columns": rows }))
}

#[cfg(test)]
mod tests;
