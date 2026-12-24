use super::*;

pub(super) struct Ticket {
    pub id: i64,
    pub board_id: i64,
    pub created: Time,
    column: i64,
    archived: bool,
    legacy: Option<LegacyTicket>,
    tags: Vec<String>,
    events: Vec<Event>,
}

struct LegacyTicket {
    from: i64,
    to: i64,
    closed_at: Time,
}

impl LegacyTicket {
    fn after_remap<'a>(&self, previous: Option<(Endpoint<'a>, Time)>, evidence: &mut HashMap<&'a str, NameEvidence<'a>>) -> Endpoint<'a> {
        if let Some((previous, at)) = previous && self.closed_at <= at {
            link(evidence, previous, Endpoint { id: Some(self.from), name: "" });
        }
        Endpoint { id: Some(self.to), name: "" }
    }
}

pub(super) struct StatusHistory {
    last_legacy_event: i64,
    cutover: Time,
}

impl StatusHistory {
    pub fn load(ctx: &Ctx) -> Res<Self> {
        let (last_legacy_event, cutover): (i64, String) = ctx.tx.query_row(
            "SELECT CAST(value AS INTEGER), (SELECT value FROM meta WHERE key = 'ticket_status_cutover_at')
             FROM meta WHERE key = 'ticket_status_legacy_event_id'",
            [], |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        Ok(Self { last_legacy_event, cutover: time(&cutover)? })
    }

    fn legacy(&self, event: &Event) -> bool {
        event.id.is_some_and(|id| id <= self.last_legacy_event)
    }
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
    id: Option<i64>,
    at: Time,
    kind: String,
    data: Value,
    comment_author: Option<String>,
}

const TICKETS: &str = "SELECT t.id, t.created_at, t.column_id, t.archived_at IS NOT NULL,
    (SELECT json_group_array(tag ORDER BY tag) FROM ticket_tags WHERE ticket_id = t.id),
    legacy.from_column_id, legacy.to_column_id, legacy.closed_at, t.board_id
    FROM tickets t LEFT JOIN legacy_ticket_status legacy ON legacy.ticket_id = t.id";

fn ticket_row(row: &Row<'_>) -> Res<Ticket> {
    let legacy = row.get::<_, Option<i64>>(5)?.map(|from| -> Res<_> {
        Ok(LegacyTicket { from, to: row.get(6)?, closed_at: time(&row.get::<_, String>(7)?)? })
    }).transpose()?;
    Ok(Ticket { id: row.get(0)?, board_id: row.get(8)?, created: time(&row.get::<_, String>(1)?)?,
        column: row.get(2)?, archived: row.get(3)?, legacy,
        tags: serde_json::from_str(&row.get::<_, String>(4)?).map_err(internal)?, events: Vec::new() })
}

fn event_row(row: &Row<'_>) -> Res<(i64, Event)> {
    Ok((row.get(0)?, Event { id: Some(row.get(1)?), kind: row.get(2)?,
        data: serde_json::from_str(&row.get::<_, String>(3)?).map_err(internal)?,
        at: time(&row.get::<_, String>(4)?)?, comment_author: None }))
}

pub(super) fn load_ticket(ctx: &Ctx, id: i64) -> Res<Ticket> {
    let ticket = ctx.tx.query_row(&format!("{TICKETS} WHERE t.id = ?1"), [id], |row| Ok(ticket_row(row))).optional()?;
    let mut ticket = ticket.ok_or_else(|| not_found(format!("Ticket {id}")))??;
    let mut query = ctx.tx.prepare_cached(
        "SELECT ticket_id, id, type, data, created_at FROM ticket_events
         WHERE ticket_id = ?1 AND type IN ('created', 'moved', 'archived', 'restored', 'closed', 'reopened')
         ORDER BY created_at, id",
    )?;
    ticket.events = query.query_map([id], |row| Ok(event_row(row)))?
        .map(|row| row?.map(|(_, event)| event)).collect::<Res<_>>()?;
    Ok(ticket)
}

pub(super) fn load_tickets(ctx: &Ctx, board: i64, options: &Options) -> Res<Vec<Ticket>> {
    let until = stamp(options.period.until);
    let mut query = ctx.tx.prepare(&format!("{TICKETS} WHERE t.board_id = ?1 AND t.created_at < ?2 ORDER BY t.id"))?;
    let mut tickets: Vec<_> = query.query_map(params![board, until], |row| Ok(ticket_row(row)))?
        .map(|row| row?).collect::<Res<_>>()?;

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
        "SELECT e.ticket_id, e.id, e.type, e.data, e.created_at
         FROM tickets t JOIN ticket_events e ON e.ticket_id = t.id
         WHERE t.board_id = ?1 AND t.created_at < ?2 AND (
             e.type IN ('created', 'moved', 'archived', 'restored', 'tagged') OR
             (e.created_at < ?2 AND e.type IN ('closed', 'reopened', 'claimed', 'assigned', 'released', 'force_released', 'assignees_changed', 'reviewers_changed')) OR
             (?3 AND e.type = 'commented' AND e.created_at < ?2))
         ORDER BY e.ticket_id, e.created_at, e.id",
    )?;
    let mut cursor = 0;
    for row in query.query_map(params![board, until, include_comments], |row| Ok(event_row(row)))? {
        let (id, mut event) = row??;
        while tickets[cursor].id < id {
            cursor += 1;
        }
        if event.kind == "commented" {
            event.comment_author = event.data["id"].as_i64().and_then(|id| comments.remove(&id)).and_then(|(_, _, author)| author);
        }
        tickets[cursor].events.push(event);
    }
    // A comment row is evidence even if an imported history lacks its event.
    for (id, at, author) in comments.into_values() {
        if author.is_some() && let Ok(index) = tickets.binary_search_by_key(&id, |ticket| ticket.id) {
            tickets[index].events.push(Event { id: None, at, kind: "commented".into(), data: Value::Null, comment_author: author });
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
    /// The recorded ID of a column that was removed from the workflow.
    pub historical_id: Option<i64>,
    pub board_id: i64,
    pub name: String,
    pub position: Option<i64>,
    pub finished: Option<bool>,
    legacy_finished: bool,
    pub aliases: BTreeSet<String>,
}

pub(super) struct Columns {
    pub list: Vec<Column>,
    board_id: i64,
    portfolio: bool,
    ids: HashMap<i64, ColumnIndex>,
    legacy: HashMap<String, ColumnIndex>,
}

impl Columns {
    pub fn load(ctx: &Ctx, board: i64, tickets: &[Ticket], status: &StatusHistory, portfolio: bool) -> Res<Self> {
        let mut query = ctx.tx.prepare("SELECT id, name, position, finished FROM columns WHERE board_id = ?1 ORDER BY position, id")?;
        let mut columns = Self { list: Vec::new(), board_id: board, portfolio, ids: HashMap::new(), legacy: HashMap::new() };
        let mut known_names = HashMap::new();
        let mut frozen_names: HashMap<String, i64> = HashMap::new();
        let mut evidence: HashMap<&str, NameEvidence<'_>> = HashMap::new();
        for row in query.query_map([board], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get(2)?, r.get(3)?)))? {
            let (id, name, position, finished) = row?;
            known_names.insert(name.to_ascii_lowercase(), id);
            columns.ids.insert(id, columns.list.len());
            let key = columns.key(format!("column:{id}"));
            columns.list.push(Column { key, id: Some(id), historical_id: None, board_id: board, name, position, finished, legacy_finished: false, aliases: BTreeSet::new() });
        }
        let mut query = ctx.tx.prepare("SELECT column_id, name FROM legacy_finished_columns WHERE board_id = ?1")?;
        for row in query.query_map([board], |r| Ok((r.get(0)?, r.get::<_, String>(1)?)))? {
            let (id, name) = row?;
            frozen_names.insert(name.to_ascii_lowercase(), id);
            let index = columns.ids.get(&id).copied().unwrap_or_else(|| columns.historical(Some(id), &name));
            columns.alias(index, &name);
            columns.list[index].legacy_finished = true;
            if columns.list[index].id.is_none() {
                columns.list[index].finished = Some(true);
            }
        }
        for ticket in tickets {
            let mut previous = None;
            let mut remap = ticket.legacy.as_ref();
            for event in &ticket.events {
                if matches!(event.kind.as_str(), "created" | "moved") && !status.legacy(event)
                    && let Some(legacy) = remap.take()
                {
                    previous = Some((legacy.after_remap(previous, &mut evidence), status.cutover));
                }
                let next = match event.kind.as_str() {
                    "created" => endpoint(&event.data, "column", "column_id"),
                    "moved" => {
                        if let Some(from) = endpoint(&event.data, "from", "from_column_id") {
                            columns.observe(from, &mut evidence);
                            if let Some((previous, _)) = previous {
                                link(&mut evidence, previous, from);
                            }
                        }
                        endpoint(&event.data, "to", "to_column_id")
                    }
                    _ => continue,
                };
                if let Some(next) = next {
                    columns.observe(next, &mut evidence);
                    previous = Some((next, event.at));
                }
            }
            if let Some(legacy) = remap {
                previous = Some((legacy.after_remap(previous, &mut evidence), status.cutover));
            }
            if let Some((previous, _)) = previous {
                link(&mut evidence, previous, Endpoint { id: Some(ticket.column), name: "" });
            }
        }
        // A removed destination usually has a name in a later move out of it.
        // An imported history can lack that move, so keep the snapshot ID resolvable.
        for legacy in tickets.iter().filter_map(|ticket| ticket.legacy.as_ref()) {
            if !columns.ids.contains_key(&legacy.to) {
                columns.historical(Some(legacy.to), &format!("Column {}", legacy.to));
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
                    let lower = name.to_ascii_lowercase();
                    // New moves carry IDs. An old name can belong to a different
                    // column now, so use the frozen name for the old destination.
                    if let Some(&id) = frozen_names.get(&lower) {
                        anchors.insert(id);
                    } else if let Some(&id) = known_names.get(&lower) {
                        anchors.insert(id);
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
        let key = self.key(key);
        self.list.push(Column { key, id: None, historical_id: id, board_id: self.board_id, name: name.into(), position: None, finished: None, legacy_finished: false, aliases: BTreeSet::new() });
        index
    }

    fn key(&self, key: String) -> String {
        if self.portfolio { format!("board:{}:{key}", self.board_id) } else { key }
    }

    fn alias(&mut self, index: ColumnIndex, name: &str) {
        if self.list[index].name != name {
            self.list[index].aliases.insert(name.into());
        }
    }

    fn resolve(&self, column: Endpoint<'_>) -> ColumnIndex {
        column.id.map_or_else(|| self.legacy[column.name], |id| self.ids[&id])
    }

    fn legacy_finished(&self, column: ColumnIndex) -> bool {
        self.list[column].legacy_finished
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
    pub closures: Vec<Time>,
    pub work_to_close_ms: Option<i64>,
    pub rework: Vec<Time>,
    pub visits: HashMap<ColumnIndex, i64>,
    pub intervals: Vec<Interval>,
    pub waiting: Option<Waiting>,
    pub tags: Vec<String>,
    pub participants: BTreeSet<String>,
    pub people: Vec<PersonFact>,
}

pub(super) struct Interval {
    pub column: ColumnIndex,
    pub start: Time,
    pub end: Time,
    pub open: bool,
}

pub(super) struct Waiting {
    pub column: ColumnIndex,
    pub entered: Time,
    pub active_ms: i64,
    pub open: bool,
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
    closed_since: Option<Time>,
    earlier_closures: Vec<(Time, Time)>,
    legacy_closure_seen: bool,
    legacy_occupancy: bool,
    participating: bool,
    selected_by_person: bool,
    work_start: Option<Time>,
    assignments: BTreeMap<String, Time>,
    last_assignment: BTreeMap<String, Time>,
    reviewers: BTreeMap<String, (Time, bool)>,
    reviewed_assignments: BTreeSet<String>,
}

#[derive(Clone, Copy)]
enum Step<'a> {
    Recorded(usize, &'a Event),
    LegacyClose(Time, i64),
    Remap(Time, i64),
}

impl Step<'_> {
    fn order(self, status: &StatusHistory) -> (Time, i64, i32) {
        match self {
            Self::Recorded(_, event) => (event.at, event.id.unwrap_or(i64::MAX), 0),
            Self::LegacyClose(at, _) => (at, status.last_legacy_event, 1),
            Self::Remap(at, _) => (at, status.last_legacy_event, 2),
        }
    }
}

pub(super) fn replay(ticket: Ticket, options: &Options, columns: &Columns, people: &People, status: &StatusHistory) -> Option<Facts> {
    // A terminal visit can establish an ambiguous old column name. Use the
    // migration snapshot or next explicit move to anchor pre-cutover history.
    // Moves after the requested window still provide that evidence.
    let current_column = columns.ids[&ticket.column];
    let last_legacy_move = ticket.events.iter().rposition(|event| status.legacy(event) && column_move(event).is_some());
    let mut modern_moves = ticket.events.iter().enumerate().filter(|(_, event)| !status.legacy(event) && column_move(event).is_some());
    let first_modern_move = modern_moves.next();
    let last_modern_move = modern_moves.next_back().or(first_modern_move).map(|(index, _)| index);
    let old_terminal = if let Some(legacy) = &ticket.legacy {
        last_legacy_move.filter(|&index| ticket.events[index].at >= legacy.closed_at).map(|_| columns.ids[&legacy.from])
    } else if let Some((_, event)) = first_modern_move {
        endpoint(&event.data, "from", "from_column_id").map(|from| columns.resolve(from))
    } else {
        Some(current_column)
    };
    let initial = if last_legacy_move.is_some() || last_modern_move.is_some() || ticket.legacy.is_some() {
        ticket.events.iter().find_map(|event| match event.kind.as_str() {
            "created" => endpoint(&event.data, "column", "column_id"),
            "moved" => endpoint(&event.data, "from", "from_column_id"),
            _ => None,
        }).map_or_else(
            || ticket.legacy.as_ref().map_or(current_column, |legacy| columns.ids[&legacy.to]),
            |endpoint| columns.resolve(endpoint),
        )
    } else {
        current_column
    };
    let active = !ticket.archived || ticket.events.iter().any(|event| event.kind == "archived");
    let tags = ticket.tags(options.period.until);
    let mut replay = Replay {
        options, people, columns,
        facts: Facts {
            id: ticket.id, created: ticket.created, closures: Vec::new(), work_to_close_ms: None, rework: Vec::new(), visits: HashMap::new(),
            intervals: Vec::new(), waiting: None, tags, participants: BTreeSet::new(), people: Vec::new(),
        },
        visit: Visit::new(initial, ticket.created, active),
        active,
        closed_since: None,
        earlier_closures: Vec::new(),
        legacy_closure_seen: false,
        legacy_occupancy: false,
        participating: options.period.contains(ticket.created),
        selected_by_person: false,
        work_start: None,
        assignments: BTreeMap::new(),
        last_assignment: BTreeMap::new(),
        reviewers: BTreeMap::new(),
        reviewed_assignments: BTreeSet::new(),
    };
    if !ticket.events.iter().any(|event| event.kind == "created") {
        let legacy = ticket.legacy.is_none() && ticket.events.iter().any(|event| status.legacy(event));
        replay.enter(ticket.created, legacy);
    }
    let mut steps: Vec<_> = ticket.events.iter().enumerate().map(|(index, event)| Step::Recorded(index, event)).collect();
    if let Some(legacy) = &ticket.legacy {
        // A backfill supplies a closure time when old events are incomplete.
        // Remapping the column only changes the placement of that closed ticket.
        steps.push(Step::LegacyClose(legacy.closed_at.max(ticket.created), legacy.from));
        steps.push(Step::Remap(status.cutover, legacy.to));
        steps.sort_by_key(|step| step.order(status));
    }
    for step in steps.into_iter().take_while(|step| step.order(status).0 < options.period.until) {
        match step {
            Step::Recorded(index, event) => {
                let terminal_column = if Some(index) == last_legacy_move {
                    old_terminal
                } else if Some(index) == last_modern_move {
                    Some(current_column)
                } else {
                    None
                };
                replay.event(event, terminal_column, status.legacy(event));
            }
            Step::LegacyClose(at, from) if replay.closed_since.is_none() => {
                replay.end_visit(at);
                replay.visit = Visit::new(columns.ids[&from], at, false);
                replay.enter(at, true);
            }
            Step::Remap(at, to) => {
                replay.pause_visit(at);
                replay.visit = Visit::new(columns.ids[&to], at, false);
                replay.legacy_occupancy = false;
            }
            Step::LegacyClose(_, _) => {}
        }
    }
    replay.finish()
}

impl Replay<'_> {
    fn event(&mut self, event: &Event, terminal_column: Option<ColumnIndex>, legacy: bool) {
        if event.kind == "moved" {
            if let Some(to) = column_move(&event) {
                let to = terminal_column.unwrap_or_else(|| self.columns.resolve(to));
                self.move_to(to, event.at, legacy);
            }
            return;
        }
        let Event { at, kind, data, comment_author, .. } = event;
        let at = *at;
        match kind.as_str() {
            "created" => {
                for assignee in names(&data["assignees"]).chain(data["assignee"].as_str()) {
                    self.assign(assignee, at);
                }
                for reviewer in names(&data["reviewers"]) {
                    self.reviewers.insert(reviewer.into(), (at, false));
                }
                self.enter(at, legacy);
            }
            "archived" => {
                self.pause_visit(at);
                self.active = false;
            }
            "restored" => {
                self.active = true;
                self.resume_visit(at);
            }
            "closed" => {
                if self.closed_since.is_none() {
                    self.end_visit(at);
                    self.close(at, false);
                }
            }
            "reopened" if self.closed_since.is_some() => {
                self.pause_visit(at);
                self.reopen(at);
                self.enter(at, false);
            }
            "claimed" | "assigned" | "released" | "force_released" | "assignees_changed" => self.change_assignments(kind, data, at),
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
                    self.comment(name, at);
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
                    self.facts.intervals.push(Interval { column: self.visit.column, start, end: at, open: self.closed_since.is_none() });
                }
            }
        }
    }

