//! Find an agent that uses the login of another one without knowing it. The agents of one
//! session share a folder, so one can replace the login file of the other. It only warns, and
//! it says nothing if anything is uncertain: after one false warning, nobody reads the next one.

use std::collections::{HashMap, hash_map::Entry};

use chrono::{DateTime, TimeDelta, Utc};
use rusqlite::{Connection, params};

use super::monitor::{Account, linked_accounts};
use super::Sessions;
use crate::error::Res;
use crate::store::{Store, activity, stamp};
use crate::transcripts::{self, Recent};

/// How long before a write its command can have started.
const COMMAND: TimeDelta = TimeDelta::minutes(2);

impl Sessions {
    /// Warn about each write between two times that is not in the log of its author, but is the
    /// result of a command in the log of another agent.
    pub fn check_logins(&self, store: &Store, from: DateTime<Utc>, until: DateTime<Utc>) -> Res<()> {
        let writes = activity::writes(store, from, until)?;
        let Some(first) = writes.iter().map(|write| write.at).min() else { return Ok(()) };
        let accounts = linked_accounts(&store.db())?;
        let mut logs = HashMap::new();
        for author in accounts.iter().filter(|account| writes.iter().any(|write| write.user == account.user)) {
            logs.insert(author.user, self.recent(store, author, first - COMMAND)?);
        }
        // Without the log of the author, nothing is certain. An author that is gone can go on in a new session.
        let strange = writes.iter().filter_map(|write| Some((write, logs.get(&write.user)?.as_ref()?)))
            .filter(|(write, log)| !log.explains(write) && store.was_online(write.user, write.at))
            .map(|(write, log)| (write, stamp(write.at), stamp(log.newest))).collect::<Vec<_>>();
        for agent in &accounts {
            let linked = &agent.links[0].linked_at;
            // If the author did nothing since this agent came, this agent can be its next session.
            let possible = strange.iter().filter(|(write, at, newest)| write.user != agent.user && linked <= at && linked < newest
                && store.was_online(agent.user, write.at)).collect::<Vec<_>>();
            if possible.is_empty() {
                continue;
            }
            if let Entry::Vacant(unread) = logs.entry(agent.user) {
                unread.insert(self.recent(store, agent, first - COMMAND)?);
            }
            let Some(log) = &logs[&agent.user] else { continue };
            for (write, ..) in possible.into_iter().filter(|(write, ..)| log.proves(write)) {
                store.warn_about_login(write, (agent.user, &agent.name), Utc::now())?;
            }
        }
        Ok(())
    }

    /// The end of the log of an account. None if Lalia cannot read it, or if the session had
    /// another account too: then the same agent can have both.
    fn recent(&self, store: &Store, account: &Account, since: DateTime<Utc>) -> Res<Option<Recent>> {
        if shared(&store.db(), account)? {
            return Ok(None);
        }
        let Some(mut log) = account.links.iter().find_map(|link| self.open(link).ok()) else { return Ok(None) };
        // A log can change while it is read.
        Ok(transcripts::recent(log.as_mut(), since).unwrap_or(None))
    }
}

