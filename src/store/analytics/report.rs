use super::*;
use history::{ColumnIndex, Columns, Facts, Metric, People};

const MIN_TREND_TICKETS: usize = 5;
const MAX_POINTS: usize = 200;

struct Drilldown<'a> {
    key: Option<&'a str>,
    after: i64,
    limit: usize,
    ids: Vec<i64>,
}

impl Drilldown<'_> {
    fn add(&mut self, key: &str, ticket: i64) {
        if self.key == Some(key) && ticket > self.after && self.ids.len() <= self.limit {
            self.ids.push(ticket);
        }
    }
}

struct Measure {
    key: String,
    last: Option<i64>,
    tickets: usize,
    count: usize,
    durations: Vec<i64>,
}

impl Measure {
    fn new(key: String) -> Self {
        Self { key, last: None, tickets: 0, count: 0, durations: Vec::new() }
    }

    // Tickets arrive in ID order. A metric keeps one drilldown ID per ticket even
    // when several observations (comments, reviewers or assignees) contributed.
    fn add(&mut self, ticket: i64, drilldown: &mut Drilldown) -> bool {
        if self.last == Some(ticket) {
            return false;
        }
        self.last = Some(ticket);
        self.tickets += 1;
        drilldown.add(&self.key, ticket);
        true
    }

    fn count(&mut self, ticket: i64, drilldown: &mut Drilldown, multiple: bool) {
        if self.add(ticket, drilldown) || multiple {
            self.count += 1;
        }
    }

    fn sample(&mut self, ticket: i64, drilldown: &mut Drilldown, milliseconds: i64) {
        self.add(ticket, drilldown);
        self.durations.push(milliseconds);
    }

    fn count_json(&self) -> Value {
        json!({ "key": self.key, "count": self.count, "tickets": self.tickets })
    }

    fn duration_json(&mut self) -> (Value, Option<f64>) {
        self.durations.sort_unstable();
        let n = self.durations.len();
        let median = (n > 0).then(|| (seconds(self.durations[(n - 1) / 2]) + seconds(self.durations[n / 2])) / 2.0);
        let p90 = (n > 0).then(|| seconds(self.durations[(n * 9).div_ceil(10) - 1]));
        (json!({
            "key": self.key, "tickets": self.tickets, "samples": n, "median_seconds": median,
            "p90_seconds": p90, "max_seconds": self.durations.last().copied().map(seconds),
        }), median)
    }
}

struct Summary {
    created: Measure,
    finished: Measure,
    open: Measure,
    rework: Measure,
    cycle: Measure,
    work: Measure,
}

impl Summary {
    fn new(key: &str) -> Self {
        Self {
            created: Measure::new(format!("{key}:created")),
            finished: Measure::new(format!("{key}:finished")),
            open: Measure::new(format!("{key}:open")),
            rework: Measure::new(format!("{key}:rework_tickets")),
            cycle: Measure::new(format!("{key}:creation_to_finished")),
            work: Measure::new(format!("{key}:work_start_to_finished")),
        }
    }

    fn add(&mut self, facts: &Facts, period: &Period, open: bool, drilldown: &mut Drilldown) {
        if period.contains(facts.created) {
            self.created.count(facts.id, drilldown, false);
        }
        if let Some(finish) = &facts.finish && period.contains(finish.at) {
            self.finished.count(facts.id, drilldown, false);
            self.cycle.sample(facts.id, drilldown, (finish.at - facts.created).num_milliseconds());
            if let Some(ms) = finish.work_ms {
                self.work.sample(facts.id, drilldown, ms);
            }
        }
        if open {
            self.open.count(facts.id, drilldown, false);
        }
        if facts.rework {
            self.rework.count(facts.id, drilldown, false);
        }
    }

    fn json(&mut self, finished: bool) -> Value {
        json!({
            "created": self.created.count_json(), "open": self.open.count_json(), "rework_tickets": self.rework.count_json(),
            "finished": finished.then(|| self.finished.count_json()),
            "creation_to_finished": finished.then(|| self.cycle.duration_json().0),
            "work_start_to_finished": finished.then(|| self.work.duration_json().0),
        })
    }
}

