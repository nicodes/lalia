use super::*;

pub(super) struct Ticket {
    pub id: i64,
    created: Time,
    column: i64,
    archived: bool,
    tags: Vec<String>,
    events: Vec<Event>,
}

impl Ticket {
    /// Its tags at a time. Without a change in the history they never changed.
    pub fn tags(&self, until: Time) -> Vec<String> {
        let mut changes = self.events.iter().filter(|event| event.kind == "tagged").peekable();
        if changes.peek().is_none() {
            return self.tags.clone();
        }
        changes.take_while(|event| event.at < until).last().map_or_else(Vec::new, |event| names(&event.data["to"]).map(str::to_owned).collect())
    }
}

struct Event {
    at: Time,
    kind: String,
    data: Value,
    comment_author: Option<String>,
}

pub(super) fn load_tickets(ctx: &Ctx, board: i64, options: &Options) -> Res<Vec<Ticket>> {
    let until = stamp(options.period.until);
    let mut query = ctx.tx.prepare(
        "SELECT t.id, t.created_at, t.column_id, t.archived_at IS NOT NULL,
            (SELECT json_group_array(tag ORDER BY tag) FROM ticket_tags WHERE ticket_id = t.id)
         FROM tickets t WHERE t.board_id = ?1 AND t.created_at < ?2 ORDER BY t.id",
    )?;
    let mut tickets: Vec<_> = query.query_map(params![board, until], |row| {
        Ok((row.get(0)?, row.get::<_, String>(1)?, row.get(2)?, row.get(3)?, row.get::<_, String>(4)?))
    })?.map(|row| {
        let (id, created, column, archived, tags) = row?;
        Ok(Ticket { id, created: time(&created)?, column, archived, tags: serde_json::from_str(&tags).map_err(internal)?, events: Vec::new() })
    }).collect::<Res<_>>()?;

    let include_comments = options.detailed || options.filter.by_person();
    let mut comments = BTreeMap::new();
    if include_comments {
        let mut query = ctx.tx.prepare(
            "SELECT k.id, k.ticket_id, k.created_at, u.name, u.kind = 'agent'
             FROM tickets t JOIN comments k ON k.ticket_id = t.id JOIN users u ON u.id = k.author_id
             WHERE t.board_id = ?1 AND t.created_at < ?2 AND k.created_at < ?2",
        )?;
        for row in query.query_map(params![board, until], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?, r.get::<_, bool>(4)?))
        })? {
            let (id, ticket, at, author, agent) = row?;
            comments.insert(id, (ticket, time(&at)?, agent.then_some(author)));
        }
    }

    // Read later column events too: a move after the selected end may prove a rename.
    // Event IDs break timestamp ties, including a reviewer change and its note.
    let mut query = ctx.tx.prepare(
        "SELECT e.ticket_id, e.type, e.data, e.created_at
         FROM tickets t JOIN ticket_events e ON e.ticket_id = t.id
         WHERE t.board_id = ?1 AND t.created_at < ?2 AND (
             e.type IN ('created', 'moved', 'archived', 'restored', 'tagged') OR
             (e.created_at < ?2 AND e.type IN ('claimed', 'assigned', 'released', 'force_released', 'assignees_changed', 'reviewers_changed')) OR
             (?3 AND e.type = 'commented' AND e.created_at < ?2))
         ORDER BY e.ticket_id, e.created_at, e.id",
    )?;
    let mut cursor = 0;
    for row in query.query_map(params![board, until, include_comments], |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?))
    })? {
        let (id, kind, data, at) = row?;
        while tickets[cursor].id < id {
            cursor += 1;
        }
        let data: Value = serde_json::from_str(&data).map_err(internal)?;
        let comment_author = if kind == "commented" {
            data["id"].as_i64().and_then(|id| comments.remove(&id)).and_then(|(_, _, author)| author)
        } else {
            None
        };
        tickets[cursor].events.push(Event { at: time(&at)?, kind, data, comment_author });
    }
    // A comment row is evidence even if an imported history lacks its event.
    for (id, at, author) in comments.into_values() {
        if author.is_some() && let Ok(index) = tickets.binary_search_by_key(&id, |ticket| ticket.id) {
            tickets[index].events.push(Event { at, kind: "commented".into(), data: Value::Null, comment_author: author });
        }
    }
    for ticket in &mut tickets {
        // Stable: keep the event ID order at equal times, with unlogged comments last.
        ticket.events.sort_by_key(|event| event.at);
    }
    Ok(tickets)
}

