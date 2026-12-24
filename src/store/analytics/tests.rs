use super::*;

const DAY: f64 = 86_400.0;
const AMBER: &str = "maker-1";
const BIRCH: &str = "maker-2";

fn at(day: i64) -> String {
    format!("2025-01-{day:02}T00:00:00.000Z")
}

struct Board {
    store: Store,
    token: String,
    actor: i64,
    reviewer: i64,
    columns: Vec<i64>,
}

impl Board {
    fn new(finished: bool) -> Self {
        Self::open(Path::new(":memory:"), finished)
    }

    fn open(path: &Path, finished: bool) -> Self {
        let store = Store::open(path).unwrap();
        let maker = store.register_agent("maker", Some("new-model"), None).unwrap();
        let other = store.register_agent("maker", Some("other-model"), None).unwrap();
        let board = store.call("board.create", Some(&maker.token), json!({
            "name": "Workshop", "columns": ["Queue", "Work", "Review", "Shipped"],
            "finished_columns": finished.then_some(["Shipped"]),
        })).unwrap();
        let columns = board["columns"].as_array().unwrap().iter().map(|c| c["id"].as_i64().unwrap()).collect();
        let actor = maker.user["id"].as_i64().unwrap();
        let reviewer = other.user["id"].as_i64().unwrap();
        Self { store, token: maker.token, actor, reviewer, columns }
    }

    fn stats(&self, args: Value) -> Value {
        let mut args = args;
        args["board"] = json!("Workshop");
        if args["since"].is_null() {
            args["since"] = json!(at(1));
        }
        if args["until"].is_null() {
            args["until"] = json!(at(9));
        }
        self.store.call("board.stats", Some(&self.token), args).unwrap()
    }