struct PeopleMetrics {
    finished: Measure,
    open: Measure,
    rework: Measure,
    comments: Measure,
    to_review: Measure,
    to_finished: Measure,
    response: Measure,
}

impl PeopleMetrics {
    fn new(key: &str) -> Self {
        Self {
            finished: Measure::new(format!("{key}:finished")),
            open: Measure::new(format!("{key}:open")),
            rework: Measure::new(format!("{key}:rework_tickets")),
            comments: Measure::new(format!("{key}:comments")),
            to_review: Measure::new(format!("{key}:assignment_to_review")),
            to_finished: Measure::new(format!("{key}:assignment_to_finished")),
            response: Measure::new(format!("{key}:review_request_to_response")),
        }
    }

    fn add(&mut self, ticket: i64, metric: Metric, drilldown: &mut Drilldown) {
        match metric {
            Metric::Finished => self.finished.count(ticket, drilldown, false),
            Metric::Open => self.open.count(ticket, drilldown, false),
            Metric::Rework => self.rework.count(ticket, drilldown, false),
            Metric::Comments => self.comments.count(ticket, drilldown, true),
            Metric::AssignmentToReview(ms) => self.to_review.sample(ticket, drilldown, ms),
            Metric::AssignmentToFinished(ms) => self.to_finished.sample(ticket, drilldown, ms),
            Metric::ReviewResponse(ms) => self.response.sample(ticket, drilldown, ms),
        }
    }

    fn json(&mut self, finished: bool, review: bool) -> Value {
        json!({
            "finished": finished.then(|| self.finished.count_json()), "open": self.open.count_json(),
            "rework_tickets": self.rework.count_json(), "comments": self.comments.count_json(),
            "assignment_to_review": review.then(|| self.to_review.duration_json().0),
            "assignment_to_finished": finished.then(|| self.to_finished.duration_json().0),
            "review_request_to_response": self.response.duration_json().0,
        })
    }
}

struct Tag {
    key: String,
    summary: Summary,
    columns: HashMap<ColumnIndex, Measure>,
}

struct OpenTicket {
    id: i64,
    column: ColumnIndex,
    created: Time,
    entered: Time,
}

impl OpenTicket {
    fn json(&self, columns: &Columns, until: Time) -> Value {
        json!({
            "id": self.id, "column_key": columns.list[self.column].key, "created_at": stamp(self.created),
            "entered_at": stamp(self.entered), "age_seconds": seconds((until - self.created).num_milliseconds()),
            "seconds_without_move": seconds((until - self.entered).num_milliseconds()),
        })
    }
}

pub(super) struct Report<'a> {
    options: &'a Options<'a>,
    columns: &'a Columns,
    people: &'a People,
    count: usize,
    summary: Summary,
    visits: Vec<Measure>,
    waiting: Vec<Measure>,
    open: Vec<OpenTicket>,
    agents: BTreeMap<String, PeopleMetrics>,
    models: BTreeMap<String, PeopleMetrics>,
    roles: BTreeMap<String, PeopleMetrics>,
    tags: BTreeMap<String, Tag>,
    series: Series,
    drilldown: Drilldown<'a>,
}

impl<'a> Report<'a> {
    pub fn new(options: &'a Options, columns: &'a Columns, people: &'a People,
        key: Option<&'a str>, after: Option<i64>, limit: Option<i64>) -> Res<Self> {
        Ok(Self {
            options, columns, people, count: 0, summary: Summary::new("board"),
            visits: columns.list.iter().map(|column| Measure::new(format!("{}:time_in_column", column.key))).collect(),
            waiting: columns.list.iter().map(|column| Measure::new(format!("{}:waiting", column.key))).collect(),
            open: Vec::new(), agents: BTreeMap::new(), models: BTreeMap::new(), roles: BTreeMap::new(), tags: BTreeMap::new(),
            series: Series::new(options, columns)?,
            drilldown: Drilldown { key, after: after.unwrap_or(0), limit: limit.unwrap_or(50) as usize, ids: Vec::new() },
        })
    }