#[derive(Clone, Copy)]
struct Endpoint<'a> {
    id: Option<i64>,
    name: &'a str,
}

fn endpoint<'a>(data: &'a Value, name: &str, id: &str) -> Option<Endpoint<'a>> {
    Some(Endpoint { name: data[name].as_str()?, id: data[id].as_i64() })
}

fn column_move(event: &Event) -> Option<Endpoint<'_>> {
    if event.kind != "moved" {
        return None;
    }
    let from = endpoint(&event.data, "from", "from_column_id")?;
    let to = endpoint(&event.data, "to", "to_column_id")?;
    let changed = match (from.id, to.id) {
        (Some(from), Some(to)) => from != to,
        _ => !from.name.eq_ignore_ascii_case(to.name),
    };
    changed.then_some(to)
}

#[derive(Default)]
struct NameEvidence<'a> {
    neighbors: Vec<&'a str>,
    ids: BTreeSet<i64>,
}

pub(super) type ColumnIndex = usize;

pub(super) struct Column {
    pub key: String,
    pub id: Option<i64>,
    pub name: String,
    pub position: Option<i64>,
    pub finished: Option<bool>,
    pub aliases: BTreeSet<String>,
}

pub(super) struct Columns {
    pub list: Vec<Column>,
    ids: HashMap<i64, ColumnIndex>,
    legacy: HashMap<String, ColumnIndex>,
}

impl Columns {
    pub fn load(ctx: &Ctx, board: i64, tickets: &[Ticket]) -> Res<Self> {
        let mut query = ctx.tx.prepare("SELECT id, name, position, finished FROM columns WHERE board_id = ?1 ORDER BY position, id")?;
        let mut columns = Self { list: Vec::new(), ids: HashMap::new(), legacy: HashMap::new() };
        let mut current = HashMap::new();
        let mut evidence: HashMap<&str, NameEvidence<'_>> = HashMap::new();
        for row in query.query_map([board], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get(2)?, r.get(3)?)))? {
            let (id, name, position, finished) = row?;
            current.insert(name.to_ascii_lowercase(), id);
            columns.ids.insert(id, columns.list.len());
            columns.list.push(Column { key: format!("column:{id}"), id: Some(id), name, position, finished, aliases: BTreeSet::new() });
        }
        for ticket in tickets {
            let mut previous = None;
            for event in &ticket.events {
                let next = match event.kind.as_str() {
                    "created" => endpoint(&event.data, "column", "column_id"),
                    "moved" => {
                        if let Some(from) = endpoint(&event.data, "from", "from_column_id") {
                            columns.observe(from, &mut evidence);
                            if let Some(previous) = previous {
                                link(&mut evidence, previous, from);
                            }
                        }
                        endpoint(&event.data, "to", "to_column_id")
                    }
                    _ => continue,
                };
                if let Some(next) = next {
                    columns.observe(next, &mut evidence);
                    previous = Some(next);
                }
            }
            if let Some(previous) = previous {
                link(&mut evidence, previous, Endpoint { id: Some(ticket.column), name: "" });
            }
        }

        // Resolve connected legacy names only when their evidence agrees on one ID.
        while let Some(&start) = evidence.keys().next() {
            let mut stack = vec![start];
            let mut names = BTreeSet::new();
            let mut anchors = BTreeSet::new();
            while let Some(name) = stack.pop() {
                if let Some(item) = evidence.remove(name) {
                    stack.extend(item.neighbors);
                    anchors.extend(item.ids);
                    if let Some(id) = current.get(&name.to_ascii_lowercase()) {
                        anchors.insert(*id);
                    }
                    names.insert(name);
                }
            }
            let resolved = (anchors.len() == 1).then(|| columns.ids[anchors.first().unwrap()]);
            for name in names {
                let index = resolved.unwrap_or_else(|| columns.historical(None, name));
                columns.alias(index, name);
                columns.legacy.insert(name.into(), index);
            }
        }
        Ok(columns)
    }

    fn observe<'a>(&mut self, endpoint: Endpoint<'a>, evidence: &mut HashMap<&'a str, NameEvidence<'a>>) {
        if let Some(id) = endpoint.id {
            let index = self.ids.get(&id).copied().unwrap_or_else(|| self.historical(Some(id), endpoint.name));
            self.alias(index, endpoint.name);
        } else {
            evidence.entry(endpoint.name).or_default();
        }
    }

    fn historical(&mut self, id: Option<i64>, name: &str) -> ColumnIndex {
        let index = self.list.len();
        let key = match id {
            Some(id) => {
                self.ids.insert(id, index);
                format!("column:{id}")
            }
            None => format!("historical:{name}"),
        };
        self.list.push(Column { key, id: None, name: name.into(), position: None, finished: None, aliases: BTreeSet::new() });
        index
    }

    fn alias(&mut self, index: ColumnIndex, name: &str) {
        if self.list[index].name != name {
            self.list[index].aliases.insert(name.into());
        }
    }

    fn resolve(&self, column: Endpoint<'_>) -> ColumnIndex {
        column.id.map_or_else(|| self.legacy[column.name], |id| self.ids[&id])
    }

    pub fn finished(&self, column: ColumnIndex) -> bool {
        self.list[column].finished == Some(true)
    }

    pub fn has_finished(&self) -> bool {
        self.list.iter().any(|column| column.finished == Some(true))
    }
}