    fn change_at(&self, op: &str, args: Value, at: &str) -> Value {
        let id = args["id"].as_i64().unwrap();
        let result = self.store.call(op, Some(&self.token), args).unwrap();
        self.store.db().execute("UPDATE ticket_events SET created_at = ?1 WHERE
            id = (SELECT max(id) FROM ticket_events WHERE ticket_id = ?2)", params![at, id]).unwrap();
        result
    }

    fn mark_legacy_history(&self, db: &Connection) {
        db.execute_batch("UPDATE meta SET value = (SELECT max(id) FROM ticket_events)
            WHERE key = 'ticket_status_legacy_event_id';
            INSERT INTO legacy_finished_columns SELECT id, board_id, name FROM columns WHERE finished;").unwrap();
    }

    fn fill(&self, count: i64) {
        let mut db = self.store.db();
        let tx = db.transaction().unwrap();
        let [queue, work, review, shipped] = self.columns[..] else { unreachable!() };
        self.ticket(&tx, 1, shipped, 1);
        self.event(&tx, 1, &at(1), "created", json!({ "column": "Queue", "assignee": AMBER }));
        self.move_ticket(&tx, 1, 2, "Queue", "Work");
        self.move_ticket(&tx, 1, 3, "Work", "Old Review");
        self.event(&tx, 1, "2025-01-03T06:00:00.000Z", "released", json!({ "from": AMBER, "to": null }));
        self.move_ticket(&tx, 1, 4, "Review", "Work");
        self.event(&tx, 1, "2025-01-04T12:00:00.000Z", "assignees_changed", json!({ "added": [AMBER], "removed": [] }));
        self.move_ticket(&tx, 1, 5, "Work", "Review");
        self.event(&tx, 1, "2025-01-05T12:00:00.000Z", "assignees_changed", json!({ "added": [], "removed": [AMBER] }));
        self.move_ticket(&tx, 1, 6, "Review", "Shipped");
        self.move_ticket(&tx, 1, 7, "Shipped", "Work");
        self.event(&tx, 1, &at(7), "claimed", json!({ "from": null, "to": BIRCH }));
        self.move_ticket(&tx, 1, 8, "Work", "Shipped");
        self.event(&tx, 1, &at(1), "tagged", json!({ "to": ["first"] }));
        self.event(&tx, 1, &at(8), "tagged", json!({ "to": ["fast"] }));

        self.ticket(&tx, 2, shipped, 2);
        self.event(&tx, 2, &at(2), "created", json!({
            "column": "Work", "column_id": work, "assignees": [AMBER, BIRCH], "reviewers": [BIRCH],
        }));
        self.comment(&tx, 2, "2025-01-02T12:00:00.000Z", self.reviewer);
        self.event(&tx, 2, "2025-01-03T12:00:00.000Z", "archived", json!({}));
        self.event(&tx, 2, "2025-01-04T12:00:00.000Z", "restored", json!({}));
        self.move_ticket(&tx, 2, 5, "Work", "Review");
        self.move_ticket(&tx, 2, 7, "Review", "Shipped");
        self.event(&tx, 2, &at(7), "reviewers_changed", json!({ "added": [], "removed": [BIRCH] }));
        self.event(&tx, 2, "2025-01-07T12:00:00.000Z", "reviewers_changed", json!({ "added": [BIRCH], "removed": [] }));
        self.comment(&tx, 2, &at(8), self.reviewer);
        tx.execute("INSERT INTO ticket_tags VALUES (2, 'fast')", []).unwrap();

        self.ticket(&tx, 3, work, 1);
        self.event(&tx, 3, &at(1), "created", json!({ "column": "Queue", "column_id": queue, "assignee": null }));
        self.move_ticket(&tx, 3, 5, "Queue", "Work");
        self.event(&tx, 3, &at(6), "moved", json!({ "from": "Work", "to": "Work", "from_position": 1, "to_position": 0 }));
        self.event(&tx, 3, &at(7), "claimed", json!({ "from": null, "to": BIRCH }));

        for id in 4..=count {
            self.ticket(&tx, id, review, 1);
            self.event(&tx, id, &at(1), "created", json!({ "column": "Work", "assignee": null }));
            self.move_ticket(&tx, id, 2, "Work", "Review");
        }

        tx.execute("DELETE FROM model_history WHERE user_id = ?1", [self.actor]).unwrap();
        tx.execute("INSERT INTO model_history (user_id, previous_model, model, changed_at) VALUES (?1, 'old-model', 'new-model', '2025-01-05T12:00:00.000Z')",
            [self.actor]).unwrap();
        self.mark_legacy_history(&tx);
        tx.commit().unwrap();
    }

    fn ticket(&self, db: &Connection, id: i64, column: i64, day: i64) {
        self.ticket_on(db, id, 1, column, day);
    }

    fn ticket_on(&self, db: &Connection, id: i64, board: i64, column: i64, day: i64) {
        db.execute(
            "INSERT INTO tickets (id, board_id, column_id, position, title, description, author_id, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?1, 'Synthetic title', 'Synthetic description', ?4, ?5, ?5)",
            params![id, board, column, self.actor, at(day)],
        ).unwrap();
    }

    fn event(&self, db: &Connection, ticket: i64, at: &str, event: &str, data: Value) {
        db.execute("INSERT INTO ticket_events (ticket_id, actor_id, type, data, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![ticket, self.actor, event, data.to_string(), at]).unwrap();
    }

    fn move_ticket(&self, db: &Connection, ticket: i64, day: i64, from: &str, to: &str) {
        self.event(db, ticket, &at(day), "moved", json!({ "from": from, "to": to, "from_position": 0, "to_position": 0 }));
    }

    fn comment(&self, db: &Connection, ticket: i64, at: &str, author: i64) {
        db.execute("INSERT INTO comments (ticket_id, author_id, body, created_at) VALUES (?1, ?2, 'Synthetic comment', ?3)",
            params![ticket, author, at]).unwrap();
        self.event(db, ticket, at, "commented", json!({ "id": db.last_insert_rowid() }));
    }
}

#[test]
fn ticket_column_times_sums_repeated_visits_and_excludes_paused_time() {
    let board = Board::new(false);
    let [queue, work, review, _] = board.columns[..] else { unreachable!() };
    {
        let db = board.store.db();
        board.ticket(&db, 1, queue, 1);
        board.event(&db, 1, &at(1), "created", json!({ "column": "Queue", "column_id": queue }));
        board.move_ticket(&db, 1, 2, "Queue", "Work");
        board.move_ticket(&db, 1, 3, "Work", "Review");
        board.move_ticket(&db, 1, 4, "Review", "Work");
        board.event(&db, 1, &at(5), "closed", json!({}));
        board.move_ticket(&db, 1, 6, "Work", "Queue");
        board.event(&db, 1, &at(7), "reopened", json!({}));
        board.event(&db, 1, &at(8), "archived", json!({}));
        board.event(&db, 1, &at(9), "restored", json!({}));

        board.ticket(&db, 2, work, 1);
        board.event(&db, 2, &at(1), "created", json!({ "column": "Queue", "column_id": queue }));
        board.move_ticket(&db, 2, 2, "Queue", "Work");
        board.event(&db, 2, &at(3), "archived", json!({}));
        db.execute("UPDATE tickets SET archived_at = ?1 WHERE id = 2", [at(3)]).unwrap();
    }
    let person = board.store.register("riley", true).unwrap();
    let first = board.store.call("ticket.column-times", Some(&person.token), json!({ "id": 1 })).unwrap();
    let active_ms = (time(first["as_of"].as_str().unwrap()).unwrap() - time(&at(9)).unwrap()).num_milliseconds();
    let column = |id, name, seconds, active| json!({ "key": format!("column:{id}"), "column_id": id, "name": name,
        "seconds": seconds, "active": active });
    assert_eq!(first["ticket_id"], 1);
    assert_eq!(first["columns"], json!([
        column(queue, "Queue", seconds(TimeDelta::days(2).num_milliseconds() + active_ms), true),
        column(work, "Work", 2.0 * DAY, false), column(review, "Review", DAY, false),
    ]));
    let archived = board.store.call("ticket.column-times", Some(&person.token), json!({ "id": 2 })).unwrap();
    assert_eq!(archived["columns"], json!([column(queue, "Queue", DAY, false), column(work, "Work", DAY, false)]));
    let missing = board.store.call("ticket.column-times", Some(&person.token), json!({ "id": 73 })).unwrap_err();
    assert_eq!((missing.code, missing.message.as_str()), ("NOT_FOUND", "Ticket 73 was not found."));
    assert_eq!(board.store.call("ticket.column-times", None, json!({ "id": 1 })).unwrap_err().code, "AUTH_REQUIRED");
}

#[test]
fn ticket_column_times_keeps_historical_columns_and_omits_legacy_closed_time() {
    let board = Board::new(true);
    let [queue, _, review, shipped] = board.columns[..] else { unreachable!() };
    {
        let db = board.store.db();
        board.ticket(&db, 1, review, 1);
        board.event(&db, 1, &at(1), "created", json!({ "column": "Queue", "column_id": queue }));
        board.event(&db, 1, &at(2), "moved", json!({ "from": "Queue", "from_column_id": queue, "to": "Intake" }));
        board.event(&db, 1, &at(3), "moved", json!({ "from": "Intake", "to": "Retired", "to_column_id": 9000 }));
        board.event(&db, 1, &at(4), "moved", json!({ "from": "Retired", "from_column_id": 9000, "to": "Shipped", "to_column_id": shipped }));
        board.mark_legacy_history(&db);
        db.execute("UPDATE meta SET value = ?1 WHERE key = 'ticket_status_cutover_at'", [at(5)]).unwrap();
        db.execute("INSERT INTO legacy_ticket_status VALUES (1, ?1, ?2, ?3)", params![shipped, review, at(4)]).unwrap();
        db.execute("UPDATE tickets SET closed_at = ?1 WHERE id = 1", [at(4)]).unwrap();
    }
    let timing = board.store.call("ticket.column-times", Some(&board.token), json!({ "id": 1 })).unwrap();
    assert_eq!(timing["columns"], json!([
        { "key": format!("column:{queue}"), "column_id": queue, "name": "Queue", "seconds": DAY, "active": false },
        { "key": "historical:Intake", "column_id": null, "name": "Intake", "seconds": DAY, "active": false },
        { "key": "column:9000", "column_id": 9000, "name": "Retired", "seconds": DAY, "active": false },
    ]));
}

#[test]
fn ticket_column_times_includes_the_current_column_at_zero_seconds() {
    let board = Board::new(false);
    let queue = board.columns[0];
    let me = board.store.authenticate(Some(&board.token)).unwrap();
    let mut db = board.store.db();
    let tx = db.transaction().unwrap();
    board.ticket(&tx, 1, queue, 1);
    board.event(&tx, 1, &at(1), "created", json!({ "column": "Queue", "column_id": queue }));
    let now = at(1);
    let time = time(&now).unwrap();
    let mut ctx = Ctx { command: "ticket column-times", tx: &tx, store: &board.store, me, now, time,
        events: Vec::new(), scrub: false, uploads: Vec::new(), fyi: false, counted: None };
    let args = Args(BTreeMap::from([("id".to_owned(), json!(1))]));
    let timing = ticket_column_times(&mut ctx, &args).unwrap();
    assert_eq!(timing, json!({ "ticket_id": 1, "as_of": at(1), "columns": [
        { "key": format!("column:{queue}"), "column_id": queue, "name": "Queue", "seconds": 0.0, "active": true },
    ] }));
}

#[test]
fn portfolio_without_boards_has_an_empty_report_and_drilldown() {
    let store = Store::open(Path::new(":memory:")).unwrap();
    let actor = store.register_agent("maker", Some("new-model"), None).unwrap();
    let stats = |args| store.call("board.stats-all", Some(&actor.token), args).unwrap();
    let report = stats(json!({ "full": true }));
    assert_eq!(report["since"], report["until"]);
    assert_eq!(report["boards"], json!([]));
    assert_eq!(report["series"], json!([]));
    assert_eq!(report["tokens"]["sum"]["total"], 0);
    assert_eq!(stats(json!({ "drilldown": report["summary"]["finished"]["key"],
        "since": report["since"], "until": report["until"] }))["data"], json!([]));
}

#[test]
fn portfolio_replays_uneven_boards_with_shared_filters_and_global_ticket_pages() {
    let fixture = Board::new(false);
    let call = |op, args| fixture.store.call(op, Some(&fixture.token), args).unwrap();
    let archived = call("board.create", json!({ "name": "All boards", "columns": ["Queue", "Work", "Review"] }));
    let archived_id = archived["id"].as_i64().unwrap();
    let archived_queue = archived["columns"][0]["id"].as_i64().unwrap();
    let archived_work = archived["columns"][1]["id"].as_i64().unwrap();
    let empty = call("board.create", json!({ "name": "Supply" }));
    let idle = call("board.create", json!({ "name": "Idle" }));
    let [queue, work, _, _] = fixture.columns[..] else { unreachable!() };

    {
        let db = fixture.store.db();
        for (id, board, column) in [(1, 1, work), (2, archived_id, archived_work), (3, 1, work),
            (4, archived_id, archived_queue), (5, 1, work), (6, 1, queue)]
        {
            fixture.ticket_on(&db, id, board, column, 2);
        }
        for (id, column, assignee) in [(1, "Review", Some(AMBER)), (2, "Work", Some(BIRCH)),
            (3, "Work", None), (4, "Retired", None), (5, "Work", Some(AMBER)), (6, "Retired", None)]
        {
            fixture.event(&db, id, &at(2), "created", json!({ "column": column, "assignee": assignee }));
        }
        db.execute("INSERT INTO ticket_tags VALUES (1, 'fast'), (2, 'fast'), (3, 'slow')", []).unwrap();
    }

    for (args, when) in [
        (json!({ "board": "Workshop", "input": 5 }), at(1)),
        (json!({ "board": "Supply", "input": 17 }), "2025-01-01T12:00:00.000Z".into()),
        (json!({ "tickets": [1, 2, 3], "shares": ["1", "2", "1"], "input": 32, "output": 12, "cached": 8 }), at(4)),
    ] {
        let id = call("tokens.report", args)["id"].as_i64().unwrap();
        fixture.store.db().execute("UPDATE token_reports SET created_at = ?1 WHERE id = ?2", params![when, id]).unwrap();
    }

    fixture.change_at("ticket.close", json!({ "id": 1 }), &at(3));
    fixture.change_at("ticket.close", json!({ "id": 2 }), &at(10));
    {
        let db = fixture.store.db();
        fixture.event(&db, 3, &at(3), "assigned", json!({ "to": AMBER }));
        // A move while closed is not rework. Two moves back in one day count once.
        for (when, from, to) in [
            ("2025-01-03T12:00:00.000Z", "Review", "Queue"),
            ("2025-01-04T01:00:00.000Z", "Queue", "Review"),
            ("2025-01-04T02:00:00.000Z", "Review", "Work"),
            ("2025-01-04T03:00:00.000Z", "Work", "Review"),
            ("2025-01-04T04:00:00.000Z", "Review", "Work"),
            ("2025-01-05T01:00:00.000Z", "Work", "Queue"),
            ("2025-01-05T02:00:00.000Z", "Queue", "Work"),
        ] {
            fixture.event(&db, 1, when, "moved", json!({ "from": from, "to": to }));
        }
        for id in [4, 6] {
            fixture.move_ticket(&db, id, 8, "Retired", "Queue");
        }
    }
    fixture.change_at("ticket.close", json!({ "id": 3 }), &at(5));
    fixture.change_at("ticket.close", json!({ "id": 5 }), &at(7));
    fixture.change_at("ticket.reopen", json!({ "id": 1 }), &at(4));
    fixture.change_at("ticket.close", json!({ "id": 1 }), &at(6));
    fixture.change_at("ticket.reopen", json!({ "id": 1 }), "2025-01-06T12:00:00.000Z");
    fixture.change_at("ticket.close", json!({ "id": 1 }), "2025-01-06T18:00:00.000Z");
    call("board.archive", json!({ "board": "All boards" }));

    let args = json!({ "until": at(11), "interval": "day" });
    let stats = |extra: Value| {
        let mut args = args.clone();
        args.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        call("board.stats-all", args)
    };
    let full = stats(json!({ "full": true }));
    assert_eq!(full["board_id"], Value::Null);
    assert_eq!(full["archive_scope"], "active_and_archived");
    assert_eq!(full["since"], at(1));
    assert_eq!(full["work_start"], "first_assignment");
    assert_eq!(full["ticket_count"], 6);
    assert_eq!(stats(json!({}))["summary"], full["summary"]);
    count(&full["summary"]["open"], 2, 2);
    count(&full["summary"]["finished"], 4, 4);
    count(&full["summary"]["rework_tickets"], 1, 1);
    duration(&full["summary"]["creation_to_finished"], 4, 4, 4.0, 8.0, 8.0);
    duration(&full["summary"]["work_start_to_finished"], 4, 4, 3.5, 8.0, 8.0);

    let rows = full["boards"].as_array().unwrap();
    assert_eq!(rows.iter().map(|row| row["ticket_count"].as_i64().unwrap()).collect::<Vec<_>>(), [4, 2, 0, 0]);
    assert_eq!(rows[0]["summary"]["creation_to_finished"]["median_seconds"], 3.0 * DAY);
    assert_eq!(rows[1]["summary"]["creation_to_finished"]["median_seconds"], 8.0 * DAY);
    assert_eq!(rows[1]["id"], archived_id);
    assert!(rows[1]["archived_at"].is_string());
    assert_eq!(rows[2]["id"], empty["id"]);
    assert_eq!(rows[3]["id"], idle["id"]);
    assert_eq!(stats(json!({ "drilldown": rows[1]["summary"]["finished"]["key"] }))["data"], json!([2]));
    let named = call("board.stats", json!({ "board": "All boards", "until": at(11) }));
    assert_eq!(named["board_id"], archived_id);
    assert_eq!(named["ticket_count"], 2);
    assert_eq!(named["since"], at(2));
    assert!(named["archive_scope"].is_null());

    let finished = &full["summary"]["finished"]["key"];
    let first = stats(json!({ "drilldown": finished, "limit": 2 }));
    assert_eq!(first["data"], json!([1, 2]));
    assert_eq!(first["next_after_id"], 2);
    let second = stats(json!({ "drilldown": finished, "limit": 2, "after_id": first["next_after_id"] }));
    assert_eq!(second["data"], json!([3, 5]));
    assert_eq!(second["next_after_id"], Value::Null);
    assert_eq!(stats(json!({ "drilldown": full["summary"]["open"]["key"] }))["data"], json!([4, 6]));

    let series = full["series"].as_array().unwrap();
    for (bucket, n) in [(2, 0), (3, 1), (4, 1)] {
        count(&series[bucket]["rework_tickets"], n, n);
    }
    count(&series[5]["finished"], 1, 1);
    assert_eq!(stats(json!({ "drilldown": series[3]["rework_tickets"]["key"] }))["data"], json!([1]));
    let columns = full["columns"].as_array().unwrap();
    let retired: Vec<_> = columns.iter().filter(|column| column["name"] == "Retired").collect();
    assert_eq!(retired.len(), 2);
    assert_ne!(retired[0]["key"], retired[1]["key"]);
    for (column, board, id) in [(retired[0], 1, 6), (retired[1], archived_id, 4)] {
        assert_eq!(column["board_id"], board);
        let occupancy = series[2]["columns"].as_array().unwrap().iter().find(|row| row["column_key"] == column["key"]).unwrap();
        assert_eq!(stats(json!({ "drilldown": occupancy["occupancy"]["key"] }))["data"], json!([id]));
        assert_eq!(stats(json!({ "drilldown": column["time_in_column"]["key"] }))["data"], json!([id]));
    }
    for (ticket, board) in [(4, archived_id), (6, 1)] {
        let row = full["oldest_open"].as_array().unwrap().iter().find(|row| row["id"] == ticket).unwrap();
        let column = columns.iter().find(|column| column["key"] == row["column_key"]).unwrap();
        assert_eq!(column["board_id"], board);
        assert_eq!(column["name"], "Queue");
    }

    let tokens = &full["tokens"];
    assert_eq!(tokens["sum"], json!({ "total": 66, "input": 54, "output": 12, "cached": 8, "self_reported": 66, "divided": 44 }));
    assert_eq!(tokens["no_ticket"]["total"], 22);
    assert_eq!(tokens["tickets"].as_array().unwrap().iter().map(|row| (row["id"].as_i64().unwrap(), row["tokens"]["total"].as_i64().unwrap()))
        .collect::<Vec<_>>(), [(2, 22), (1, 11), (3, 11)]);
    assert_eq!(rows.iter().map(|row| row["tokens"]["total"].as_i64().unwrap()).collect::<Vec<_>>(), [27, 22, 17, 0]);
    assert_eq!((&series[0]["tokens"], &series[3]["tokens"]), (&json!(22), &json!(44)));

    let mut filters = json!({ "full": true, "since": at(3), "until": at(8),
        "agents": [AMBER, BIRCH], "models": ["new-model"], "tags": ["fast"], "timezone": "America/Los_Angeles" });
    let filtered = stats(filters.clone());
    assert_eq!(filtered["since"], at(3));
    assert_eq!(filtered["timezone"], "America/Los_Angeles");
    assert_eq!(filtered["ticket_count"], 1);
    count(&filtered["summary"]["finished"], 1, 1);
    assert_eq!(filtered["tokens"]["sum"]["total"], 33);
    assert_eq!(filtered["tokens"]["no_ticket"]["total"], 0);
    filters["drilldown"] = filtered["summary"]["finished"]["key"].clone();
    assert_eq!(stats(filters)["data"], json!([1]));
}

fn count(value: &Value, n: i64, tickets: i64) {
    assert_eq!(value["count"], n, "{value}");
    assert_eq!(value["tickets"], tickets, "{value}");
}

fn duration(value: &Value, tickets: i64, samples: i64, median_days: f64, p90_days: f64, max_days: f64) {
    assert_eq!(value["tickets"], tickets, "{value}");
    assert_eq!(value["samples"], samples, "{value}");
    for (key, days) in [("median_seconds", median_days), ("p90_seconds", p90_days), ("max_seconds", max_days)] {
        assert_eq!(value[key].as_f64(), Some(days * DAY), "{value}");
    }
}

#[test]
fn board_flow_columns_waiting_and_drilldown() {
    let board = Board::new(true);
    board.fill(6);
    let short = board.stats(json!({}));
    assert!(short.get("series").is_none());
    assert_eq!(short["work_start"], "first_assignment");
    assert_eq!(short["ticket_count"], 6);
    duration(&short["summary"]["work_start_to_finished"], 2, 2, 5.0, 5.0, 5.0);

    let stats = board.stats(json!({ "full": true, "work_column": "Work", "review_column": "Review" }));
    assert_eq!(stats["unmapped_columns"], json!([]));
    assert_eq!(stats["work_column_id"], board.columns[1]);
    assert_eq!(stats["review_column_id"], board.columns[2]);
    assert_eq!(stats["work_start"], "column_entry");
    let summary = &stats["summary"];
    count(&summary["created"], 6, 6);
    count(&summary["finished"], 2, 2);
    count(&summary["open"], 4, 4);
    count(&summary["rework_tickets"], 1, 1);
    duration(&summary["creation_to_finished"], 2, 2, 5.0, 5.0, 5.0);
    duration(&summary["work_start_to_finished"], 2, 2, 4.5, 5.0, 5.0);
    let columns = &stats["columns"];
    assert_eq!(columns[2]["aliases"], json!(["Old Review"]));
    assert_eq!(stats["bottleneck_column_key"], columns[1]["key"]);
    duration(&columns[0]["time_in_column"], 2, 2, 2.5, 4.0, 4.0);
    duration(&columns[1]["time_in_column"], 5, 5, 1.0, 3.0, 3.0);
    duration(&columns[2]["time_in_column"], 2, 2, 2.0, 2.0, 2.0);
    duration(&columns[3]["time_in_column"], 1, 1, 1.0, 1.0, 1.0);
    duration(&columns[1]["waiting"], 1, 1, 4.0, 4.0, 4.0);
    duration(&columns[2]["waiting"], 3, 3, 7.0, 7.0, 7.0);
    duration(&columns[3]["waiting"], 2, 2, 1.5, 2.0, 2.0);
    assert_eq!(stats["oldest_open"][0]["id"], 3);
    assert_eq!(stats["oldest_open"][0]["age_seconds"].as_f64(), Some(8.0 * DAY));
    assert_eq!(stats["oldest_open"][0]["seconds_without_move"].as_f64(), Some(4.0 * DAY));
    assert_eq!(stats["longest_without_move"][0]["id"], 4);

    let series = &stats["series"];
    assert_eq!(stats["bucket"], "day");
    assert_eq!(series.as_array().unwrap().len(), 8);
    count(&series[0]["created"], 5, 5);
    count(&series[1]["created"], 1, 1);
    count(&series[2]["open"], 5, 5); // Ticket 2 was archived.
    count(&series[2]["columns"][2]["occupancy"], 4, 4);
    count(&series[3]["open"], 6, 6); // It was restored.
    count(&series[5]["finished"], 1, 1);
    count(&series[6]["finished"], 1, 1);
    count(&series[7]["finished"], 0, 0); // Ticket 1 already finished.
    assert_eq!(board.stats(json!({ "drilldown": series[2]["columns"][2]["occupancy"]["key"], "limit": 2 }))["data"], json!([1, 4]));
    let first = board.stats(json!({ "drilldown": summary["finished"]["key"], "limit": 1 }));
    assert_eq!(first["data"], json!([1]));
    assert_eq!(first["next_after_id"], 1);
    let second = board.stats(json!({ "drilldown": summary["finished"]["key"], "after_id": first["next_after_id"], "limit": 1 }));
    assert_eq!(second["data"], json!([2]));
    assert!(second["next_after_id"].is_null());
    assert!(!stats.to_string().contains("Synthetic"));
}

#[test]
fn people_model_history_tags_and_period_filters() {
    let board = Board::new(true);
    board.fill(6);
    let stats = board.stats(json!({ "full": true, "review_column": "Review" }));
    let amber = &stats["agents"][0];
    let birch = &stats["agents"][1];
    assert_eq!(amber["username"], AMBER);
    assert_eq!(amber["model"], "new-model");
    assert_eq!(amber["role"], "maker");
    count(&amber["metrics"]["finished"], 2, 2);
    count(&amber["metrics"]["rework_tickets"], 1, 1);
    duration(&amber["metrics"]["assignment_to_finished"], 2, 2, 3.25, 5.0, 5.0);
    duration(&amber["metrics"]["assignment_to_review"], 2, 2, 2.5, 3.0, 3.0);
    assert_eq!(birch["username"], BIRCH);
    count(&birch["metrics"]["finished"], 1, 1); // The claim after ticket 1's first finish cannot change its credit.
    count(&birch["metrics"]["open"], 1, 1);
    count(&birch["metrics"]["comments"], 2, 1);
    duration(&birch["metrics"]["review_request_to_response"], 1, 2, 0.5, 0.5, 0.5);
    duration(&birch["metrics"]["assignment_to_finished"], 1, 1, 5.0, 5.0, 5.0);
    let role = &stats["roles"][0]["metrics"];
    count(&role["finished"], 2, 2); // The two assignees share a ticket.
    duration(&role["assignment_to_finished"], 2, 3, 5.0, 5.0, 5.0);
    assert_eq!(stats["models"][1]["name"], "old-model");
    count(&stats["models"][1]["metrics"]["rework_tickets"], 1, 1);
    count(&stats["models"][0]["metrics"]["finished"], 2, 2);
    assert_eq!(stats["tags"][0]["name"], "fast");
    count(&stats["tags"][0]["summary"]["finished"], 2, 2);
    duration(&stats["tags"][0]["columns"][1]["time_in_column"], 2, 2, 2.5, 3.0, 3.0);

    let filters = json!({ "since": at(3), "until": at(7), "agents": [AMBER, BIRCH], "models": ["old-model"],
        "tags": ["missing", "first"], "full": true, "review_column": "Review" });
    let filtered = board.stats(filters.clone());
    assert_eq!(filtered["ticket_count"], 1);
    assert_eq!(filtered["series"], json!([]));
    count(&filtered["summary"]["created"], 0, 0);
    count(&filtered["summary"]["finished"], 1, 1);
    count(&filtered["summary"]["open"], 0, 0);
    duration(&filtered["summary"]["creation_to_finished"], 1, 1, 5.0, 5.0, 5.0);
    assert_eq!(filtered["agents"].as_array().unwrap().len(), 1);
    count(&filtered["agents"][0]["metrics"]["finished"], 0, 0); // Amber had switched models by the finish.
    let mut short_filters = filters;
    short_filters["full"] = json!(false);
    assert_eq!(board.stats(short_filters)["summary"], filtered["summary"]);
    let cross_match = board.stats(json!({ "agents": [BIRCH], "models": ["new-model"] }));
    assert_eq!(cross_match["ticket_count"], 0);

    let fallback = board.stats(json!({ "since": at(6), "until": at(7), "full": true, "tags": ["first"] }));
    count(&fallback["agents"][0]["metrics"]["finished"], 1, 1);
    duration(&fallback["agents"][0]["metrics"]["assignment_to_finished"], 1, 1, 1.5, 1.5, 1.5);
    count(&fallback["agents"][0]["metrics"]["rework_tickets"], 0, 0);
    for filter in [json!({ "agents": [AMBER] }), json!({ "models": ["new-model"] })] {
        let mut args = filter;
        args["since"] = json!(at(6));
        args["until"] = json!(at(7));
        args["tags"] = json!(["first"]);
        let short = board.stats(args.clone());
        args["full"] = json!(true);
        let full = board.stats(args);
        assert_eq!(short["ticket_count"], 0); // Credit alone does not select the ticket.
        assert_eq!(full["summary"], short["summary"]);
        assert_eq!(full["agents"], json!([]));
    }
    let late = board.stats(json!({ "since": at(3), "full": true, "agents": [BIRCH] }));
    duration(&late["agents"][0]["metrics"]["review_request_to_response"], 1, 1, 0.5, 0.5, 0.5);
}

#[test]
fn no_finished_column_and_empty_board() {
    let board = Board::new(false);
    let empty = board.stats(json!({ "full": true }));
    assert_eq!(empty["ticket_count"], 0);
    assert_eq!(empty["series"], json!([]));
    assert!(!empty["has_finished_columns"].as_bool().unwrap());
    count(&empty["summary"]["finished"], 0, 0);
    assert!(empty["columns"][0]["waiting"]["median_seconds"].is_null());
    board.fill(6);
    let no_finish = board.stats(json!({ "full": true }));
    count(&no_finish["summary"]["open"], 6, 6);
    assert_eq!(no_finish["summary"]["creation_to_finished"]["samples"], 0);
    assert_eq!(no_finish["summary"]["work_start_to_finished"]["samples"], 0);
    count(&no_finish["series"][7]["finished"], 0, 0);
    assert!(no_finish["agents"][0]["metrics"]["assignment_to_review"].is_null());
}

#[test]
fn ambiguous_old_names_stay_separate_and_new_ids_survive_name_reuse() {
    let board = Board::new(true);
    let [queue, _, review, shipped] = board.columns[..] else { unreachable!() };
    let db = board.store.db();
    for (id, column) in [(1, shipped), (2, review), (3, review), (4, review), (5, shipped)] {
        board.ticket(&db, id, column, 1);
    }
    board.event(&db, 1, &at(1), "created", json!({ "column": "Old" }));
    board.event(&db, 2, &at(1), "created", json!({ "column": "Old" }));
    board.event(&db, 3, &at(1), "created", json!({ "column": "Work", "column_id": queue }));
    board.event(&db, 3, &at(2), "moved", json!({ "from": "Queue", "from_column_id": queue, "to": "Review", "to_column_id": review }));
    board.event(&db, 4, &at(1), "created", json!({ "column": "Old" }));
    board.move_ticket(&db, 4, 3, "Old", "Review");
    board.event(&db, 5, &at(1), "created", json!({ "column": "Queue" }));
    board.move_ticket(&db, 5, 3, "Queue", "Old");
    board.move_ticket(&db, 5, 4, "Old", "Old"); // Reorder in the last column.
    board.mark_legacy_history(&db);
    drop(db);
    let stats = board.stats(json!({ "full": true }));
    assert_eq!(stats["unmapped_columns"], json!(["Old"]));
    duration(&stats["columns"][0]["time_in_column"], 2, 2, 1.5, 2.0, 2.0);
    assert_eq!(stats["columns"][0]["aliases"], json!(["Work"]));
    count(&stats["summary"]["open"], 3, 3);
    count(&stats["summary"]["finished"], 2, 2);
    count(&stats["series"][7]["open"], 3, 3);
    duration(&stats["columns"][3]["waiting"], 2, 2, 7.0, 8.0, 8.0);
    duration(&stats["columns"][4]["time_in_column"], 1, 1, 2.0, 2.0, 2.0);
    assert_eq!(stats["columns"][4]["waiting"]["tickets"], 0);
    let before_later_move = board.stats(json!({ "full": true, "until": at(2) }));
    duration(&before_later_move["columns"][4]["waiting"], 1, 1, 1.0, 1.0, 1.0);
    let open = board.stats(json!({ "drilldown": stats["summary"]["open"]["key"] }));
    assert_eq!(open["data"], json!([2, 3, 4]));
}

#[test]
fn close_reopen_and_move_without_a_finished_column() {
    let board = Board::new(false);
    let [queue, work, review, _] = board.columns[..] else { unreachable!() };
    {
        let db = board.store.db();
        board.ticket(&db, 1, work, 1);
        board.event(&db, 1, &at(1), "created", json!({ "column": "Work", "column_id": work, "assignees": [AMBER] }));
        db.execute("INSERT INTO ticket_tags VALUES (1, 'fast')", []).unwrap();
        for id in 2..=5 {
            board.ticket(&db, id, queue, 1);
        }
    }
    let id = json!({ "id": 1 });
    board.change_at("ticket.close", id.clone(), &at(3));
    let moved = board.change_at("ticket.move", json!({ "id": 1, "column": "Review" }), &at(4));
    assert_eq!(moved["status"], "closed");
    assert_eq!(moved["column_id"], review);
    board.change_at("ticket.reopen", id.clone(), &at(5));
    board.change_at("ticket.close", id.clone(), "2025-01-06T06:00:00.000Z");
    board.change_at("ticket.reopen", id.clone(), "2025-01-06T12:00:00.000Z");
    board.change_at("ticket.close", id, "2025-01-06T18:00:00.000Z");

    let before = board.stats(json!({ "until": at(3) }));
    count(&before["summary"]["open"], 5, 5);
    count(&before["summary"]["finished"], 0, 0);
    let closed = board.stats(json!({ "until": at(5), "full": true }));
    assert_eq!(closed["has_finished_columns"], false);
    count(&closed["summary"]["open"], 4, 4);
    count(&closed["summary"]["finished"], 1, 1);
    count(&closed["series"][3]["columns"][2]["occupancy"], 0, 0);
    assert_eq!(closed["columns"][2]["waiting"]["samples"], 0);
    assert_eq!(closed["oldest_open"].as_array().unwrap().len(), 4);

    let reopened = board.stats(json!({ "until": at(6), "full": true }));
    count(&reopened["summary"]["open"], 5, 5);
    count(&reopened["series"][4]["columns"][2]["occupancy"], 1, 1);
    duration(&reopened["columns"][2]["waiting"], 1, 1, 1.0, 1.0, 1.0);

    let all = board.stats(json!({ "full": true, "interval": "day" }));
    count(&all["summary"]["finished"], 1, 1);
    duration(&all["summary"]["creation_to_finished"], 1, 1, 2.0, 2.0, 2.0);
    duration(&all["columns"][1]["time_in_column"], 1, 1, 2.0, 2.0, 2.0);
    duration(&all["columns"][2]["time_in_column"], 1, 1, 1.5, 1.5, 1.5);
    count(&all["series"][2]["finished"], 1, 1);
    count(&all["series"][5]["finished"], 1, 1);
    count(&all["series"][5]["columns"][2]["occupancy"], 0, 0);
    assert_eq!(board.stats(json!({ "interval": "day", "drilldown": all["series"][5]["finished"]["key"] }))["data"], json!([1]));

    let late = board.stats(json!({ "since": at(5), "full": true }));
    count(&late["summary"]["finished"], 1, 1);
    duration(&late["summary"]["creation_to_finished"], 1, 1, 5.25, 5.25, 5.25);
    duration(&late["summary"]["work_start_to_finished"], 1, 1, 3.25, 3.25, 3.25);
    duration(&late["agents"][0]["metrics"]["assignment_to_finished"], 1, 1, 3.25, 3.25, 3.25);
    count(&late["tags"][0]["summary"]["finished"], 1, 1);
    assert_eq!(board.stats(json!({ "since": at(5), "drilldown": "board:finished" }))["data"], json!([1]));
}

#[test]
fn migrated_closures_survive_remap_and_reused_column_names() {
    let path = std::env::temp_dir().join(format!("lalia-analytics-upgrade-{}.sqlite", secret()));
    let mut board = Board::open(&path, true);
    let [queue, work, _, shipped] = board.columns[..] else { unreachable!() };
    {
        let db = board.store.db();
        db.execute_batch(include_str!("../../../tests/sql/before_33.sql")).unwrap();
        db.execute_batch(include_str!("../../../tests/sql/before_31.sql")).unwrap();
        db.pragma_update(None, "user_version", 30).unwrap();
        board.ticket(&db, 1, shipped, 1);
        board.event(&db, 1, &at(1), "created", json!({ "column": "Work" }));
        board.move_ticket(&db, 1, 3, "Work", "Shipped");
        board.ticket(&db, 2, shipped, 1);
        board.event(&db, 2, &at(1), "created", json!({ "column": "Queue", "column_id": queue }));
        db.execute("UPDATE tickets SET updated_at = ?1 WHERE id = 2", [at(4)]).unwrap();
        board.ticket(&db, 3, queue, 1);
        board.event(&db, 3, &at(1), "created", json!({ "column": "Queue" }));
        board.move_ticket(&db, 3, 2, "Queue", "Shipped");
        board.move_ticket(&db, 3, 5, "Shipped", "Queue");
        for id in 4..=5 {
            board.ticket(&db, id, work, 1);
        }
    }
    drop(board.store);
    board.store = Store::open(&path).unwrap();
    // Keep the actual migration snapshots and place the cutover on a fixed day.
    board.store.db().execute("UPDATE meta SET value = ?1 WHERE key = 'ticket_status_cutover_at'", [at(6)]).unwrap();
    let deleted = board.store.call("column.delete", Some(&board.token), json!({ "id": shipped }));
    deleted.unwrap();
    board.store.call("column.create", Some(&board.token), json!({ "board": "Workshop", "name": "Shipped", "finished": true })).unwrap();
    board.change_at("ticket.reopen", json!({ "id": 1 }), &at(7));
    board.change_at("ticket.close", json!({ "id": 1 }), &at(8));

    let historical = board.stats(json!({ "full": true, "until": at(6), "interval": "day" }));
    count(&historical["summary"]["finished"], 3, 3);
    count(&historical["summary"]["open"], 3, 3);
    let old_key = format!("column:{shipped}");
    let by_column = |day: usize| {
        historical["series"][day]["columns"].as_array().unwrap().iter().find(|col| col["column_key"] == old_key).unwrap()
    };
    count(&by_column(2)["occupancy"], 2, 2);
    count(&by_column(3)["occupancy"], 3, 3);
    assert_eq!(board.stats(json!({ "until": at(6), "interval": "day", "drilldown": by_column(3)["occupancy"]["key"] }))["data"], json!([1, 2, 3]));
    let migrated = board.stats(json!({ "full": true, "interval": "day" }));
    count(&migrated["series"][5]["open"], 3, 3);
    count(&migrated["series"][6]["open"], 4, 4);
    count(&migrated["series"][7]["open"], 3, 3);
    count(&migrated["series"][7]["finished"], 1, 1);
    let after = board.stats(json!({ "since": at(6), "drilldown": "board:finished" }));
    assert_eq!(after["data"], json!([1]));
    drop(board);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn period_bounds_do_not_round_across_events() {
    let board = Board::new(true);
    let db = board.store.db();
    board.ticket(&db, 1, board.columns[0], 1);
    board.event(&db, 1, &at(1), "created", json!({ "column": "Queue", "assignee": null }));
    drop(db);
    let until = board.stats(json!({ "since": "2024-12-31T23:59:59.999Z", "until": at(1) }));
    count(&until["summary"]["created"], 0, 0);
    let since = board.stats(json!({ "since": at(1), "until": "2025-01-01T00:00:00.001Z" }));
    count(&since["summary"]["created"], 1, 1);
    for bound in ["2025-01-01T00:00:00.000500Z", "2025-01-01T00:00:00.0000000001Z"] {
        for name in ["since", "until"] {
            let mut args = json!({ "board": "Workshop" });
            args[name] = json!(bound);
            let error = board.store.call("board.stats", Some(&board.token), args).unwrap_err();
            assert_eq!(error.code, "INVALID_INPUT");
            assert_eq!(error.extra["argument"], name);
        }
    }
}

#[test]
#[ignore = "manual release-mode timing with 10,000 synthetic tickets"]
fn time_board_stats_10_000_tickets() {
    let path = std::env::temp_dir().join(format!("lalia-analytics-timing-{}.sqlite", secret()));
    let board = Board::open(&path, true);
    board.fill(10_000);
    for (name, args) in [
        ("summary", json!({ "until": "2025-02-27" })),
        ("full", json!({ "full": true, "until": "2025-02-27" })),
    ] {
        let mut timings = Vec::new();
        for _ in 0..7 {
            let started = Instant::now();
            let result = board.stats(args.clone());
            assert_eq!(result["ticket_count"], 10_000);
            timings.push(started.elapsed().as_secs_f64() * 1000.0);
        }
        timings.sort_by(f64::total_cmp);
        eprintln!("{name}, 10,000 tickets, median {:.1} ms, range {:.1}–{:.1} ms (7 calls)", timings[3], timings[0], timings[6]);
    }
    drop(board);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn hours_add_up_to_their_day_in_the_time_zone() {
    let board = Board::new(true);
    board.fill(6);
    let stats = |args: Value| board.stats(args);
    // The end is one hour after midnight in UTC, so it is still January 8 in Los Angeles.
    let period = json!({ "since": "2025-01-01T00:00:00Z", "until": "2025-01-09T01:00:00Z", "full": true, "timezone": "america/los_angeles" });
    let with = |interval: &str| { let mut args = period.clone(); args["interval"] = interval.into(); stats(args) };
    let (days, hours) = (with("day"), with("hour"));
    assert_eq!((&days["bucket"], &hours["bucket"]), (&json!("day"), &json!("hour")));
    assert_eq!(hours["timezone"], "America/Los_Angeles");
    let list = |stats: &Value| stats["series"].as_array().unwrap().clone();
    assert_eq!((list(&days).len(), list(&hours).len()), (9, 193));
    assert_eq!(list(&days)[1]["since"], "2025-01-01T08:00:00.000Z");
    for day in list(&days) {
        let inside: Vec<_> = list(&hours).into_iter().filter(|hour| hour["since"].as_str() >= day["since"].as_str() && hour["until"].as_str() <= day["until"].as_str()).collect();
        for what in ["created", "finished"] {
            assert_eq!(inside.iter().map(|hour| hour[what]["count"].as_i64().unwrap()).sum::<i64>(), day[what]["count"].as_i64().unwrap(), "{what} {}", day["since"]);
        }
        let last = inside.last().unwrap();
        assert_eq!((&last["until"], &last["open"]["count"]), (&day["until"], &day["open"]["count"]));
    }
    assert_eq!(list(&days).iter().map(|day| day["created"]["count"].as_i64().unwrap()).sum::<i64>(), 6);

    // A key names a point, so the same options find its tickets.
    let hour = list(&hours).into_iter().find(|hour| hour["created"]["count"] == 1).unwrap();
    let mut behind = period.clone();
    behind["interval"] = "hour".into();
    behind["drilldown"] = hour["created"]["key"].clone();
    assert_eq!(stats(behind)["data"], json!([2]));

    let bucket = |until: &str| stats(json!({ "until": until, "full": true }));
    assert_eq!(bucket("2025-01-04T00:00:02Z")["bucket"], "hour", "three days, and the time that a request needs");
    assert_eq!(bucket("2025-01-05T00:00:00Z")["bucket"], "day");
    assert_eq!(bucket("2025-01-05T00:00:00Z")["timezone"], "UTC");
    for (key, args) in [("timezone", json!({ "timezone": "Mars/Base" })), ("interval", json!({ "interval": "hour", "until": at(20), "full": true }))] {
        let mut args = args;
        args["board"] = "Workshop".into();
        args["since"] = at(1).into();
        let error = board.store.call("board.stats", Some(&board.token), args).unwrap_err();
        assert_eq!((error.code, &error.extra["argument"]), ("INVALID_INPUT", &json!(key)));
    }
}
