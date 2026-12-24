//! What agents reported for the selected boards, by the time of each report.
use super::*;
use crate::store::tokens::{Sum, on_boards};

const MAX_TICKETS: usize = 50;

/// What the report about tokens needs to know about a ticket.
#[derive(Default)]
pub(super) struct Tickets {
    pub tags: HashMap<i64, Vec<String>>,
    /// Tickets that were finished in the period.
    pub finished: BTreeSet<i64>,
}

pub(super) fn add(ctx: &Ctx, board: Option<i64>, options: &Options, people: &history::People, tickets: &Tickets, report: &mut Value) -> Res<()> {
    let (mut sum, mut no_ticket) = (Sum::default(), Sum::default());
    let mut by_board = BTreeMap::<i64, Sum>::new();
    let mut by_ticket = BTreeMap::<i64, Sum>::new();
    let mut by_agent = BTreeMap::<(String, Option<String>), Sum>::new();
    let mut by_model = BTreeMap::<String, Sum>::new();
    let mut by_tag = BTreeMap::<String, Sum>::new();
    let mut finished = BTreeMap::<String, BTreeMap<i64, i64>>::new();
    let mut points = report["series"].as_array_mut().map(std::mem::take).unwrap_or_default();
    let mut totals = vec![0; points.len()];
    for (board_id, share) in on_boards(ctx, board, &stamp(options.period.until))? {
        let at = time(&share.at)?;
        let model = people.get(&share.agent).and_then(|person| person.model_at(at));
        let tags = share.ticket.and_then(|id| tickets.tags.get(&id)).map_or(&[][..], Vec::as_slice);
        if !options.filter.matches(&share.agent, model)
            || (!options.filter.tags.is_empty() && !tags.iter().any(|tag| options.filter.tags.contains(&tag.as_str())))
        {
            continue;
        }
        if let Some(ticket) = share.ticket.filter(|id| tickets.finished.contains(id)) && let Some(model) = model {
            *finished.entry(model.into()).or_default().entry(ticket).or_default() += share.total();
        }
        if !options.period.contains(at) {
            continue;
        }
        sum.add(&share);
        if options.portfolio {
            by_board.entry(board_id).or_default().add(&share);
        }
        match share.ticket {
            Some(ticket) => by_ticket.entry(ticket).or_default().add(&share),
            None => no_ticket.add(&share),
        }
        by_agent.entry((share.agent.clone(), model.map(str::to_owned))).or_default().add(&share);
        if let Some(model) = model {
            by_model.entry(model.into()).or_default().add(&share);
        }
        for tag in tags {
            by_tag.entry(tag.clone()).or_default().add(&share);
        }
        if let Some(index) = points.iter().position(|point| point["until"].as_str().is_some_and(|until| share.at.as_str() < until)) {
            totals[index] += share.total();
        }
    }
    for (point, total) in points.iter_mut().zip(totals) {
        point["tokens"] = total.into();
    }
    report["series"] = points.into();
    if let Some(boards) = report.get_mut("boards").and_then(Value::as_array_mut) {
        for row in boards {
            let id = row["id"].as_i64().expect("board rows have an ID");
            row["tokens"] = by_board.remove(&id).unwrap_or_default().json();
        }
    }

    let mut title = ctx.tx.prepare("SELECT title FROM tickets WHERE id = ?1")?;
    let rows = highest(by_ticket).into_iter().take(MAX_TICKETS).map(|(id, sum)| {
        Ok(json!({ "id": id, "title": title.query_row([id], |r| r.get::<_, String>(0))?, "tokens": sum.json() }))
    }).collect::<Res<Vec<_>>>()?;
    // A model can have reports on finished tickets from before the period only.
    for model in finished.keys() {
        by_model.entry(model.clone()).or_default();
    }
    report["tokens"] = json!({
        "sum": sum.json(), "no_ticket": no_ticket.json(), "tickets": rows,
        "agents": highest(by_agent).into_iter().map(|((name, model), sum)| json!({ "username": name, "model": model, "tokens": sum.json() })).collect::<Vec<_>>(),
        "models": highest(by_model).into_iter().map(|(name, sum)| {
            let mut spent = finished.remove(&name).unwrap_or_default().into_values().collect::<Vec<_>>();
            spent.sort_unstable();
            let n = spent.len();
            let median = (n > 0).then(|| (spent[(n - 1) / 2] + spent[n / 2]) / 2);
            json!({ "name": name, "tokens": sum.json(), "finished_tickets": n, "median_per_finished_ticket": median })
        }).collect::<Vec<_>>(),
        "tags": highest(by_tag).into_iter().map(|(name, sum)| json!({ "name": name, "tokens": sum.json() })).collect::<Vec<_>>(),
    });
    Ok(())
}

fn highest<K: Ord>(sums: BTreeMap<K, Sum>) -> Vec<(K, Sum)> {
    let mut sums = sums.into_iter().collect::<Vec<_>>();
    sums.sort_by_key(|(_, sum)| std::cmp::Reverse(sum.total()));
    sums
}
