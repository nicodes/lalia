//! Board analytics replays the board's recorded history in one read transaction.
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
}

pub(super) fn stats(ctx: &mut Ctx, args: &Args) -> Res<Value> {
    let board_id = ctx.container("boards", args.str("board"))?;
    let (board, board_created, first_ticket): (String, String, Option<String>) = ctx.tx.query_row(
        "SELECT name, created_at, (SELECT min(created_at) FROM tickets WHERE board_id = boards.id)
         FROM boards WHERE id = ?1",
        [board_id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    let drilldown = args.opt("drilldown");
    if drilldown.is_none() && (args.opt_int("after_id").is_some() || args.opt_int("limit").is_some()) {
        return Err(invalid("Use `after_id` and `limit` with `drilldown`."));
    }
    // The store records milliseconds. Include events at the current millisecond in the default window.
    let now = time(&ctx.now)? + TimeDelta::milliseconds(1);
    let until = args.opt("until").map(time).transpose()?.unwrap_or(now).min(now);
    let since = args.opt("since").map(time).transpose()?
        .unwrap_or(time(first_ticket.as_deref().unwrap_or(&board_created))?.min(until));
    if since > until || (since == until && args.opt("since").is_some() && drilldown.is_none()) {
        return Err(invalid("The start of the period must be before its end.").with("argument", "since"));
    }
    let options = Options {
        period: Period { since, until },
        filter: Filter {
            agents: args.list("agents").unwrap_or_default(),
            models: args.list("models").unwrap_or_default(),
            tags: args.list("tags").unwrap_or_default(),
        },
        work: args.opt("work_column").map(|name| boards::find_column(ctx, board_id, name)).transpose()?,
        review: args.opt("review_column").map(|name| boards::find_column(ctx, board_id, name)).transpose()?,
        detailed: args.flag("full") || drilldown.is_some(),
        interval: args.opt("interval"),
        timezone: args.opt("timezone").map_or(Ok(Tz::UTC), |name| {
            Tz::from_str_insensitive(name).map_err(|_| invalid(format!("There is no time zone `{name}`. Use a name such as America/Los_Angeles or UTC.")).with("argument", "timezone"))
        })?,
    };
    let status = history::StatusHistory::load(ctx)?;
    let tickets = history::load_tickets(ctx, board_id, &options)?;
    let columns = history::Columns::load(ctx, board_id, &tickets, &status)?;
    let people = if options.detailed || options.filter.by_person() { history::People::load(ctx)? } else { history::People::default() };
    let mut report = report::Report::new(&options, &columns, &people, drilldown, args.opt_int("after_id"), args.opt_int("limit"))?;
    let spends = options.detailed && drilldown.is_none();
    let mut spent = tokens::Tickets::default();
    for ticket in tickets {
        if spends {
            spent.tags.insert(ticket.id, ticket.tags(options.period.until));
        }
        if let Some(facts) = history::replay(ticket, &options, &columns, &people, &status) {
            if !facts.closures.is_empty() {
                spent.finished.insert(facts.id);
            }
            report.add(facts);
        }
    }
    let mut result = report.finish(board_id, board)?;
    if spends {
        tokens::add(ctx, board_id, &options, &people, &spent, &mut result)?;
    }
    Ok(result)
}

#[cfg(test)]
mod tests;