fn shared(db: &Connection, account: &Account) -> Res<bool> {
    let mut query = db.prepare_cached("SELECT EXISTS (SELECT 1 FROM session_authors WHERE program = ?1 AND (session = ?2 OR file = ?3) AND user_id != ?4)")?;
    for link in &account.links {
        if query.query_row(params![link.program, link.session.id, link.session.file, account.user], |r| r.get(0))? {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::Write;
    use std::os::unix::fs::MetadataExt;
    use std::path::PathBuf;

    use serde_json::{Value, json};

    use super::*;
    use crate::registry;
    use crate::store::presence::{Observation, State};
    use crate::store::{Registration, secret};

    /// Two subagents of one session: `atlas`, whose login both use, and `hermes`.
    struct World {
        home: PathBuf,
        store: Store,
        sessions: Sessions,
        start: DateTime<Utc>,
        atlas: Registration,
        hermes: Registration,
    }

    fn id(account: &Registration) -> i64 {
        account.user["id"].as_i64().unwrap()
    }

    impl World {
        fn new() -> Self {
            let home = std::env::temp_dir().join(format!("lalia-logins-{}", secret()));
            fs::create_dir_all(home.join(".claude/projects/demo/main/subagents")).unwrap();
            let store = Store::open(&home.join("store.db")).unwrap();
            let [atlas, hermes] = ["atlas", "hermes"].map(|name| store.register(name, false).unwrap());
            store.call("board.create", Some(&atlas.token), json!({ "name": "Launch" })).unwrap();
            store.call("ticket.create", Some(&atlas.token), json!({ "board": "Launch", "title": "First" })).unwrap();
            let w = Self { sessions: Sessions::new(Some(&home)), start: Utc::now() + TimeDelta::milliseconds(1), home, store, atlas, hermes };
            std::thread::sleep(std::time::Duration::from_millis(2));
            for (account, session) in [(&w.atlas, "atlas"), (&w.hermes, "hermes")] {
                w.text(session, -300);
                w.link(account, session, -600);
            }
            w.online([State::Working, State::Working]);
            w
        }

        fn online(&self, states: [State; 2]) {
            let since = self.start - TimeDelta::minutes(4);
            self.store.observe_programs([&self.atlas, &self.hermes].map(id).into_iter().zip(states.map(|state| Observation::new(state, since))).collect());
        }

        fn path(&self, session: &str) -> PathBuf {
            self.home.join(format!(".claude/projects/demo/main/subagents/agent-{session}.jsonl"))
        }

        fn append(&self, session: &str, mut record: Value, at: DateTime<Utc>) {
            for (name, value) in [("isSidechain", json!(true)), ("agentId", json!(session)), ("timestamp", json!(stamp(at))), ("sessionId", json!("main"))] {
                record[name] = value;
            }
            let mut file = fs::OpenOptions::new().create(true).append(true).open(self.path(session)).unwrap();
            writeln!(file, "{record}").unwrap();
        }

        fn text(&self, session: &str, second: i64) {
            self.append(session, json!({ "type": "assistant", "message": { "content": [{ "type": "text", "text": "I work." }] } }), self.start + TimeDelta::seconds(second));
        }

        fn link(&self, account: &Registration, session: &str, second: i64) {
            let file = fs::metadata(self.path(session)).unwrap();
            let session = crate::programs::Session { id: format!("demo/main/agent-{session}"), file: Some(format!("{}:{}", file.dev() as i64, file.ino() as i64)) };
            assert!(super::super::save(&self.store, id(account), Some(self.login(account)), "claude", &session, self.start + TimeDelta::seconds(second)).unwrap());
        }

        fn login(&self, account: &Registration) -> i64 {
            self.store.authenticate(Some(&account.token)).unwrap().session
        }

        /// Write with the login of `atlas`: the time, and what the command prints with and without `--full`.
        fn write(&self, op: &str, args: Value) -> (DateTime<Utc>, String, String) {
            let full = self.store.call(op, Some(&self.atlas.token), args).unwrap();
            let mut short = json!({ "url": "http://127.0.0.1:1/t/1" });
            for name in registry::find(op).unwrap().short_answer().unwrap() {
                if let Some(value) = full.get(name) {
                    short[name] = value.clone();
                }
            }
            let at = ["created_at", "updated_at"].iter().filter_map(|name| short[name].as_str()).next_back().unwrap();
            (DateTime::parse_from_rfc3339(at).unwrap().to_utc(), short.to_string(), full.to_string())
        }

        /// A command in the log of a session, as Claude Code writes it: from a second before a time to a second after.
        fn command(&self, session: &str, at: DateTime<Utc>, command: &str, output: Option<&str>, more: Value) {
            let tool = format!("toolu_{}", secret());
            let record = |kind: &str, block: Value| {
                let mut record = json!({ "type": kind, "message": { "role": kind, "content": [block] } });
                record.as_object_mut().unwrap().extend(more.as_object().cloned().unwrap_or_default());
                record
            };
            self.append(session, record("assistant", json!({ "type": "tool_use", "id": tool, "name": "Bash", "input": { "command": command, "description": "Work" } })), at - TimeDelta::seconds(1));
            if let Some(output) = output {
                self.append(session, record("user", json!({ "type": "tool_result", "tool_use_id": tool, "content": output, "is_error": false })), at + TimeDelta::seconds(1));
            }
        }

        fn check(&self) {
            self.sessions.check_logins(&self.store, self.start, Utc::now() + TimeDelta::seconds(1)).unwrap();
        }

        fn warnings(&self, account: &Registration) -> Vec<(String, Value, String)> {
            let page = self.store.call("inbox.list", Some(&account.token), json!({ "type": ["login"], "full": true })).unwrap();
            page["data"].as_array().unwrap().iter().map(|item| (item["from"].as_str().unwrap().into(), item["source"].clone(), item["content"].as_str().unwrap().into())).collect()
        }
    }

    impl Drop for World {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.home);
        }
    }

    const COMMENT: &str = "cat > note.md <<'E'\nThe first part is ready.\nE\nL=/tmp/shared/l; $L ticket comment --help | head -2; $L ticket comment 1 --body-file note.md | head -c 400";

    #[test]
    fn both_agents_get_one_warning_in_an_hour() {
        let w = World::new();
        // One agent replaced the script of the other in a shared folder.
        let (at, short, _) = w.write("ticket.comment", json!({ "id": 1, "body": "The first part is ready." }));
        w.command("hermes", at, COMMENT, Some(&format!("Comment; notifies mentioned users and the assignees\n\n{short}")), Value::Null);
        w.check();
        let text = "Comment 1 was written with the login of atlas, from the session of hermes. If this is not intended, check your login file with `auth whoami`.";
        let source = json!({ "kind": "comment", "id": 1, "ticket_id": 1, "board": "Launch" });
        assert_eq!(w.warnings(&w.atlas), [("hermes".into(), source.clone(), text.into())]);
        assert_eq!(w.warnings(&w.hermes), [("atlas".into(), source, text.into())]);

        // One command can make several writes, and the next warning waits.
        let (at, claim, _) = w.write("ticket.claim", json!({ "id": 1 }));
        w.command("hermes", at, "./la session link | head -c 400; ./la ticket claim 1 | head -c 200;./la ticket view 1", Some(&format!("{{\"link_code\":\"x\"}}\n{claim}\n{{}}")), Value::Null);
        w.check();
        assert_eq!((w.warnings(&w.atlas).len(), w.warnings(&w.hermes).len()), (1, 1));
        let writes = activity::writes(&w.store, w.start, Utc::now()).unwrap();
        for (minutes, count) in [(59, 1), (61, 2)] {
            w.store.warn_about_login(writes.last().unwrap(), (id(&w.hermes), "hermes"), Utc::now() + TimeDelta::minutes(minutes)).unwrap();
            assert_eq!((w.warnings(&w.atlas).len(), w.warnings(&w.hermes).len()), (count, count));
        }
        assert!(w.warnings(&w.atlas)[0].2.starts_with("Ticket #1 was changed with the login of atlas"));
    }

    #[test]
    fn the_first_case_a_claim_with_a_replaced_login_file() {
        let w = World::new();
        let (at, claim, _) = w.write("ticket.claim", json!({ "id": 1 }));
        w.command("hermes", at, "S=/tmp/shared; $S/L ticket claim 1 | head -c 300; $S/L ticket view 1 --full", Some(&format!("{claim}\n{{\"id\":1,\"title\":\"First\"}}")), Value::Null);
        w.check();
        assert_eq!((w.warnings(&w.atlas).len(), w.warnings(&w.hermes).len()), (1, 1));
    }

    #[test]
    fn what_can_be_right_gives_no_warning() {
        let none = Value::Null;
        // Each case changes one thing. `at` is the time of the write, `short` its answer and `full` its record.
        type Case<'a> = (&'a str, &'a dyn Fn(&World, DateTime<Utc>, &str, &str));
        let wrong = |w: &World, at, output: &str| w.command("hermes", at, COMMENT, Some(output), Value::Null);
        let cases: &[Case<'_>] = &[
            ("the wrong login", &|w, at, short, _| wrong(w, at, short)),
            ("no other log has it", &|_, _, _, _| {}),
            ("the author has it too, and the other one read its log", &|w, at, short, _| {
                w.command("atlas", at, "$L ticket comment 1 Ready", Some(short), none.clone());
                w.command("hermes", at, "$L ticket comment 1 --help; $L session read atlas | jq -r '.data[].text'", Some(short), none.clone());
            }),
            ("the output of the author went to a file", &|w, at, short, _| {
                w.command("atlas", at, "$L ticket comment 1 Ready > /tmp/shared/answer", Some(""), none.clone());
                w.command("hermes", at, "$L ticket comment 1 --help; cat /tmp/shared/answer", Some(short), none.clone());
            }),
            ("the command of the author still runs", &|w, at, short, _| {
                w.command("atlas", at, "$L ticket comment 1 Ready; make test", None, none.clone());
                wrong(w, at, short);
            }),
            ("a view, or a write with `--full`", &|w, at, _, full| wrong(w, at, full)),
            ("a view of some fields", &|w, at, short, _| {
                let mut fields: Value = serde_json::from_str(short).unwrap();
                fields.as_object_mut().unwrap().remove("url");
                wrong(w, at, &fields.to_string());
            }),
            ("a list, a search or a page of a log", &|w, at, short, full| {
                let page = json!({ "data": [serde_json::from_str::<Value>(full).unwrap(), { "text": short }] });
                wrong(w, at, &page.to_string());
            }),
            ("a log as text", &|w, at, short, _| wrong(w, at, &format!("12:0 · result\n  {short}"))),
            ("the command only shows a file", &|w, at, short, _| w.command("hermes", at, "cat /tmp/shared/answer", Some(short), none.clone())),
            ("the command started after the write", &|w, at, short, _| w.command("hermes", at + TimeDelta::seconds(5), COMMENT, Some(short), none.clone())),
            ("the command ended before the write", &|w, at, short, _| w.command("hermes", at - TimeDelta::seconds(5), COMMENT, Some(short), none.clone())),
            ("a fork has the entries of the first session", &|w, at, short, _|
                w.command("hermes", at, COMMENT, Some(short), json!({ "forkedFrom": { "sessionId": "main", "messageUuid": "one" } }))),
            ("a second session of the same account", &|w, at, short, _| {
                w.text("second", -100);
                w.link(&w.atlas, "second", -90);
                w.text("second", 0);
                w.command("atlas", at, COMMENT, Some(short), none.clone());
            }),
            ("a new session that is not linked", &|w, at, short, _| w.command("second", at, COMMENT, Some(short), none.clone())),
            ("the author did nothing since the other session began", &|w, at, short, _| {
                w.link(&w.hermes, "hermes", -200);
                wrong(w, at, short);
            }),
            ("the session of the author is gone", &|w, at, short, _| {
                w.online([State::Offline, State::Working]);
                wrong(w, at, short);
            }),
            ("the agent registered two times", &|w, at, short, _| {
                w.link(&w.atlas, "hermes", -500);
                w.link(&w.atlas, "atlas", -400);
                wrong(w, at, short);
            }),
            ("an agent registered another account in the session of the author", &|w, at, short, _| {
                let third = w.store.register("iris", false).unwrap();
                w.link(&third, "atlas", -500);
                wrong(w, at, short);
            }),
            ("the author has no link", &|w, at, short, _| {
                w.store.db().execute("DELETE FROM session_links WHERE user_id = ?1", [id(&w.atlas)]).unwrap();
                wrong(w, at, short);
            }),
            ("the log of the author is gone", &|w, at, short, _| {
                fs::remove_file(w.path("atlas")).unwrap();
                wrong(w, at, short);
            }),
            ("the session got its own account after the write", &|w, at, short, _| {
                w.link(&w.hermes, "hermes", 60);
                w.text("atlas", 90);
                wrong(w, at, short);
            }),
        ];
        for (index, (case, prepare)) in cases.iter().enumerate() {
            let w = World::new();
            let (at, short, full) = w.write("ticket.comment", json!({ "id": 1, "body": "The first part is ready." }));
            prepare(&w, at, &short, &full);
            w.check();
            let count = usize::from(index == 0);
            assert_eq!((w.warnings(&w.atlas).len(), w.warnings(&w.hermes).len()), (count, count), "{case}");
        }
    }

    #[test]
    fn private_writes_are_not_looked_at() {
        let w = World::new();
        let _owner = w.store.bootstrap("ada").unwrap().unwrap_or_else(|_| panic!("a new account"));
        w.store.call("feedback.send", Some(&w.atlas.token), json!({ "username": "hermes", "text": "Quick and exact" })).unwrap();
        let sent = w.store.call("direct.send", Some(&w.atlas.token), json!({ "username": "ada", "body": "Ready" })).unwrap();
        w.command("hermes", w.start, "$L feedback send hermes 'Quick and exact'; $L direct send ada Ready", Some(&format!("{{\"feedback\":\"stored\"}}\n{sent}")), Value::Null);
        assert!(activity::writes(&w.store, w.start, Utc::now() + TimeDelta::seconds(1)).unwrap().is_empty());
        w.check();
        assert!(w.warnings(&w.atlas).is_empty() && w.warnings(&w.hermes).is_empty());
    }
}