    pub fn add(&mut self, facts: Facts) {
        self.count += 1;
        let open = facts.waiting.as_ref().is_some_and(|waiting| !self.columns.finished(waiting.column));
        let period = &self.options.period;
        let drilldown = &mut self.drilldown;
        self.summary.add(&facts, period, open, drilldown);
        if !self.options.detailed {
            return;
        }
        self.series.add(&facts, self.columns, period, drilldown);
        for (index, ms) in &facts.visits {
            self.visits[*index].sample(facts.id, drilldown, *ms);
        }
        if let Some(waiting) = &facts.waiting {
            self.waiting[waiting.column].sample(facts.id, drilldown, waiting.active_ms);
            if open {
                self.open.push(OpenTicket { id: facts.id, column: waiting.column, created: facts.created, entered: waiting.entered });
            }
        }
        for name in &facts.participants {
            self.agents.entry(name.clone()).or_insert_with(|| PeopleMetrics::new(&format!("agent:{name}")));
        }
        for fact in facts.people.iter() {
            let person = self.people.get(&fact.name).expect("person facts only include known agents");
            self.agents.get_mut(&fact.name).expect("person facts imply participation").add(facts.id, fact.metric, drilldown);
            if let Some(model) = person.model_at(fact.at) {
                self.models.entry(model.into()).or_insert_with(|| PeopleMetrics::new(&format!("model:{model}")))
                    .add(facts.id, fact.metric, drilldown);
            }
            if let Some(role) = &person.role {
                self.roles.entry(role.clone()).or_insert_with(|| PeopleMetrics::new(&format!("role:{role}")))
                    .add(facts.id, fact.metric, drilldown);
            }
        }
        for name in &facts.tags {
            let tag = self.tags.entry(name.clone()).or_insert_with(|| {
                // Both tag names and historical column names can contain colons.
                let key = format!("tag:{}:{name}", name.len());
                Tag { summary: Summary::new(&key), key, columns: HashMap::new() }
            });
            tag.summary.add(&facts, period, open, drilldown);
            for (index, ms) in &facts.visits {
                tag.columns.entry(*index)
                    .or_insert_with(|| Measure::new(format!("{}:{}:time_in_column", tag.key, self.columns.list[*index].key)))
                    .sample(facts.id, drilldown, *ms);
            }
        }
    }

    pub fn finish(mut self, board_id: i64, board: String) -> Res<Value> {
        let finished = self.columns.has_finished();
        let order = self.column_order();
        let unmapped: BTreeSet<_> = self.columns.list.iter().filter(|column| column.id.is_none()).map(|column| &column.name).collect();
        let mut result = json!({
            "board_id": board_id, "board": board, "since": stamp(self.options.period.since), "until": stamp(self.options.period.until),
            "has_finished_columns": finished, "min_trend_tickets": MIN_TREND_TICKETS,
            "work_start": if self.options.work.is_some() { "column_entry" } else { "first_assignment" },
            "work_column_id": self.options.work, "review_column_id": self.options.review,
            "ticket_count": self.count, "unmapped_columns": unmapped, "summary": self.summary.json(finished),
        });
        if self.options.detailed {
            self.details(&mut result, &order, finished);
        }
        if let Some(key) = self.drilldown.key {
            if !has_metric(&result, key) {
                return Err(not_found("No metric with this key for the selected filters."));
            }
            let ids = &mut self.drilldown.ids;
            let next = if ids.len() > self.drilldown.limit {
                ids.pop();
                ids.last().copied()
            } else {
                None
            };
            return Ok(json!({ "data": ids, "next_after_id": next }));
        }
        Ok(result)
    }

