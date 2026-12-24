//! Poll linked sessions without holding the database lock while a program answers.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Utc};
use rusqlite::{Connection, params};

use super::Link;
use crate::error::Res;
use crate::programs::{Creator, Program, Seen, Watch};
use crate::store::presence::{Observation, State};
use crate::store::{Store, stamp};

pub(crate) struct Monitor {
    watches: Vec<(&'static str, Box<dyn Watch>)>,
}

/// The newest session of an account. Several links show it if more than one program knows it.
pub(super) struct Account {
    pub user: i64,
    pub name: String,
    pub links: Vec<Link>,
    has_creator: bool,
    has_model: bool,
}

impl Monitor {
    pub fn new(programs: &[Box<dyn Program>]) -> Self {
        Self { watches: programs.iter().map(|program| (program.key(), program.watch())).collect() }
    }

    pub fn refresh(&mut self, store: &Store) -> Res<()> {
        let accounts = linked_accounts(&store.db())?;
        let now = Utc::now();
        let mut observations = HashMap::new();
        let mut creators = Vec::new();
        let mut models = HashMap::new();
        let mut agents = HashMap::new();

        // The programs come in the order of preference.
        for (program, watch) in &mut self.watches {
            let links = accounts.iter().flat_map(|account| account.links.iter().map(move |link| (account, link)))
                .filter(|(_, link)| link.program == *program).collect::<Vec<_>>();
            let sessions = links.iter().map(|(_, link)| &link.session).collect::<Vec<_>>();
            for ((account, link), Seen { state, agents: open, creator, model }) in links.into_iter().zip(watch.look(&sessions, now)) {
                if !open.is_empty() {
                    agents.entry(account.user).or_insert((*program, open));
                }
                if let Some(state) = state {
                    let state = match observations.remove(&account.user) {
                        Some(better) => Observation::merge(better, &state),
                        None => state,
                    };
                    observations.insert(account.user, state);
                }
                if let Some(creator) = creator.filter(|_| !account.has_creator) {
                    creators.push((account.user, link, creator));
                }
                // A program that only mirrors a session gives the model of its own agent.
                if let Some(model) = model.filter(|_| !account.has_model && account.links[0].id == link.id) {
                    models.insert(account.user, model);
                }
            }
        }
        for account in &accounts {
            observations.entry(account.user).or_insert_with(|| Observation::new(State::Offline, now).guess());
        }

        let listening = store.listening();
        let mut changed = false;
        for (user, model) in models {
            changed |= store.learn_model(user, &model)?;
        }
        let db = store.db();
        for (user, link, creator) in creators {
            changed |= resolve_creator(&db, user, link, &creator)?;
        }
        name_children(&db, &mut observations, &listening, &agents.keys().copied().collect())?;
        drop(db);
        settle_agents(&accounts, agents, &mut observations, &listening);
        store.observe_programs(observations);
        if changed {
            store.emit(serde_json::json!({ "type": "people" }));
        }
        Ok(())
    }
}

/// Name the subagents of a parent whose program does not say which ones it waits for.
fn name_children(db: &Connection, observations: &mut HashMap<i64, Observation>, listening: &HashMap<i64, DateTime<Utc>>, except: &HashSet<i64>) -> Res<()> {
    let mut query = db.prepare("SELECT p.parent_id, u.id, u.name FROM agent_parents p JOIN users u ON u.id = p.user_id
        WHERE p.parent_id IS NOT NULL ORDER BY u.id")?;
    let mut names = HashMap::<i64, Vec<String>>::new();
    for row in query.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?)))? {
        let (parent, child, name) = row?;
        if observations.get(&child).is_some_and(|child_state| child_state.works(listening.get(&child).copied())) {
            names.entry(parent).or_default().push(name);
        }
    }
    for (parent, names) in names.into_iter().filter(|(parent, _)| !except.contains(parent)) {
        if let Some(observation) = observations.get_mut(&parent) {
            observation.name_agents(&names);
        }
    }
    Ok(())
}

