use super::*;
use history::{ColumnIndex, Columns, Facts, Metric, People};

const MIN_TREND_TICKETS: usize = 5;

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
        key: Option<&'a str>, after: Option<i64>, limit: Option<i64>) -> Self {
        Self {
            options, columns, people, count: 0, summary: Summary::new("board"),
            visits: columns.list.iter().map(|column| Measure::new(format!("{}:time_in_column", column.key))).collect(),
            waiting: columns.list.iter().map(|column| Measure::new(format!("{}:waiting", column.key))).collect(),
            open: Vec::new(), agents: BTreeMap::new(), models: BTreeMap::new(), roles: BTreeMap::new(), tags: BTreeMap::new(),
            series: Series::new(options, columns),
            drilldown: Drilldown { key, after: after.unwrap_or(0), limit: limit.unwrap_or(50) as usize, ids: Vec::new() },
        }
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
    fn new(options: &Options, columns: &Columns) -> Self {
        let Period { since, until } = options.period;
        let days = (until - since).num_days();
        let (unit, months) = match days {
            0..=58 => ("day", 0),
            59..=405 => ("week", 0),
            406..=1740 => ("month", 1),
            _ => ("year", 12 * ((until.year() - since.year()).max(1) as u32).div_ceil(58)),
        };
        let mut buckets = Vec::new();
        if options.detailed {
            let mut start = since;
            while start < until {
                let end = boundary_after(start, unit, months).min(until);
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
        Self { unit, buckets }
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

fn boundary_after(at: Time, unit: &str, months: u32) -> Time {
    let day = at.date_naive();
    let next = match unit {
        "day" => day.checked_add_days(Days::new(1)),
        "week" => day.checked_add_days(Days::new(7 - u64::from(day.weekday().num_days_from_monday()))),
        "month" => day.with_day(1).and_then(|day| day.checked_add_months(Months::new(months))),
        _ => day.with_ordinal(1).and_then(|day| day.checked_add_months(Months::new(months))),
    };
    next.map_or(Time::MAX_UTC, |day| day.and_hms_opt(0, 0, 0).unwrap().and_utc())
}