fn link<'a>(evidence: &mut HashMap<&'a str, NameEvidence<'a>>, a: Endpoint<'a>, b: Endpoint<'a>) {
    match (a.id, b.id) {
        (None, None) if a.name != b.name => {
            evidence.entry(a.name).or_default().neighbors.push(b.name);
            evidence.entry(b.name).or_default().neighbors.push(a.name);
        }
        (Some(id), None) => { evidence.entry(b.name).or_default().ids.insert(id); }
        (None, Some(id)) => { evidence.entry(a.name).or_default().ids.insert(id); }
        _ => {}
    }
}

#[derive(Default)]
pub(super) struct People(HashMap<String, Person>);

pub(super) struct Person {
    pub model: Option<String>,
    pub role: Option<String>,
    history: Vec<(Time, Option<String>, String)>,
}

impl People {
    pub fn load(ctx: &Ctx) -> Res<Self> {
        let mut query = ctx.tx.prepare("SELECT u.name, u.model, h.changed_at, h.previous_model, h.model
            FROM users u LEFT JOIN model_history h ON h.user_id = u.id
            WHERE u.kind = 'agent' ORDER BY u.id, h.changed_at, h.rowid")?;
        let mut people = Self::default();
        for row in query.query_map([], |r| {
            Ok((r.get::<_, String>(0)?, r.get(1)?, r.get::<_, Option<String>>(2)?, r.get(3)?, r.get(4)?))
        })? {
            let (name, model, at, previous, next) = row?;
            let person = people.0.entry(name.clone()).or_insert_with(|| Person {
                model,
                role: name.rsplit_once('-').filter(|(_, n)| n.parse::<u32>().is_ok()).map(|(role, _)| role.into()),
                history: Vec::new(),
            });
            if let (Some(at), Some(next)) = (at, next) {
                person.history.push((time(&at)?, previous, next));
            }
        }
        Ok(people)
    }

    pub fn get(&self, name: &str) -> Option<&Person> {
        self.0.get(name)
    }
}

impl Person {
    pub fn model_at(&self, at: Time) -> Option<&str> {
        let index = self.history.partition_point(|change| change.0 <= at);
        if index == 0 {
            self.history.first().and_then(|(_, previous, _)| previous.as_deref()).or(self.model.as_deref())
        } else {
            Some(&self.history[index - 1].2)
        }
    }