/// A parent waits only for subagents that do something. The accounts of its subagents say
/// that better than the program, which only knows that their turns are open.
fn settle_agents(accounts: &[Account], agents: HashMap<i64, (&str, Vec<String>)>, observations: &mut HashMap<i64, Observation>, listening: &HashMap<i64, DateTime<Utc>>) {
    let known = accounts.iter().flat_map(|account| account.links.iter().map(move |link| ((link.program.as_str(), link.session.id.as_str()), account)))
        .collect::<HashMap<_, _>>();
    // Children come before their parents if a parent rests only because its children do.
    let mut open = agents.into_iter().collect::<Vec<_>>();
    while !open.is_empty() {
        let parents = open.iter().map(|(user, _)| *user).collect::<HashSet<_>>();
        let blocked = |sessions: &[String], program: &str| sessions.iter()
            .any(|session| known.get(&(program, session.as_str())).is_some_and(|child| parents.contains(&child.user)));
        let (mut later, mut ready): (Vec<_>, Vec<_>) = open.into_iter().partition(|(_, (program, sessions))| blocked(sessions, program));
        if ready.is_empty() {
            std::mem::swap(&mut later, &mut ready);
        }
        for (user, (program, sessions)) in ready {
            let children = sessions.iter().map(|session| known.get(&(program, session.as_str()))).collect::<Vec<_>>();
            let works = |child: &Account| observations.get(&child.user)
                .is_some_and(|state| state.works(listening.get(&child.user).copied()));
            let resting = children.iter().flatten().filter(|child| !works(child)).count();
            let mut names = children.iter().flatten().filter(|child| works(child)).map(|child| child.name.clone()).collect::<Vec<_>>();
            names.sort();
            if let Some(observation) = observations.remove(&user) {
                let mut observation = observation.without_agents(resting);
                observation.name_agents(&names);
                observations.insert(user, observation);
            }
        }
        open = later;
    }
}