    fn resume_visit(&mut self, at: Time) {
        // Keep the historical series for old finished destinations. Ordinary
        // workflow occupancy pauses while a ticket is closed.
        if self.active && (self.closed_since.is_none() || self.legacy_occupancy) {
            self.visit.active_since.get_or_insert(at);
            self.visit.was_active = true;
        }
    }

    fn end_visit(&mut self, at: Time) {
        self.pause_visit(at);
        if self.options.period.contains(at) && self.visit.was_active && self.options.detailed {
            *self.facts.visits.entry(self.visit.column).or_default() += self.visit.elapsed;
        }
        self.visit.elapsed = 0;
        self.visit.was_active = false;
    }

    fn move_to(&mut self, to: ColumnIndex, at: Time, legacy: bool) {
        let from = self.visit.column;
        self.end_visit(at);
        if self.options.period.contains(at) {
            self.participating = true;
            if (legacy || self.closed_since.is_none())
                && let (Some(from), Some(to)) = (self.columns.list[from].position, self.columns.list[to].position)
                && to < from
            {
                self.facts.rework.push(at);
                self.credit(at, |_, _, _| Some(Metric::Rework));
            }
        }
        self.visit = Visit::new(to, at, false);
        self.enter(at, legacy);
    }

    fn enter(&mut self, at: Time, legacy: bool) {
        if legacy {
            self.legacy_occupancy = self.columns.legacy_finished(self.visit.column);
            if self.legacy_occupancy {
                self.close(at, true);
            } else {
                self.reopen(at);
            }
        }
        self.resume_visit(at);
        if self.closed_since.is_some() {
            return;
        }
        let column = &self.columns.list[self.visit.column];
        if self.options.work.is_some() && self.options.work == column.id {
            self.work_start.get_or_insert(at);
        }
        if self.options.review.is_some() && self.options.review == column.id && self.options.period.contains(at) {
            self.credit(at, |replay, name, start| {
                replay.reviewed_assignments.insert(name.into()).then_some(Metric::AssignmentToReview((at - start).num_milliseconds()))
            });
        }
    }