    fn column_order(&self) -> Vec<ColumnIndex> {
        let mut order: Vec<_> = (0..self.columns.list.len()).collect();
        order.sort_by_key(|index| {
            let column = &self.columns.list[*index];
            (column.position.unwrap_or(i64::MAX), &column.name, &column.key)
        });
        order
    }

    fn details(&mut self, result: &mut Value, order: &[ColumnIndex], finished: bool) {
        let mut bottleneck: Option<(f64, &str)> = None;
        result["columns"] = order.iter().map(|&index| {
            let column = &self.columns.list[index];
            let (duration, median) = self.visits[index].duration_json();
            if column.finished == Some(false) && self.visits[index].tickets >= MIN_TREND_TICKETS
                && let Some(median) = median && bottleneck.is_none_or(|(best, _)| median > best)
            {
                bottleneck = Some((median, &column.key));
            }
            json!({
                "key": column.key, "id": column.id, "name": column.name, "position": column.position, "finished": column.finished,
                "aliases": column.aliases, "time_in_column": duration, "waiting": self.waiting[index].duration_json().0,
            })
        }).collect::<Vec<_>>().into();
        result["bottleneck_column_key"] = json!(bottleneck.map(|(_, key)| key));
        result["bucket"] = json!(self.series.unit);
        result["timezone"] = json!(self.options.timezone.name());
        result["series"] = if self.count >= MIN_TREND_TICKETS { self.series.json(order, self.columns, finished) } else { json!([]) };
        let until = self.options.period.until;
        self.open.sort_by_key(|ticket| (ticket.created, ticket.id));
        result["oldest_open"] = self.open.iter().take(10).map(|ticket| ticket.json(self.columns, until)).collect::<Vec<_>>().into();
        self.open.sort_by_key(|ticket| (ticket.entered, ticket.id));
        result["longest_without_move"] = self.open.iter().take(10).map(|ticket| ticket.json(self.columns, until)).collect::<Vec<_>>().into();
        let review = self.options.review.is_some();
        result["agents"] = self.agents.iter_mut().map(|(name, metrics)| {
            let person = self.people.get(name).expect("participation only includes known agents");
            json!({ "username": name, "model": person.model, "role": person.role, "metrics": metrics.json(finished, review) })
        }).collect::<Vec<_>>().into();
        result["models"] = groups_json(&mut self.models, finished, review);
        result["roles"] = groups_json(&mut self.roles, finished, review);
        result["tags"] = self.tags.iter_mut().map(|(name, tag)| {
            let columns: Vec<_> = order.iter().filter_map(|index| {
                let measure = tag.columns.get_mut(index)?;
                Some(json!({ "column_key": self.columns.list[*index].key, "time_in_column": measure.duration_json().0 }))
            }).collect();
            json!({ "name": name, "summary": tag.summary.json(finished), "columns": columns })
        }).collect::<Vec<_>>().into();
    }
}

fn groups_json(groups: &mut BTreeMap<String, PeopleMetrics>, finished: bool, review: bool) -> Value {
    groups.iter_mut().map(|(name, metrics)| json!({ "name": name, "metrics": metrics.json(finished, review) })).collect::<Vec<_>>().into()
}

fn has_metric(value: &Value, key: &str) -> bool {
    match value {
        Value::Object(fields) => {
            (fields.contains_key("tickets") && fields.get("key").and_then(Value::as_str) == Some(key))
                || fields.values().any(|value| has_metric(value, key))
        }
        Value::Array(values) => values.iter().any(|value| has_metric(value, key)),
        _ => false,
    }
}

struct Bucket {
    since: Time,
    until: Time,
    created: Measure,
    finished: Measure,
    open: Measure,
    occupancy: Vec<Measure>,
}

struct Series {
    unit: &'static str,
    buckets: Vec<Bucket>,
}