pub(super) fn linked_accounts(db: &Connection) -> Res<Vec<Account>> {
    let mut query = db.prepare(&format!(
        "SELECT {}, l.user_id, l.started_by IS NOT NULL, coalesce(u.model, 'unknown') != 'unknown', u.name
         FROM session_links l JOIN users u ON u.id = l.user_id
         WHERE l.linked_at = (SELECT max(linked_at) FROM session_links WHERE user_id = l.user_id)
         ORDER BY l.user_id, l.rowid", super::LINK))?;
    let mut accounts = Vec::<Account>::new();
    for row in query.query_map([], |r| Ok((super::link_row(r)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?)))? {
        let (link, user, has_creator, has_model, name) = row?;
        match accounts.last_mut().filter(|account| account.user == user) {
            Some(account) => {
                account.links.push(link);
                account.has_creator |= has_creator;
            }
            None => accounts.push(Account { user, name, links: vec![link], has_creator, has_model }),
        }
    }
    Ok(accounts)
}

/// Prefer the account that had most recently linked the parent when the child
/// started. When there was no link yet, accept a later link only if unambiguous.
fn choose_parent(candidates: impl Iterator<Item = (i64, String)>, start: &str) -> Option<i64> {
    let mut before = None::<(i64, String)>;
    let mut tie = false;
    let mut distinct = HashSet::new();
    for (user, at) in candidates {
        distinct.insert(user);
        if at.as_str() > start {
            continue;
        }
        match &before {
            Some((other, latest)) if latest == &at => tie |= *other != user,
            Some((_, latest)) if latest > &at => {}
            _ => {
                before = Some((user, at));
                tie = false;
            }
        }
    }
    match before {
        Some((user, _)) if !tie => Some(user),
        None if distinct.len() == 1 => distinct.into_iter().next(),
        _ => None,
    }
}

fn resolve_creator(db: &Connection, user: i64, link: &Link, creator: &Creator) -> Res<bool> {
    let mut select = db.prepare("SELECT user_id, linked_at FROM session_links WHERE user_id != ?1 AND program = ?2 AND session = ?3")?;
    let candidates = select.query_map(params![user, link.program, creator.session], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<Vec<_>, _>>()?;
    let Some(parent) = choose_parent(candidates.into_iter(), &stamp(creator.at)) else { return Ok(false) };
    let cycle = db.query_row(
        "WITH RECURSIVE edges(user_id, parent_id) AS (
             SELECT user_id, started_by FROM session_links WHERE started_by IS NOT NULL
             UNION ALL SELECT id, started_by FROM users WHERE started_by IS NOT NULL
         ), ancestors(id) AS (
             SELECT ?1 UNION SELECT edges.parent_id FROM edges JOIN ancestors ON edges.user_id = ancestors.id
         )
         SELECT EXISTS (SELECT 1 FROM ancestors WHERE id = ?2)",
        params![parent, user], |r| r.get::<_, bool>(0),
    )?;
    if cycle {
        return Ok(false);
    }
    // Relinking or unlinking while a scan runs cannot add a parent to another link.
    Ok(db.execute("UPDATE session_links SET started_by = ?1 WHERE link_id = ?2 AND started_by IS NULL", params![parent, link.id])? != 0)
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::fs::{self, OpenOptions};
    use std::io::Write;
    use std::os::unix::fs::MetadataExt;
    use std::path::PathBuf;

    use chrono::{Duration, TimeZone};
    use serde_json::{Value, json};

    use crate::store::{Registration, secret};

    struct World {
        store: Store,
        home: PathBuf,
        now: DateTime<Utc>,
        monitor: Monitor,
    }

    impl World {
        fn new() -> Self {
            let home = std::env::temp_dir().join(format!("lalia-states-{}", secret()));
            fs::create_dir_all(home.join(".claude/projects/test/main/subagents")).unwrap();
            fs::create_dir_all(home.join(".claude/sessions")).unwrap();
            let store = Store::open(&home.join("lalia.db")).unwrap();
            let now = Utc.timestamp_millis_opt(Utc::now().timestamp_millis()).unwrap();
            let monitor = Monitor::new(&crate::programs::all(&home));
            Self { store, home, now, monitor }
        }

        fn owner(&self, status: &str, same_process: bool) {
            let pid = std::process::id();
            let mut start = crate::programs::proc_start(pid).unwrap();
            if !same_process {
                start += 1;
            }
            let at = self.now - Duration::hours(3);
            let record = json!({ "sessionId": "main", "pid": pid, "procStart": start.to_string(),
                "startedAt": at.timestamp_millis(), "status": status, "statusUpdatedAt": at.timestamp_millis() });
            fs::write(self.home.join(format!(".claude/sessions/{pid}.json")), record.to_string()).unwrap();
        }

        fn path(&self, child: Option<&str>) -> PathBuf {
            let project = self.home.join(".claude/projects/test");
            match child {
                Some(child) => project.join(format!("main/subagents/{child}.jsonl")),
                None => project.join("main.jsonl"),
            }
        }

        fn append(&self, child: Option<&str>, record: Value) {
            let mut file = OpenOptions::new().create(true).append(true).open(self.path(child)).unwrap();
            writeln!(file, "{record}").unwrap();
        }

        fn link(&self, user: &Registration, child: Option<&str>, at: DateTime<Utc>) {
            let file = fs::metadata(self.path(child)).unwrap();
            self.store.db().execute(
                "INSERT INTO session_links VALUES (?1, ?2, 'claude', ?3, ?4, ?5, NULL)",
                params![user.user["id"].as_i64(), secret(), child.map_or("test/main".into(), |child| format!("test/main/{child}")),
                    format!("{}:{}", file.dev(), file.ino()), stamp(at)],
            ).unwrap();
        }

        fn refresh(&mut self) {
            self.monitor.refresh(&self.store).unwrap();
        }

        fn view(&self, observer: &Registration, username: &str) -> Value {
            self.store.call("user.view", Some(&observer.token), json!({ "username": username })).unwrap()
        }
    }

    impl Drop for World {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.home).unwrap();
        }
    }

    fn tool(at: DateTime<Utc>, id: &str, name: &str, input: Value) -> Value {
        json!({ "type": "assistant", "timestamp": stamp(at), "message": { "stop_reason": "tool_use",
            "content": [{ "type": "tool_use", "id": id, "name": name, "input": input }] } })
    }

    fn result(at: DateTime<Utc>, id: &str, details: Value) -> Value {
        json!({ "type": "user", "timestamp": stamp(at), "toolUseResult": details,
            "message": { "content": [{ "type": "tool_result", "tool_use_id": id }] } })
    }

    #[test]
    fn a_busy_main_can_be_waiting_idle_or_offline() {
        let mut w = World::new();
        let atlas = w.store.register("atlas", false).unwrap();
        let observer = w.store.register("observer", false).unwrap();
        let at = w.now - Duration::hours(2);
        w.owner("busy", true);
        w.append(None, tool(at, "build", "Bash", json!({ "command": "do-work" })));
        w.append(None, tool(at, "agent", "Agent", json!({})));
        w.link(&atlas, None, at);
        w.refresh();
        let working = w.view(&observer, "atlas");
        assert_eq!(working["state"], "working", "a long foreground tool has no time-to-live");
        assert_eq!(working["state_since"], stamp(at));
        w.append(None, result(at, "build", json!({})));
        w.refresh();
        let blocked = w.view(&observer, "atlas");
        assert_eq!((blocked["state"].as_str(), blocked["waiting_for"].as_str()), (Some("waiting"), Some("1 subagent")),
            "only the foreground subagent works");
        w.append(None, result(at, "agent", json!({ "agentId": "child", "status": "async_launched", "isAsync": true })));
        let before = at - Duration::hours(2);
        w.append(None, tool(before, "old", "Bash", json!({ "command": "old-job" })));
        w.append(None, result(before, "old", json!({ "backgroundTaskId": "old-job" })));
        w.append(None, tool(at, "listener", "Bash", json!({ "command": "lalia --as atlas wait --read $(lookup; list)" })));
        w.append(None, result(at, "listener", json!({ "backgroundTaskId": "wait" })));
        w.append(None, tool(at, "bash", "Bash", json!({ "command": "example-private-command" })));
        w.append(None, result(at, "bash", json!({ "backgroundTaskId": "job" })));
        let closing = json!({ "type": "system", "subtype": "turn_duration",
            "timestamp": stamp(at + Duration::minutes(1)), "pendingBackgroundAgentCount": 1 }).to_string();
        let mut file = OpenOptions::new().append(true).open(w.path(None)).unwrap();
        write!(file, "{closing}").unwrap();
        w.refresh();
        assert_eq!(w.view(&observer, "atlas")["state"], "working", "a partial log record is not final");
        writeln!(file).unwrap();
        let mut events = w.store.events.subscribe();
        w.refresh();
        let waiting = w.view(&observer, "atlas");
        assert_eq!(waiting["state"], "waiting", "the log overrides stale busy metadata");
        assert_eq!(waiting["waiting_for"], "1 background command, 1 subagent");
        assert_eq!(waiting["state_since"], stamp(at + Duration::minutes(1)));
        assert_eq!(events.try_recv().unwrap().body["type"], "online", "clients see transitions within online states");
        let online = w.store.call("user.online", Some(&observer.token), json!({ "state": "waiting" })).unwrap();
        assert_eq!(online["data"][0]["username"], "atlas");
        let done = |id| json!({ "type": "user", "timestamp": stamp(at + Duration::minutes(2)),
            "message": { "content": format!("<task-notification><task-id>{id}</task-id><status>completed</status></task-notification>") } });
        let mut queued = done("job");
        let mut notice = String::from(queued["message"]["content"].as_str().unwrap());
        notice.push_str(done("child")["message"]["content"].as_str().unwrap());
        queued["content"] = notice.into();
        queued["type"] = "queue-operation".into();
        queued.as_object_mut().unwrap().remove("message");
        w.append(None, queued);
        w.refresh();
        let idle = w.view(&observer, "atlas");
        assert_eq!((idle["state"].as_str(), idle["waiting_for"].is_null()), (Some("idle"), true));
        w.refresh();
        assert_eq!(w.view(&observer, "atlas")["state_since"], idle["state_since"]);
        w.append(None, tool(at + Duration::minutes(3), "other", "Bash", json!({})));
        w.owner("busy", false);
        w.refresh();
        let offline = w.view(&observer, "atlas");
        assert_eq!((offline["state"].as_str(), offline["online"].as_bool()), (Some("offline"), Some(false)), "a reused PID never keeps a session online");
        assert_eq!(offline["state_is_guess"], false);
    }

    #[test]
    fn a_child_keeps_its_parent_and_a_late_parent_can_link() {
        let mut w = World::new();
        let parent = w.store.register("atlas", false).unwrap();
        let later = w.store.register("later", false).unwrap();
        let child = w.store.register("child", false).unwrap();
        let nested = w.store.register("nested", false).unwrap();
        let now = w.now;
        let at = now - Duration::minutes(5);
        w.owner("idle", true);
        w.append(None, json!({ "type": "system", "subtype": "turn_duration", "timestamp": stamp(at) }));
        w.append(Some("agent-child"), tool(at, "bash", "Bash", json!({})));
        w.append(Some("agent-nested"), tool(at, "bash", "Bash", json!({})));
        fs::write(w.path(Some("agent-child")).with_extension("meta.json"), r#"{"spawnDepth":1}"#).unwrap();
        fs::write(w.path(Some("agent-nested")).with_extension("meta.json"), r#"{"spawnDepth":2,"parentAgentId":"child"}"#).unwrap();
        w.link(&nested, Some("agent-nested"), now);
        w.refresh();
        assert!(w.view(&parent, "nested")["started_by"].is_null());
        w.link(&parent, None, at - Duration::seconds(1));
        w.link(&later, None, now);
        w.link(&child, Some("agent-child"), now);
        for model in ["<synthetic>", "Example-1"] {
            w.append(Some("agent-child"), json!({ "type": "assistant", "timestamp": stamp(at), "message": { "model": model } }));
        }
        w.refresh();
        assert_eq!(w.view(&parent, "child")["model"], "example-1", "the agent did not give its model");
        assert_eq!(w.view(&parent, "child")["started_by"], "atlas", "choose the account linked when the child started");
        assert_eq!(w.view(&parent, "nested")["started_by"], "child", "a parent can link after its child");
        w.append(Some("agent-child"), result(at, "bash", json!({})));
        w.append(Some("agent-child"), tool(at, "spawn", "Agent", json!({})));
        w.refresh();
        assert_eq!(w.view(&parent, "child")["waiting_for"], "1 subagent (nested)", "a linked child has a name");
        assert_eq!(w.view(&parent, "nested")["state"], "working");
        for (name, would_be_parent) in [("agent-direct-cycle", "child"), ("agent-indirect-cycle", "nested")] {
            w.append(Some(name), tool(now, "bash", "Bash", json!({})));
            fs::write(w.path(Some(name)).with_extension("meta.json"),
                json!({ "spawnDepth": 2, "parentAgentId": would_be_parent }).to_string()).unwrap();
            w.link(&parent, Some(name), now + Duration::seconds(1));
            w.refresh();
            assert!(w.view(&later, "atlas")["started_by"].is_null(), "a saved parent cannot introduce a cycle");
        }
        w.append(Some("agent-nested"), result(at, "bash", json!({})));
        w.append(Some("agent-nested"), json!({ "type": "assistant", "timestamp": stamp(at), "message": {
            "content": [{ "type": "text", "text": "Done" }], "stop_reason": "end_turn" } }));
        w.refresh();
        assert_eq!(w.view(&parent, "nested")["state"], "offline");
        fs::rename(w.path(Some("agent-nested")), w.home.join("removed.jsonl")).unwrap();
        w.owner("busy", false);
        w.refresh();
        assert_eq!(w.view(&parent, "child")["state"], "offline", "the parent of a long-running tool is gone");
        let children = w.store.call("user.list", Some(&parent.token), json!({ "started_by": "@child", "state": "offline" })).unwrap();
        assert_eq!(children["data"][0]["username"], "nested", "lineage survives removal of the log");
        w.link(&child, None, now + Duration::seconds(2));
        w.refresh();
        assert_eq!(w.view(&parent, "child")["started_by"], "atlas", "a new link without a parent keeps the known parent");
    }

    #[test]
    fn a_closed_child_is_connected_only_while_its_listener_runs() {
        let mut w = World::new();
        let child = w.store.register("child", false).unwrap();
        let observer = w.store.register("observer", false).unwrap();
        let actor = w.store.authenticate(Some(&child.token)).unwrap();
        let at = w.now;
        w.owner("busy", true);
        w.append(Some("agent-child"), tool(at, "shell", "Bash", json!({ "command": "background-job" })));
        w.append(Some("agent-child"), result(at, "shell", json!({ "backgroundTaskId": "job" })));
        w.append(Some("agent-child"), json!({ "type": "assistant", "timestamp": stamp(at),
            "message": { "content": [], "stop_reason": "end_turn" } }));
        w.link(&child, Some("agent-child"), at);
        w.refresh();
        assert_eq!(w.view(&observer, "child")["state"], "offline");
        w.store.connect(&actor, true);
        assert_eq!(w.view(&observer, "child")["state"], "offline", "a web page is not a notification listener");
        w.store.connect(&actor, false);
        let waiting = w.view(&observer, "child");
        assert_eq!((waiting["state"].as_str(), waiting["waiting_for"].as_str()), (Some("waiting"), Some("1 background command")));
        w.append(Some("agent-child"), json!({ "type": "queue-operation", "timestamp": stamp(at), "stoppedTaskId": "job" }));
        fs::write(w.path(Some("agent-child")).with_extension("meta.json"), r#"{"spawnDepth":1,"finished":true}"#).unwrap();
        w.refresh();
        let idle = w.view(&observer, "child");
        assert_eq!(idle["state"], "idle", "finished metadata alone does not disconnect a child that listens");
        w.store.disconnect(&actor, false);
        assert_eq!(w.view(&observer, "child")["state"], "offline");
        w.store.disconnect(&actor, true);
    }

    #[test]
    fn a_foreground_listener_ends_the_work_when_it_connects() {
        let mut w = World::new();
        let atlas = w.store.register("atlas", false).unwrap();
        let observer = w.store.register("observer", false).unwrap();
        let actor = w.store.authenticate(Some(&atlas.token)).unwrap();
        let at = w.now;
        w.owner("busy", true);
        // An older listener in the background says nothing about this command.
        w.store.connect(&actor, false);
        let later = Utc::now() + Duration::milliseconds(50);
        w.append(None, tool(later, "shell", "Bash", json!({ "command": "lalia message send demo \"$(make)\"; lalia wait | tail" })));
        w.link(&atlas, None, at);
        w.refresh();
        assert_eq!(w.view(&observer, "atlas")["state"], "working", "the build runs");
        std::thread::sleep(std::time::Duration::from_millis(100));
        w.store.connect(&actor, false);
        assert_eq!(w.view(&observer, "atlas")["state"], "idle");
        w.store.disconnect(&actor, false);
        w.store.disconnect(&actor, false);
        assert_eq!(w.view(&observer, "atlas")["state"], "working", "the rest of the command runs");

        // The parent has no work left if its subagent only listens.
        w.append(None, result(later, "shell", json!({})));
        w.append(None, tool(later, "spawn", "Agent", json!({})));
        w.append(None, result(later, "spawn", json!({ "agentId": "child", "status": "async_launched", "isAsync": true })));
        w.append(None, json!({ "type": "system", "subtype": "turn_duration", "timestamp": stamp(later) }));
        w.append(Some("agent-child"), tool(later, "listen", "Bash", json!({ "command": "lalia wait" })));
        let child = w.store.register("child", false).unwrap();
        w.link(&child, Some("agent-child"), at);
        w.refresh();
        assert_eq!(w.view(&observer, "atlas")["waiting_for"], "1 subagent (child)");
        std::thread::sleep(std::time::Duration::from_millis(100));
        let actor = w.store.authenticate(Some(&child.token)).unwrap();
        w.store.connect(&actor, false);
        w.refresh();
        assert_eq!(w.view(&observer, "child")["state"], "idle");
        assert_eq!(w.view(&observer, "atlas")["state"], "idle");
    }

    /// `Monitor` runs a command and wakes the agent for each line. Its notice of a line has no status.
    #[test]
    fn an_agent_that_listens_in_monitor_is_idle_between_the_items() {
        let mut w = World::new();
        let atlas = w.store.register("atlas", false).unwrap();
        let observer = w.store.register("observer", false).unwrap();
        let at = w.now - Duration::minutes(5);
        w.owner("busy", true);
        w.append(None, tool(at, "watch", "Monitor", json!({ "command": "lalia --as atlas listen --format text", "description": "Lalia", "timeout_ms": 1_800_000 })));
        w.link(&atlas, None, at);
        w.store.connect(&w.store.authenticate(Some(&atlas.token)).unwrap(), false);
        w.refresh();
        assert_eq!(w.view(&observer, "atlas")["state"], "idle");
        w.append(None, result(at, "watch", json!({ "taskId": "b1", "timeoutMs": 1_800_000, "persistent": false })));
        let end = json!({ "type": "system", "subtype": "turn_duration", "timestamp": stamp(at) });
        w.append(None, end.clone());
        w.refresh();
        assert_eq!(w.view(&observer, "atlas")["state"], "idle");
        let notice = |event: &str| format!("<task-notification>\n<task-id>b1</task-id>\n<summary>Monitor event: \"Lalia\"</summary>\n<event>{event}</event>\n</task-notification>");
        let arrived = notice("notification 1");
        w.append(None, json!({ "type": "queue-operation", "operation": "enqueue", "timestamp": stamp(at), "content": arrived }));
        w.append(None, json!({ "type": "attachment", "timestamp": stamp(at), "attachment":
            { "type": "queued_command", "commandMode": "task-notification", "prompt": arrived } }));
        w.append(None, tool(at, "build", "Bash", json!({ "command": "do-work" })));
        w.refresh();
        assert_eq!(w.view(&observer, "atlas")["state"], "working");
        w.append(None, result(at, "build", json!({})));
        w.append(None, end);
        w.append(None, json!({ "type": "queue-operation", "operation": "enqueue", "timestamp": stamp(at),
            "content": notice("[Monitor expired after 30m]") }));
        w.refresh();
        assert_eq!(w.view(&observer, "atlas")["state"], "idle");
    }

    #[test]
    fn task_stop_removes_only_successfully_stopped_work() {
        let mut w = World::new();
        let atlas = w.store.register("atlas", false).unwrap();
        let observer = w.store.register("observer", false).unwrap();
        let at = w.now;
        w.owner("busy", true);
        for id in ["keep", "remove"] {
            w.append(None, tool(at, id, "Bash", json!({ "command": "do-work" })));
            w.append(None, result(at, id, json!({ "backgroundTaskId": id })));
            w.append(None, tool(at, &format!("stop-{id}"), "TaskStop", json!({ "task_id": id })));
            let mut stopped = result(at, &format!("stop-{id}"), json!({ "task_id": id, "task_type": "local_bash" }));
            stopped["message"]["content"][0]["is_error"] = (id == "keep").into();
            w.append(None, stopped);
        }
        // A notice can arrive during a turn, or start one after an explanation.
        for id in ["during", "after"] {
            w.append(None, tool(at, id, "Bash", json!({ "command": "do-work" })));
            w.append(None, result(at, id, json!({ "backgroundTaskId": id })));
        }
        let notice = |id| format!("<task-notification>\n<task-id>{id}</task-id>\n<status>completed</status>\n</task-notification>");
        w.append(None, json!({ "type": "attachment", "timestamp": stamp(at),
            "attachment": { "type": "queued_command", "commandMode": "task-notification", "prompt": notice("during") } }));
        w.append(None, json!({ "type": "user", "timestamp": stamp(at), "isMeta": true, "origin": { "kind": "task-notification" },
            "message": { "content": format!("This is an automatic event.\n\n{}", notice("after")) } }));
        // Nobody else can end the work of an agent by writing the same words.
        w.append(None, json!({ "type": "user", "timestamp": stamp(at), "message": { "content": format!("Explain this: {}", notice("keep")) } }));
        w.append(None, json!({ "type": "system", "subtype": "turn_duration", "timestamp": stamp(at) }));
        w.link(&atlas, None, at);
        w.refresh();
        assert_eq!(w.view(&observer, "atlas")["waiting_for"], "1 background command");
    }
}
