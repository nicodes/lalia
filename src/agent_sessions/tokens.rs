//! Count the tokens in the sessions of an agent that no report covers yet.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Utc};
use rusqlite::{Connection, params};
use serde_json::{Value, json};

use super::Sessions;
use crate::error::{Error, Res, internal};
use crate::programs::{Counted, Session, Tokens};
use crate::registry;
use crate::store::tokens::{Count, Part, by_hand, covered, missing_note, participants};
use crate::store::{Store, stamp};

type Cache = HashMap<(String, Session), Counted>;

/// The time in which a session belongs to an account.
struct Span {
    program: String,
    session: Session,
    /// None means from the start of the session.
    since: Option<DateTime<Utc>>,
    until: Option<DateTime<Utc>>,
}

impl Sessions {
    pub fn report_tokens(&self, store: &Store, token: Option<&str>, input: Value) -> Res<Value> {
        if by_hand(&input) {
            return store.call("tokens.report", token, input);
        }
        let me = store.authenticate(token)?;
        // Hold the lock until the report is saved, so two reports never count the same tokens.
        let mut cache = self.counted.lock().expect("token count mutex");
        let counted = self.uncounted(store, &mut cache, me.id, None, None);
        store.call_with("tokens.report", token, input, vec![], Some(counted))
    }

    pub fn unreported_tokens(&self, store: &Store, token: Option<&str>, input: Value) -> Res<Value> {
        let mut answer = store.call("tokens.unreported", token, input.clone())?;
        let args = registry::validate(registry::find("tokens.unreported").expect("a known command"), input)?.args;
        let (since, until) = (time(args.opt("since"))?, time(args.opt("until"))?);
        for agent in answer["data"].as_array_mut().into_iter().flatten() {
            let user = store.db().query_row("SELECT id FROM users WHERE name = ?1", [agent["username"].as_str()], |r| r.get(0))?;
            self.count_unreported_agent(store, user, agent, since, until);
        }
        Ok(answer)
    }

    pub fn stats_with_unreported(&self, store: &Store, token: Option<&str>, op: &str, input: Value) -> Res<Value> {
        let mut answer = store.call(op, token, input.clone())?;
        let command = registry::find(op).expect("a known stats command");
        let args = registry::validate(command, input)?.args;
        let board = answer["board_id"].as_i64();
        let scope = if board.is_some() { "board_participants" } else { "portfolio_participants" };
        // The default is all linked history. Use the same effective end as reported stats.
        let since = args.opt("since").and_then(|_| answer["since"].as_str());
        let until = answer["until"].as_str();
        let (start, end) = (time(since)?, time(until)?);
        let names = args.list("agents").unwrap_or_default();
        let models = args.list("models").unwrap_or_default();
        // Release the database connection before asking the programs to read their logs.
        let roster = participants(&store.db(), board)?;
        let mut agents = Vec::new();
        for person in roster.into_iter().filter(|person| {
            (names.is_empty() || names.iter().any(|name| name.eq_ignore_ascii_case(&person.username)))
                && (models.is_empty() || person.model.as_deref().is_some_and(|model| models.contains(&model)))
        }) {
            let mut agent = person.row();
            self.count_unreported_agent(store, person.id, &mut agent, start, end);
            agents.push(agent);
        }
        answer["unattributed"] = json!({ "scope": scope, "since": since, "until": until, "agents": agents });
        Ok(answer)
    }

    fn count_unreported_agent(&self, store: &Store, user: i64, agent: &mut Value, since: Option<DateTime<Utc>>, until: Option<DateTime<Utc>>) {
        let mut cache = self.counted.lock().expect("token count mutex");
        if let Ok(count) = self.uncounted(store, &mut cache, user, since, until) {
            agent["state"] = "ok".into();
            agent["tokens"] = count.tokens.json();
            if let Some(note) = missing_note(count.missing) {
                agent["note"] = note.into();
            }
        }
    }