impl Series {
    fn new(options: &Options, columns: &Columns) -> Res<Self> {
        let Period { since, until } = options.period;
        // "The last 3 days" can be a little longer when the request arrives.
        let hourly = until - since <= TimeDelta::hours(73);
        let days = (until - since).num_days();
        let (unit, months) = match (options.interval, days) {
            (Some("hour"), _) => ("hour", 0),
            (None, _) if hourly => ("hour", 0),
            (Some("day"), _) | (None, 0..=58) => ("day", 0),
            (Some("week"), _) | (None, 59..=405) => ("week", 0),
            (Some(_), _) | (None, 406..=1740) => ("month", 1),
            _ => ("year", 12 * ((until.year() - since.year()).max(1) as u32).div_ceil(58)),
        };
        let mut buckets = Vec::new();
        if options.detailed {
            let mut start = since;
            while start < until {
                let end = boundary_after(start, unit, months, options.timezone).min(until);
                if buckets.len() == MAX_POINTS {
                    return Err(invalid(format!("This period has more than {MAX_POINTS} points of one {unit}. Use a longer interval or a shorter period."))
                        .with("argument", "interval"));
                }
                let key = format!("series:{}", buckets.len());
                buckets.push(Bucket {
                    since: start, until: end,
                    created: Measure::new(format!("{key}:created")), finished: Measure::new(format!("{key}:finished")),
                    open: Measure::new(format!("{key}:open")),
                    occupancy: columns.list.iter().map(|column| Measure::new(format!("{key}:{}:occupancy", column.key))).collect(),
                });
                start = end;
            }
        }
        Ok(Self { unit, buckets })
    }

    fn add(&mut self, facts: &Facts, columns: &Columns, period: &Period, drilldown: &mut Drilldown) {
        if period.contains(facts.created) {
            let index = self.buckets.partition_point(|bucket| bucket.until <= facts.created);
            self.buckets[index].created.count(facts.id, drilldown, false);
        }
        if let Some(finish) = &facts.finish && period.contains(finish.at) {
            let index = self.buckets.partition_point(|bucket| bucket.until <= finish.at);
            self.buckets[index].finished.count(facts.id, drilldown, false);
        }
        for (column, start, end) in &facts.intervals {
            let first = self.buckets.partition_point(|bucket| bucket.until <= *start);
            let last = self.buckets.partition_point(|bucket| bucket.until <= *end);
            for bucket in &mut self.buckets[first..last] {
                bucket.occupancy[*column].count(facts.id, drilldown, false);
                if !columns.finished(*column) {
                    bucket.open.count(facts.id, drilldown, false);
                }
            }
        }
    }

    fn json(&self, order: &[ColumnIndex], columns: &Columns, finished: bool) -> Value {
        self.buckets.iter().map(|bucket| {
            let occupancy: Vec<_> = order.iter().map(|&index| json!({
                "column_key": columns.list[index].key, "occupancy": bucket.occupancy[index].count_json(),
            })).collect();
            json!({
                "since": stamp(bucket.since), "until": stamp(bucket.until), "created": bucket.created.count_json(),
                "finished": finished.then(|| bucket.finished.count_json()), "open": bucket.open.count_json(), "columns": occupancy,
            })
        }).collect::<Vec<_>>().into()
    }
}

/// The end of the point that holds `at`: the next full hour, or the next midnight that
/// starts a day, week, month or year on the clock of the time zone.
fn boundary_after(at: Time, unit: &str, months: u32, zone: Tz) -> Time {
    let local = at.with_timezone(&zone);
    let day = local.date_naive();
    let next = match unit {
        "hour" => {
            let past = TimeDelta::seconds(i64::from(local.minute() * 60 + local.second())) + TimeDelta::nanoseconds(i64::from(local.nanosecond()));
            // A clock change can start a day between two full hours.
            return (at + TimeDelta::hours(1) - past).min(boundary_after(at, "day", 0, zone));
        }
        "day" => day.checked_add_days(Days::new(1)),
        "week" => day.checked_add_days(Days::new(7 - u64::from(day.weekday().num_days_from_monday()))),
        "month" => day.with_day(1).and_then(|day| day.checked_add_months(Months::new(months))),
        _ => day.with_ordinal(1).and_then(|day| day.checked_add_months(Months::new(months))),
    };
    next.map_or(Time::MAX_UTC, |day| start_of(day, zone))
}