    fn close(&mut self, at: Time, legacy: bool) {
        if self.closed_since.is_some() {
            return;
        }
        self.closed_since = Some(at);
        let repeated_legacy_closure = legacy && self.legacy_closure_seen;
        self.legacy_closure_seen |= legacy;
        if repeated_legacy_closure || !self.options.period.contains(at) {
            return;
        }
        self.participating = true;
        if self.facts.closures.is_empty() {
            self.facts.work_to_close_ms = self.work_start.map(|start| self.open_work_ms(start, at));
            self.credit(at, |_, _, _| Some(Metric::Finished));
            self.credit(at, |replay, _, start| Some(Metric::AssignmentToFinished(replay.open_work_ms(start, at))));
        }
        self.facts.closures.push(at);
    }

    fn reopen(&mut self, at: Time) {
        if let Some(start) = self.closed_since.take() {
            self.earlier_closures.push((start, at));
            self.legacy_occupancy = false;
        }
    }

    fn open_work_ms(&self, start: Time, at: Time) -> i64 {
        let closed_ms: i64 = self.earlier_closures.iter().rev().take_while(|(_, end)| *end > start)
            .map(|(closed, reopened)| (*reopened - start.max(*closed)).num_milliseconds()).sum();
        (at - start).num_milliseconds() - closed_ms
    }

    fn credit(&mut self, at: Time, mut metric: impl FnMut(&mut Self, &str, Time) -> Option<Metric>) {
        if !self.options.detailed {
            return;
        }
        let assignments = if self.assignments.is_empty() { &self.last_assignment } else { &self.assignments };
        let eligible: Vec<_> = assignments.iter()
            .filter(|(name, _)| self.matches(name, at))
            .map(|(name, start)| (name.clone(), *start))
            .collect();
        for (name, start) in eligible {
            if let Some(metric) = metric(self, &name, start) {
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
            if self.active && self.closed_since.is_none() && self.options.detailed && self.matches(&name, at) {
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
        let open = self.closed_since.is_none();
        if self.active && (open || self.legacy_occupancy) {
            self.facts.waiting = Some(Waiting { column: self.visit.column, entered: self.visit.entered, active_ms: self.visit.elapsed, open });
        }
        Some(self.facts)
    }
}

fn names(data: &Value) -> impl Iterator<Item = &str> {
    data.as_array().into_iter().flatten().filter_map(Value::as_str)
}