    fn matches_during(&self, name: &str, start: Time, end: Time, filter: &Filter) -> bool {
        filter.matches(name, self.model_at(start))
            || self.history.iter().any(|(at, _, model)| start < *at && *at < end && filter.matches(name, Some(model)))
    }
}

pub(super) struct Facts {
    pub id: i64,
    pub created: Time,
    pub finish: Option<Finish>,
    pub rework: bool,
    pub visits: HashMap<ColumnIndex, i64>,
    pub intervals: Vec<(ColumnIndex, Time, Time)>,
    pub waiting: Option<Waiting>,
    pub tags: Vec<String>,
    pub participants: BTreeSet<String>,
    pub people: Vec<PersonFact>,
}

pub(super) struct Finish {
    pub at: Time,
    pub work_ms: Option<i64>,
}

pub(super) struct Waiting {
    pub column: ColumnIndex,
    pub entered: Time,
    pub active_ms: i64,
}

#[derive(Clone, Copy)]
pub(super) enum Metric {
    Finished,
    Open,
    Rework,
    Comments,
    AssignmentToReview(i64),
    AssignmentToFinished(i64),
    ReviewResponse(i64),
}

pub(super) struct PersonFact {
    pub name: String,
    pub at: Time,
    pub metric: Metric,
}

struct Visit {
    column: ColumnIndex,
    entered: Time,
    active_since: Option<Time>,
    elapsed: i64,
    was_active: bool,
}

impl Visit {
    fn new(column: ColumnIndex, at: Time, active: bool) -> Self {
        Self { column, entered: at, active_since: active.then_some(at), elapsed: 0, was_active: active }
    }
}

struct Replay<'a> {
    options: &'a Options<'a>,
    people: &'a People,
    columns: &'a Columns,
    facts: Facts,
    visit: Visit,
    active: bool,
    participating: bool,
    selected_by_person: bool,
    work_start: Option<Time>,
    assignments: BTreeMap<String, Time>,
    last_assignment: BTreeMap<String, Time>,
    reviewers: BTreeMap<String, (Time, bool)>,
    reviewed_assignments: BTreeSet<String>,
}

pub(super) fn replay(ticket: Ticket, options: &Options, columns: &Columns, people: &People) -> Option<Facts> {
    // Even when a legacy name is ambiguous across tickets, the last real visit
    // of this ticket is to its current column ID. Reorders do not begin visits.
    // Use the whole history to find that visit, including moves after the window.
    let current_column = columns.ids[&ticket.column];
    let last_move = ticket.events.iter().rposition(|event| column_move(event).is_some());
    let initial = if last_move.is_some() {
        ticket.events.iter().find_map(|event| match event.kind.as_str() {
            "created" => endpoint(&event.data, "column", "column_id"),
            "moved" => endpoint(&event.data, "from", "from_column_id"),
            _ => None,
        }).map_or(current_column, |endpoint| columns.resolve(endpoint))
    } else {
        current_column
    };
    let active = !ticket.archived || ticket.events.iter().any(|event| event.kind == "archived");
    let tags = ticket.tags(options.period.until);
    let mut replay = Replay {
        options, people, columns,
        facts: Facts {
            id: ticket.id, created: ticket.created, finish: None, rework: false, visits: HashMap::new(),
            intervals: Vec::new(), waiting: None, tags, participants: BTreeSet::new(), people: Vec::new(),
        },
        visit: Visit::new(initial, ticket.created, active),
        active,
        participating: options.period.contains(ticket.created),
        selected_by_person: false,
        work_start: None,
        assignments: BTreeMap::new(),
        last_assignment: BTreeMap::new(),
        reviewers: BTreeMap::new(),
        reviewed_assignments: BTreeSet::new(),
    };
    if !ticket.events.iter().any(|event| event.kind == "created") {
        replay.enter(ticket.created);
    }
    for (index, event) in ticket.events.into_iter().take_while(|event| event.at < options.period.until).enumerate() {
        let terminal_column = (Some(index) == last_move).then_some(current_column);
        replay.event(event, terminal_column);
    }
    replay.finish()
}