    fn uncounted(&self, store: &Store, cache: &mut Cache, user: i64, since: Option<DateTime<Utc>>, until: Option<DateTime<Utc>>) -> Res<Count> {
        let spans = {
            let db = store.db();
            let spans = spans(&db, user)?;
            spans.into_iter().map(|span| Ok((covered(&db, &span.program, &span.session)?, span))).collect::<Res<Vec<_>>>()?
        };
        let by_hand = "Give the numbers yourself with `--input` and `--output`.";
        if spans.is_empty() {
            return Err(Error::new("CONFLICT", format!("Your account has no linked session, so Lalia cannot count your tokens. Run `session link`, or wait some seconds if you did. {by_hand}")));
        }
        // Another program can mirror a session, without numbers. It does not hide the real one.
        let refuse = |span: &Span| {
            let name = self.program(&span.program).map_or(span.program.as_str(), |program| program.name());
            Err(Error::new("CONFLICT", format!("Lalia cannot count the tokens of your {name} session. {by_hand}")))
        };
        let mut has_numbers = false;
        let mut count = Count { tokens: Tokens::default(), parts: vec![], missing: 0 };
        let (mut answers, mut reported) = (HashMap::new(), HashSet::new());
        for (index, (covered, span)) in spans.iter().enumerate() {
            let program = self.program(&span.program);
            let counted = cache.entry((span.program.clone(), span.session.clone())).or_default();
            if !program.is_some_and(|program| program.count(&span.session, counted)) {
                // The newest session holds the work of now. An older log can be gone.
                if index == 0 {
                    return refuse(span);
                }
                count.missing += 1;
                continue;
            }
            if !counted.has_numbers {
                continue;
            }
            has_numbers = true;
            let mut start = span.since;
            if let Some(linked_at) = start
                && let Some((source, began)) = program.and_then(|program| program.fork_origin(&span.session))
                && began < linked_at
                && owns_fork_history(&store.db(), user, span, &source, began, linked_at)?
            {
                start = Some(began);
            }
            let mut part: Option<(DateTime<Utc>, DateTime<Utc>)> = None;
            for (id, (at, tokens)) in &counted.answers {
                // The store keeps milliseconds.
                let milli = at.timestamp_millis();
                if covered.iter().any(|(first, last)| (first.timestamp_millis()..=last.timestamp_millis()).contains(&milli)) {
                    reported.insert(id.clone());
                } else if start.is_none_or(|since| *at >= since) && span.until.is_none_or(|until| *at < until)
                    && since.is_none_or(|since| *at >= since) && until.is_none_or(|until| *at < until) {
                    answers.insert(id.clone(), *tokens);
                    part = Some(part.map_or((*at, *at), |(first, last)| (first.min(*at), last.max(*at))));
                }
            }
            if let Some((first, last)) = part {
                count.parts.push(Part { program: span.program.clone(), session: span.session.clone(), first, last });
            }
        }
        if !has_numbers {
            return refuse(&spans[0].1);
        }
        // An answer in two sessions of the account counts one time.
        for (id, tokens) in answers {
            if !reported.contains(&id) {
                count.tokens += tokens;
            }
        }
        Ok(count)
    }
}

fn time(at: Option<&str>) -> Res<Option<DateTime<Utc>>> {
    at.map(|at| DateTime::parse_from_rfc3339(at).map(|at| at.to_utc()).map_err(internal)).transpose()
}

/// Recover time before a verified fork's link only if the account owned the
/// source when the fork began and no other account held the fork before this link.
fn owns_fork_history(db: &Connection, user: i64, span: &Span, source: &Session, began: DateTime<Utc>, linked_at: DateTime<Utc>) -> Res<bool> {
    Ok(db.query_row(
        "SELECT coalesce((SELECT user_id FROM session_links
            WHERE program = ?1 AND session = ?2 AND file = ?3 AND linked_at <= ?4
            ORDER BY linked_at DESC, rowid DESC LIMIT 1) = ?5, 0)
         AND NOT EXISTS (SELECT 1 FROM session_links
            WHERE program = ?1 AND file = ?6 AND user_id != ?5 AND linked_at <= ?7)",
        params![span.program, source.id, source.file, stamp(began), user, span.session.file, stamp(linked_at)],
        |row| row.get(0),
    )?)
}