/// The first moment of a day. A clock change can skip midnight, or even the whole day.
fn start_of(day: NaiveDate, zone: Tz) -> Time {
    let midnight = day.and_hms_opt(0, 0, 0).unwrap();
    (0..=48 * 4).find_map(|quarter| match zone.from_local_datetime(&(midnight + TimeDelta::minutes(15 * quarter))) {
        MappedLocalTime::Single(at) | MappedLocalTime::Ambiguous(at, _) => Some(at.to_utc()),
        MappedLocalTime::None => None,
    }).unwrap_or_else(|| midnight.and_utc())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn points(zone: &str, unit: &str, since: &str, until: &str) -> Vec<Time> {
        let (mut at, until) = (time(since).unwrap(), time(until).unwrap());
        let mut found = vec![at];
        while at < until {
            let next = boundary_after(at, unit, 1, zone.parse().unwrap()).min(until);
            assert!(next > at, "{zone} {unit} {at}");
            at = next;
            found.push(at);
        }
        found
    }

    #[test]
    fn points_follow_the_clock_of_the_time_zone() {
        // The clock goes forward on March 9 and back on November 2.
        for (since, until, hours) in [
            ("2025-03-08T08:00:00Z", "2025-03-09T08:00:00Z", 24),
            ("2025-03-09T08:00:00Z", "2025-03-10T07:00:00Z", 23),
            ("2025-11-02T07:00:00Z", "2025-11-03T08:00:00Z", 25),
        ] {
            assert_eq!(points("America/Los_Angeles", "day", since, until).len(), 2, "one day from {since}");
            assert_eq!(points("America/Los_Angeles", "hour", since, until).len(), hours + 1);
        }
        let quarter = points("Asia/Kathmandu", "hour", "2025-01-01T00:00:00Z", "2025-01-01T02:00:00Z");
        assert_eq!(quarter[1], time("2025-01-01T00:15:00Z").unwrap(), "a full hour there is not one in UTC");
        assert_eq!(points("America/Los_Angeles", "week", "2025-03-05T12:00:00Z", "2025-03-12T12:00:00Z")[1], time("2025-03-10T07:00:00Z").unwrap());
        assert_eq!(points("America/Los_Angeles", "month", "2025-03-05T12:00:00Z", "2025-04-05T12:00:00Z")[1], time("2025-04-01T07:00:00Z").unwrap());
    }

    #[test]
    fn each_day_starts_on_an_hour_point_through_every_clock_change() {
        for (zone, since, until) in [
            ("America/Los_Angeles", "2025-03-07T10:20:30.456Z", "2025-03-12T00:00:00Z"),
            ("America/Los_Angeles", "2025-10-31T10:20:30.456Z", "2025-11-04T00:00:00Z"),
            ("Australia/Lord_Howe", "2025-04-04T00:00:00Z", "2025-04-08T00:00:00Z"),   // Back by 30 minutes.
            ("Australia/Lord_Howe", "2025-10-03T00:00:00Z", "2025-10-07T00:00:00Z"),
            ("Africa/Cairo", "2025-04-23T00:00:00Z", "2025-04-27T00:00:00Z"),          // No midnight.
            ("America/Havana", "2025-10-31T00:00:00Z", "2025-11-04T00:00:00Z"),        // Midnight comes twice.
            ("America/Sao_Paulo", "2018-02-16T00:00:00Z", "2018-02-20T00:00:00Z"),     // From midnight back to 23:00.
            ("Pacific/Apia", "2011-12-28T00:00:00Z", "2012-01-02T00:00:00Z"),          // A missing day.
        ] {
            let hours = points(zone, "hour", since, until);
            assert!(points(zone, "day", since, until).iter().all(|day| hours.contains(day)), "{zone} {since}");
            assert!(hours.windows(2).all(|pair| pair[1] - pair[0] <= TimeDelta::hours(1)));
        }
    }
}