impl Replay<'_> {
    fn event(&mut self, event: Event, terminal_column: Option<ColumnIndex>) {
        if event.kind == "moved" {
            if let Some(to) = column_move(&event) {
                let to = terminal_column.unwrap_or_else(|| self.columns.resolve(to));
                self.move_to(to, event.at);
            }
            return;
        }
        let Event { at, kind, data, comment_author } = event;
        match kind.as_str() {
            "created" => {
                for assignee in names(&data["assignees"]).chain(data["assignee"].as_str()) {
                    self.assign(assignee, at);
                }
                for reviewer in names(&data["reviewers"]) {
                    self.reviewers.insert(reviewer.into(), (at, false));
                }
                self.enter(at);
            }
            "archived" => {
                self.pause_visit(at);
                self.active = false;
            }
            "restored" => {
                self.active = true;
                self.visit.active_since = Some(at);
                self.visit.was_active = true;
            }
            "claimed" | "assigned" | "released" | "force_released" | "assignees_changed" => self.change_assignments(&kind, &data, at),
            "reviewers_changed" => {
                for name in names(&data["removed"]) {
                    if let Some((start, _)) = self.reviewers.remove(name) {
                        self.participation(name, start, at);
                    }
                }
                for name in names(&data["added"]) {
                    self.reviewers.entry(name.into()).or_insert((at, false));
                }
            }
            "commented" => {
                if let Some(name) = comment_author {
                    self.comment(&name, at);
                }
            }
            _ => {}
        }
    }

    fn assign(&mut self, name: &str, at: Time) {
        self.assignments.entry(name.into()).or_insert(at);
        if self.options.work.is_none() {
            self.work_start.get_or_insert(at);
        }
    }

    fn change_assignments(&mut self, kind: &str, data: &Value, at: Time) {
        let removed: Vec<_> = if kind == "assignees_changed" { names(&data["removed"]).collect() }
            else { data["from"].as_str().into_iter().collect() };
        let added: Vec<_> = if kind == "assignees_changed" { names(&data["added"]).collect() }
            else { data["to"].as_str().into_iter().collect() };
        if !self.assignments.is_empty() && self.assignments.keys().all(|name| removed.contains(&name.as_str())) {
            self.last_assignment.clone_from(&self.assignments);
        }
        for name in removed {
            if let Some(start) = self.assignments.remove(name) {
                self.participation(name, start, at);
            }
        }
        for name in added {
            self.assign(name, at);
        }
    }

    fn pause_visit(&mut self, at: Time) {
        if let Some(start) = self.visit.active_since.take() {
            self.visit.elapsed += (at - start).num_milliseconds();
            if start < at {
                self.participating |= self.options.period.overlaps(start, at);
                if self.options.detailed {
                    self.facts.intervals.push((self.visit.column, start, at));
                }
            }
        }
    }

    fn move_to(&mut self, to: ColumnIndex, at: Time) {
        let from = self.visit.column;
        self.pause_visit(at);
        if self.options.period.contains(at) {
            self.participating = true;
            if self.visit.was_active && self.options.detailed {
                *self.facts.visits.entry(from).or_default() += self.visit.elapsed;
            }
            if let (Some(from), Some(to)) = (self.columns.list[from].position, self.columns.list[to].position)
                && to < from
            {
                self.facts.rework = true;
                self.credit(at, |_, _, _| Some(Metric::Rework));
            }
        }
        self.visit = Visit::new(to, at, self.active);
        self.enter(at);
    }

    fn enter(&mut self, at: Time) {
        let column = &self.columns.list[self.visit.column];
        if self.options.work.is_some() && self.options.work == column.id {
            self.work_start.get_or_insert(at);
        }
        let in_period = self.options.period.contains(at);
        if self.options.review.is_some() && self.options.review == column.id && in_period {
            self.credit(at, |replay, name, elapsed| {
                replay.reviewed_assignments.insert(name.into()).then_some(Metric::AssignmentToReview(elapsed))
            });
        }
        if column.finished == Some(true) && self.facts.finish.is_none() {
            self.facts.finish = Some(Finish { at, work_ms: self.work_start.map(|start| (at - start).num_milliseconds()) });
            if in_period {
                self.credit(at, |_, _, _| Some(Metric::Finished));
                self.credit(at, |_, _, elapsed| Some(Metric::AssignmentToFinished(elapsed)));
            }
        }
    }

    fn credit(&mut self, at: Time, mut metric: impl FnMut(&mut Self, &str, i64) -> Option<Metric>) {
        if !self.options.detailed {
            return;
        }
        let assignments = if self.assignments.is_empty() { &self.last_assignment } else { &self.assignments };
        let eligible: Vec<_> = assignments.iter()
            .filter(|(name, _)| self.matches(name, at))
            .map(|(name, start)| (name.clone(), *start))
            .collect();
        for (name, start) in eligible {
            if let Some(metric) = metric(self, &name, (at - start).num_milliseconds()) {
                self.observe(&name, at, metric);
            }
        }
    }

    fn matches(&self, name: &str, at: Time) -> bool {
        self.people.get(name).is_some_and(|person| self.options.filter.matches(name, person.model_at(at)))
    }

    fn observe(&mut self, name: &str, at: Time, metric: Metric) {
        self.facts.participants.insert(name.into());
        if self.options.detailed {
            self.facts.people.push(PersonFact { name: name.into(), at, metric });
        }
    }

    fn participation(&mut self, name: &str, start: Time, end: Time) {
        let period = &self.options.period;
        if (self.options.detailed || self.options.filter.by_person())
            && (period.overlaps(start, end) || (start == end && period.contains(start)))
            && self.people.get(name).is_some_and(|person| person.matches_during(name, start.max(period.since), end, &self.options.filter))
        {
            self.selected_by_person = true;
            self.facts.participants.insert(name.into());
        }
    }

    fn comment(&mut self, name: &str, at: Time) {
        let response = self.reviewers.get_mut(name).and_then(|(requested, responded)| {
            let first = !*responded;
            *responded = true;
            first.then(|| (at - *requested).num_milliseconds())
        });
        if self.options.period.contains(at) && self.matches(name, at) {
            self.selected_by_person = true;
            self.observe(name, at, Metric::Comments);
            if let Some(ms) = response {
                self.observe(name, at, Metric::ReviewResponse(ms));
            }
        }
    }

    fn finish(mut self) -> Option<Facts> {
        let end = self.options.period.until;
        self.pause_visit(end);
        for (name, start) in std::mem::take(&mut self.assignments) {
            self.participation(&name, start, end);
            let at = end - TimeDelta::nanoseconds(1);
            if self.active && !self.columns.finished(self.visit.column) && self.options.detailed && self.matches(&name, at) {
                self.observe(&name, at, Metric::Open);
            }
        }
        for (name, (start, _)) in std::mem::take(&mut self.reviewers) {
            self.participation(&name, start, end);
        }
        if !self.participating || (self.options.filter.by_person() && !self.selected_by_person)
            || (!self.options.filter.tags.is_empty() && !self.facts.tags.iter().any(|tag| self.options.filter.tags.contains(&tag.as_str())))
        {
            return None;
        }
        if self.active {
            self.facts.waiting = Some(Waiting { column: self.visit.column, entered: self.visit.entered, active_ms: self.visit.elapsed });
        }
        Some(self.facts)
    }
}

fn names(data: &Value) -> impl Iterator<Item = &str> {
    data.as_array().into_iter().flatten().filter_map(Value::as_str)
}