/// The sessions of an account, the newest first. The session of an agent that another agent
/// started is all its own work. Another session counts from its link, because the work
/// before can be for something else.
fn spans(db: &Connection, user: i64) -> Res<Vec<Span>> {
    let other = "FROM session_links o WHERE o.program = l.program AND o.user_id != l.user_id
        AND CASE WHEN l.file IS NULL THEN o.session = l.session ELSE o.file = l.file END";
    let mut query = db.prepare_cached(&format!("SELECT l.program, l.session, l.file,
            CASE WHEN EXISTS (SELECT 1 FROM agent_parents WHERE user_id = l.user_id AND parent_id IS NOT NULL)
                AND NOT EXISTS (SELECT 1 {other} AND o.linked_at <= l.linked_at) THEN NULL ELSE l.linked_at END,
            (SELECT min(o.linked_at) {other} AND o.linked_at > l.linked_at)
        FROM session_links l WHERE l.user_id = ?1 ORDER BY l.linked_at DESC, l.rowid"))?;
    let rows = query.query_map(params![user], |r| Ok((r.get(0)?, Session { id: r.get(1)?, file: r.get(2)? }, r.get(3)?, r.get(4)?)))?;
    rows.map(|row| {
        let (program, session, since, until): (_, _, Option<String>, Option<String>) = row?;
        Ok(Span { program, session, since: time(since.as_deref())?, until: time(until.as_deref())? })
    }).collect()
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::Write;
    use std::os::unix::fs::MetadataExt;
    use std::path::{Path, PathBuf};

    use chrono::TimeDelta;
    use super::*;
    use crate::store::{secret, stamp};

    struct World {
        home: PathBuf,
        store: Store,
        sessions: Sessions,
        start: DateTime<Utc>,
    }

    impl World {
        fn new() -> Self {
            let home = std::env::temp_dir().join(format!("lalia-tokens-{}", secret()));
            fs::create_dir_all(home.join(".claude/projects/demo/main/subagents")).unwrap();
            let store = Store::open(&home.join("store.db")).unwrap();
            let sessions = Sessions::new(Some(&home));
            Self { sessions, store, home, start: Utc::now() }
        }

        fn agent(&self, name: &str) -> (i64, String) {
            let created = self.store.register(name, false).unwrap();
            (created.user["id"].as_i64().unwrap(), created.token)
        }

        fn at(&self, minute: i64) -> DateTime<Utc> {
            self.start + TimeDelta::minutes(minute)
        }

        fn log(&self, session: &str) -> PathBuf {
            self.home.join(format!(".claude/projects/demo/{session}.jsonl"))
        }

        /// Write the lines of an answer: its ID, its minute, and new input, cache writes, cache reads and output.
        fn answer(&self, session: &str, id: &str, minute: i64, usage: [i64; 4], lines: usize) {
            let mut file = fs::OpenOptions::new().create(true).append(true).open(self.log(session)).unwrap();
            for part in 0..lines {
                writeln!(file, "{}", json!({ "type": "assistant", "timestamp": stamp(self.at(minute) + TimeDelta::seconds(part as i64)), "message": { "id": id, "usage": {
                    "input_tokens": usage[0], "cache_creation_input_tokens": usage[1], "cache_read_input_tokens": usage[2], "output_tokens": usage[3] } } })).unwrap();
            }
        }

        fn link(&self, user: i64, session: &str, minute: i64) {
            let file = fs::metadata(self.log(session)).unwrap();
            let id = format!("demo/{}", session.replace("subagents/", ""));
            self.store.db().execute("INSERT INTO session_links (user_id, link_id, program, session, file, linked_at) VALUES (?1, ?2, 'claude', ?3, ?4, ?5)",
                params![user, secret(), id, format!("{}:{}", file.dev() as i64, file.ino() as i64), stamp(self.at(minute))]).unwrap();
        }

        fn report(&self, token: &str, args: Value) -> Res<Value> {
            self.sessions.report_tokens(&self.store, Some(token), args)
        }

        fn total(&self, token: &str) -> i64 {
            self.report(token, json!({ "board": "Launch" })).unwrap()["tokens"]["total"].as_i64().unwrap()
        }
    }

    impl Drop for World {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.home as &Path);
        }
    }

    #[test]
    fn each_answer_counts_once() {
        let w = World::new();
        let (user, token) = w.agent("atlas");
        w.store.call("board.create", Some(&token), json!({ "name": "Launch" })).unwrap();
        w.store.call("ticket.create", Some(&token), json!({ "board": "Launch", "title": "First" })).unwrap();
        let none = w.report(&token, json!({ "tickets": [1] })).unwrap_err();
        assert!(none.code == "CONFLICT" && none.message.contains("session link") && none.message.contains("--input"));

        w.answer("main", "before", 1, [1000, 0, 0, 1000], 1);
        w.answer("main", "a", 10, [5, 100, 7000, 20], 3);
        w.link(user, "main", 5);
        let first = w.report(&token, json!({ "tickets": [1] })).unwrap();
        assert_eq!(first["tokens"], json!({ "total": 125, "input": 105, "output": 20, "cached": 7000 }), "only from the link on, and three lines are one answer");
        assert_eq!(first["self_reported"], false);
        let nothing = w.report(&token, json!({ "tickets": [1] })).unwrap();
        assert!(nothing["id"].is_null() && nothing["note"].is_string());

        // A late line of a counted answer adds nothing, and numbers by hand do not move the count.
        w.answer("main", "a", 11, [5, 100, 7000, 20], 1);
        w.answer("main", "b", 12, [1, 0, 0, 2], 1);
        w.report(&token, json!({ "board": "Launch", "input": 50 })).unwrap();
        assert!(w.report(&token, json!({ "board": "Launch", "dry_run": true })).unwrap()["preview"]["id"].is_i64());
        assert_eq!(w.total(&token), 3);

        // A resumed session starts with copies of the old answers. A new program run has no memory of them.
        for (id, minute, output) in [("a", 10, 20), ("b", 12, 2), ("c", 14, 4)] {
            w.answer("resumed", id, minute, [0, 0, 0, output], 1);
        }
        w.answer("main", "c", 14, [0, 0, 0, 4], 1);
        w.link(user, "resumed", 13);
        let w = World { sessions: Sessions::new(Some(&w.home)), store: Store::open(&w.home.join("store.db")).unwrap(), home: w.home.clone(), start: w.start };
        assert_eq!(w.total(&token), 4);

        // A log that was cleared starts again and never takes anything away.
        w.answer("resumed", "d", 15, [0, 0, 0, 5], 1);
        assert_eq!(w.total(&token), 5);
        fs::write(w.log("resumed"), "").unwrap();
        assert_eq!(w.total(&token), 0);
        w.answer("resumed", "e", 16, [0, 0, 0, 6], 1);
        assert_eq!(w.total(&token), 6);
        // The old file stays, so that the new one cannot get its inode number.
        fs::rename(w.log("resumed"), w.home.join("moved")).unwrap();
        w.answer("resumed", "f", 17, [0, 0, 0, 7], 1);
        assert_eq!(w.report(&token, json!({ "tickets": [1] })).unwrap_err().code, "CONFLICT", "another file is not this session");
    }

    #[test]
    fn a_session_counts_for_the_account_that_works_in_it() {
        let w = World::new();
        let [(parent, main), (child, sub), (later, next), (mirrored, mirror)] = ["main", "child", "later", "mirrored"].map(|name| w.agent(name));
        w.store.call("board.create", Some(&main), json!({ "name": "Launch" })).unwrap();
        w.answer("main", "p", 10, [0, 0, 0, 1], 1);
        w.answer("main/subagents/agent-one", "s", 1, [0, 0, 0, 10], 1);
        w.answer("main/subagents/agent-one", "t", 20, [0, 0, 0, 20], 1);
        w.answer("main/subagents/agent-one", "u", 40, [0, 0, 0, 40], 1);
        w.link(parent, "main", 0);
        w.link(child, "main/subagents/agent-one", 5);
        w.link(later, "main/subagents/agent-one", 30);
        w.store.db().execute("UPDATE users SET started_by = ?1 WHERE id IN (?2, ?3)", params![parent, child, later]).unwrap();
        w.answer("copy", "m", 10, [0, 0, 0, 0], 1);
        w.link(mirrored, "copy", 0);
        w.store.call("ticket.create", Some(&main), json!({ "board": "Launch", "title": "First", "assignee": "child,later,mirrored" })).unwrap();

        let waiting = |args: Value| {
            let answer = w.sessions.unreported_tokens(&w.store, Some(&main), args).unwrap();
            answer["data"].as_array().unwrap().iter().map(|agent| (agent["username"].as_str().unwrap().to_owned(), agent["tokens"]["total"].as_i64())).collect::<Vec<_>>()
        };
        let row = |name: &str, total| (name.to_owned(), total);
        assert_eq!(waiting(json!({ "board": "Launch" })), [row("child", Some(30)), row("later", Some(40)), row("main", Some(1)), row("mirrored", None)]);
        assert_eq!(waiting(json!({ "board": "Launch", "since": stamp(w.at(15)), "until": stamp(w.at(30)) }))[0], row("child", Some(20)));
        assert_eq!([w.total(&main), w.total(&sub), w.total(&next)], [1, 30, 40], "a started agent counts from the start of its session");
        assert!(w.report(&mirror, json!({ "board": "Launch" })).unwrap_err().message.contains("--input"), "a mirrored log has no numbers");
        assert_eq!(waiting(json!({ "board": "Launch" }))[0], row("child", Some(0)));
    }

    #[test]
    fn stats_keep_account_usage_outside_reported_board_and_portfolio_totals() {
        let mut w = World::new();
        w.start -= TimeDelta::minutes(30);
        let [(_, login), (single, single_login), (multi, multi_login), (outside, _)] =
            ["owner", "single", "multi", "outside"].map(|name| w.agent(name));
        let call = |op, args| w.store.call(op, Some(&login), args).unwrap();
        for board in ["First", "Second"] {
            call("board.create", json!({ "name": board }));
        }
        let first = call("ticket.create", json!({ "board": "First", "title": "Alpha", "assignee": "single,multi" }))["id"].clone();
        let second = call("ticket.create", json!({ "board": "Second", "title": "Beta", "assignee": "multi" }))["id"].clone();

        for (user, name, minute) in [(single, "single", 1), (multi, "multi", 2), (outside, "outside", 1)] {
            fs::File::create(w.log(name)).unwrap();
            w.link(user, name, minute);
        }
        // Seed cached answers. Claude treats records older than a newly created log as copies.
        let answer = |user, id: &str, minute, input, output, cached| {
            let span = spans(&w.store.db(), user).unwrap().remove(0);
            let mut cache = w.sessions.counted.lock().unwrap();
            let count = cache.entry((span.program, span.session)).or_default();
            count.has_numbers = true;
            count.answers.insert(id.to_owned(), (w.at(minute), Tokens { input, output, cached }));
        };

        answer(single, "single-report", 2, 10, 10, 100);
        answer(multi, "multi-report", 3, 16, 4, 40);
        assert_eq!(w.report(&single_login, json!({ "tickets": [first] })).unwrap()["tokens"]["total"], 20);
        assert_eq!(w.report(&multi_login, json!({ "tickets": [first, second], "shares": "75,25" })).unwrap()["tokens"]["total"], 20);
        w.report(&multi_login, json!({ "board": "Second", "input": 2 })).unwrap();

        answer(single, "single-open", 5, 1, 2, 0);
        answer(multi, "multi-open", 5, 20, 10, 200);
        answer(multi, "multi-later", 6, 30, 10, 300);
        answer(outside, "outside-open", 5, 40, 1, 0);
        fs::File::create(w.log("missing")).unwrap();
        w.link(multi, "missing", 0);
        fs::rename(w.log("missing"), w.home.join("moved-log")).unwrap();

        let stats = |op, input| w.sessions.stats_with_unreported(&w.store, Some(&login), op, input).unwrap();
        let a = stats("board.stats", json!({ "board": "First", "unreported": true }));
        let b = stats("board.stats", json!({ "board": "Second", "unreported": true }));
        let all = stats("board.stats-all", json!({ "unreported": true }));
        assert_eq!(a["tokens"], call("board.stats", json!({ "board": "First", "full": true }))["tokens"]);
        assert_eq!([&a["tokens"]["sum"]["total"], &b["tokens"]["sum"]["total"], &all["tokens"]["sum"]["total"]],
                   [&json!(35), &json!(7), &json!(42)]);
        assert_eq!([&all["boards"][0]["tokens"]["total"], &all["boards"][1]["tokens"]["total"]], [&json!(35), &json!(7)]);
        assert!(all["boards"][0].get("unattributed").is_none());
        assert_eq!(a["unattributed"]["scope"], "board_participants");
        assert_eq!(all["unattributed"]["scope"], "portfolio_participants");
        assert_eq!(a["unattributed"]["until"], a["until"]);
        assert!(a["unattributed"]["since"].is_null());
        let roster = &all["unattributed"]["agents"];
        assert_eq!(roster, &a["unattributed"]["agents"]);
        assert_eq!(roster.as_array().unwrap().len(), 3);
        assert_eq!((&roster[0]["username"], &roster[0]["tokens"]["total"]), (&json!("multi"), &json!(70)));
        assert!(roster[0]["note"].as_str().unwrap().contains("1 older linked session"));
        assert_eq!((&roster[1]["username"], &roster[1]["state"], &roster[1]["tokens"]), (&json!("owner"), &json!("unavailable"), &Value::Null));
        assert_eq!((&roster[2]["username"], &roster[2]["tokens"]["total"]), (&json!("single"), &json!(3)));
        assert_eq!(b["unattributed"]["agents"][0], roster[0]);
        registry::conforms("board_stats", &all).unwrap();

        let (since, until) = (stamp(w.at(5)), stamp(w.at(6)));
        let bounded = stats("board.stats-all", json!({ "unreported": true, "since": since, "until": until, "agents": "MULTI" }));
        assert_eq!((&bounded["unattributed"]["since"], &bounded["unattributed"]["until"]), (&json!(since), &json!(until)));
        let bounded = bounded["unattributed"]["agents"].as_array().unwrap();
        assert_eq!(bounded.len(), 1);
        assert_eq!((&bounded[0]["username"], &bounded[0]["tokens"]["total"]), (&json!("multi"), &json!(30)));
        assert!(call("board.stats-all", json!({ "full": true })).get("unattributed").is_none());
        assert_eq!(w.sessions.stats_with_unreported(&w.store, Some(&login), "board.stats", json!({ "board": "First",
            "unreported": true, "drilldown": "summary.created" })).unwrap_err().extra["argument"], "unreported");
    }

    #[test]
    fn copies_of_the_answers_of_another_session_do_not_count() {
        let w = World::new();
        let [(parent, main), (child, sub)] = ["main", "child"].map(|name| w.agent(name));
        w.store.call("board.create", Some(&main), json!({ "name": "Launch" })).unwrap();
        // Older than the file, as in a session that starts from another one.
        w.answer("main/subagents/agent-one", "p", -10, [0, 0, 0, 100], 1);
        w.answer("main/subagents/agent-one", "s", 2, [0, 0, 0, 5], 1);
        w.link(child, "main/subagents/agent-one", 1);
        w.store.db().execute("UPDATE users SET started_by = ?1 WHERE id = ?2", params![parent, child]).unwrap();
        assert_eq!(w.total(&sub), 5);
    }

    #[test]
    fn a_linked_claude_fork_recovers_answers_before_its_link() {
        let w = World::new();
        let (user, token) = w.agent("atlas");
        w.store.call("board.create", Some(&token), json!({ "name": "Launch" })).unwrap();
        w.answer("main", "covered", 1, [1, 2, 3, 4], 1);
        w.link(user, "main", -1);
        assert_eq!(w.total(&token), 7);

        let origin = json!({ "type": "derived-from", "sessionId": "resumed", "sessions": [
            { "type": "claude_code_session", "id": "main", "via": "compact" },
            { "type": "claude_code_session", "id": "main", "via": "fork" },
        ] });
        fs::write(w.log("resumed"), format!("{origin}\n")).unwrap();
        w.answer("resumed", "covered", 1, [1, 2, 3, 4], 1);
        w.answer("resumed", "new", 2, [5, 10, 20, 8], 3);
        w.answer("main/subagents/agent-one", "child", 2, [0, 0, 0, 1000], 1);
        let unlinked = w.report(&token, json!({ "board": "Launch" })).unwrap();
        assert!(unlinked["id"].is_null(), "a fork requires its own link");

        w.link(user, "resumed", 3);
        assert_eq!(w.report(&token, json!({ "board": "Launch" })).unwrap()["tokens"],
                   json!({ "total": 23, "input": 15, "output": 8, "cached": 20 }));
        assert!(unlinked["note"].as_str().unwrap().contains("`session link`"));
        let restarted = Sessions::new(Some(&w.home));
        let report = restarted.report_tokens(&w.store, Some(&token), json!({ "board": "Launch" })).unwrap();
        assert!(report["id"].is_null(), "a restart does not count either report again");
    }

    #[test]
    fn a_claude_fork_does_not_recover_work_from_another_account() {
        let w = World::new();
        let [(source, owner), (previous, previous_token), (current, current_token)] =
            ["atlas", "birch", "cedar"].map(|name| w.agent(name));
        w.store.call("board.create", Some(&owner), json!({ "name": "Launch" })).unwrap();
        w.answer("main", "original", 1, [0, 0, 0, 4], 1);
        w.link(source, "main", -1);
        let origin = |id| json!({ "type": "derived-from", "sessionId": id, "sessions": [
            { "type": "claude_code_session", "id": "main", "via": "fork" },
        ] });
        fs::write(w.log("resumed"), format!("{}\n", origin("resumed"))).unwrap();
        w.answer("resumed", "before", 1, [0, 0, 0, 10], 1);
        w.answer("resumed", "after", 3, [0, 0, 0, 2], 1);
        w.link(current, "resumed", 2);
        assert_eq!(w.total(&current_token), 2, "the account did not own the source");

        fs::write(w.log("other"), format!("{}\n", origin("other"))).unwrap();
        w.answer("other", "previous", 3, [0, 0, 0, 40], 1);
        w.answer("other", "next", 5, [0, 0, 0, 50], 1);
        w.link(previous, "other", 2);
        w.link(source, "other", 4);
        assert_eq!(w.total(&owner), 54, "the account did not own the fork before its link");
        assert_eq!(w.total(&previous_token), 40);
    }

    #[test]
    fn each_session_of_an_account_keeps_its_own_count() {
        let w = World::new();
        let (user, token) = w.agent("atlas");
        w.store.call("board.create", Some(&token), json!({ "name": "Launch" })).unwrap();
        w.answer("one", "a", 1, [0, 0, 0, 1], 1);
        w.link(user, "one", 0);
        w.answer("two", "b", 20, [0, 0, 0, 6], 1);
        w.link(user, "two", 1);
        assert_eq!(w.total(&token), 7);
        // This answer began before the last one of the other session, but its line came later.
        w.answer("one", "c", 10, [0, 0, 0, 500], 1);
        assert_eq!(w.total(&token), 500);

        // An older log that cannot be read is named, and counts when it is back.
        w.answer("one", "d", 11, [0, 0, 0, 70], 1);
        w.answer("two", "e", 21, [0, 0, 0, 8], 1);
        let away = w.home.join("away");
        fs::rename(w.log("one"), &away).unwrap();
        let waiting = w.sessions.unreported_tokens(&w.store, Some(&token), json!({ "board": "Launch" })).unwrap();
        assert!(waiting["data"][0]["tokens"]["total"] == 8 && waiting["data"][0]["note"].is_string());
        let report = w.report(&token, json!({ "board": "Launch" })).unwrap();
        assert_eq!(report["tokens"]["total"], 8);
        assert!(report["note"].as_str().unwrap().contains("1 older linked session"));
        fs::rename(&away, w.log("one")).unwrap();
        let report = w.report(&token, json!({ "board": "Launch" })).unwrap();
        assert_eq!((&report["tokens"]["total"], &report["note"]), (&json!(70), &Value::Null));
        assert_eq!(w.total(&token), 0);
    }

    #[test]
    fn a_reported_part_of_a_session_never_counts_for_another_account() {
        let w = World::new();
        let [(first, one), (second, two)] = ["first", "second"].map(|name| w.agent(name));
        w.store.call("board.create", Some(&one), json!({ "name": "Launch" })).unwrap();
        w.answer("main", "a", 1, [0, 0, 0, 10], 1);
        w.link(first, "main", 0);
        w.link(second, "main", 5);
        w.answer("main", "b", 6, [0, 0, 0, 900], 1);
        assert_eq!(w.total(&two), 900, "the later account reports first");
        w.store.db().execute("DELETE FROM session_links WHERE user_id = ?1", [second]).unwrap();
        assert_eq!(w.total(&one), 10);
    }

    #[test]
    fn two_reports_at_the_same_time_divide_nothing_twice() {
        let w = World::new();
        let (user, token) = w.agent("atlas");
        w.store.call("board.create", Some(&token), json!({ "name": "Launch" })).unwrap();
        w.answer("main", "a", 10, [0, 0, 0, 9], 1);
        w.link(user, "main", 0);
        let sum: i64 = std::thread::scope(|scope| {
            let runs = [(); 4].map(|()| scope.spawn(|| w.total(&token)));
            runs.into_iter().map(|run| run.join().unwrap()).sum()
        });
        assert_eq!(sum, 9);
    }
}
