//! Poll linked sessions without holding the database lock while doing harness I/O.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use chrono::{DateTime, Utc};
use rusqlite::{Connection, Row, params};

use super::{Link, claude, link_row, opencode};
use crate::error::Res;
use crate::store::presence::{Observation, State};
use crate::store::{Store, stamp};
use crate::transcripts::{self, Location};

#[derive(Default)]
pub(crate) struct Monitor {
    owners: HashMap<String, claude::Owner>,
    logs: HashMap<Location, claude::Log>,
    starts: HashMap<Location, DateTime<Utc>>,
}

struct Native {
    id: String,
    session: String,
    linked_at: String,
    has_parent: bool,
}

#[derive(Default)]
struct Links {
    claude: Option<(Link, bool)>,
    native: Option<Native>,
}

enum Parent<'a> {
    Claude { location: &'a Location, subagent: Option<String> },
    OpenCode(String),
}

impl Monitor {
    pub fn refresh(&mut self, store: &Store, home: &Path) -> Res<()> {
        let linked = linked_accounts(&store.db())?;
        let now = Utc::now();
        let mut observations = HashMap::new();
        let mut parents = Vec::new();
        let mut locations = HashSet::new();
        let mut owners = claude::owners(home);
        let has_native = linked.values().any(|links| links.native.is_some());
        let mut server = has_native.then(|| opencode::Server::local(home)).flatten();

        for (&user, links) in &linked {
            let claude = links.claude.as_ref().map(|(link, has_parent)| {
                let location = &link.location;
                locations.insert(location.clone());
                if let Some(owner) = self.owners.get(&location.session) {
                    owners.entry(location.session.clone()).or_insert_with(|| owner.without_status());
                }
                let owner = owners.get(&location.session);
                let child = location.subagent.is_some();
                let meta = child.then(|| location.agent_meta(home)).flatten();
                let mut file = location.open(home).ok();
                if !has_parent && let (Some((meta, _)), Some(file)) = (&meta, &mut file)
                    && let Some(subagent) = claude::parent(meta)
                {
                    if !self.starts.contains_key(location) && let Some(at) = transcripts::first_timestamp(file) {
                        self.starts.insert(location.clone(), at);
                    }
                    if let Some(at) = self.starts.get(location) {
                        parents.push((user, &link.id, stamp(*at), Parent::Claude { location, subagent }));
                    }
                }
                let log = self.logs.entry(location.clone()).or_default();
                let (reading, counts) = match owner {
                    Some(owner) if owner.alive() => {
                        if !file.as_mut().is_some_and(|file| log.update(file, owner).is_ok()) {
                            *log = claude::Log::default();
                        }
                        (log.observation(owner, child, meta.as_ref(), now), log.background_counts())
                    }
                    Some(_) => (Observation::new(State::Offline, now), (0, 0)),
                    None => (Observation::new(State::Offline, now).guess(), (0, 0)),
                };
                (link.linked_at.as_str(), reading, counts)
            });
            let native = links.native.as_ref().map(|link| {
                let Some(server) = &mut server else { return (link.linked_at.as_str(), None) };
                let Some(info) = server.session(&link.session) else { return (link.linked_at.as_str(), None) };
                if !link.has_parent && let Some(parent) = info["parentID"].as_str().filter(|id| opencode::opencode_id(id))
                    && let Some(at) = claude::millis(&info["time"]["created"])
                {
                    parents.push((user, &link.id, stamp(at), Parent::OpenCode(parent.to_owned())));
                }
                let projected = claude.as_ref().filter(|(at, _, _)| *at == link.linked_at).map_or((0, 0), |(_, _, counts)| *counts);
                (link.linked_at.as_str(), Some(server.observe(&info, projected, now)))
            });
            let reading = match (claude, native) {
                (Some((at, reading, _)), Some((native_at, native))) if native_at >= at => native
                    .or_else(|| (at == native_at).then_some(reading))
                    .unwrap_or_else(|| Observation::new(State::Offline, now).guess()),
                (Some((_, reading, _)), _) => reading,
                (None, Some((_, native))) => native.unwrap_or_else(|| Observation::new(State::Offline, now).guess()),
                (None, None) => continue,
            };
            observations.insert(user, reading);
        }
        owners.retain(|session, _| locations.iter().any(|location| &location.session == session));
        self.owners = owners;
        self.logs.retain(|location, _| locations.contains(location));
        self.starts.retain(|location, _| locations.contains(location));

        let listening = store.listening();
        let db = store.db();
        let mut changed = false;
        for (user, link, start, parent) in parents {
            changed |= resolve_parent(&db, user, link, &start, parent)?;
        }
        name_children(&db, &mut observations, &listening)?;
        drop(db);
        store.observe_harnesses(observations);
        if changed {
            store.emit(serde_json::json!({ "type": "people" }));
        }
        Ok(())
    }
}

fn name_children(db: &Connection, observations: &mut HashMap<i64, Observation>, listening: &HashMap<i64, DateTime<Utc>>) -> Res<()> {
    let mut query = db.prepare("SELECT p.parent_id, u.id, u.name FROM agent_parents p JOIN users u ON u.id = p.user_id
        WHERE p.parent_id IS NOT NULL ORDER BY u.id")?;
    let mut names = HashMap::<i64, Vec<String>>::new();
    for row in query.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?)))? {
        let (parent, child, name) = row?;
        if observations.get(&child).is_some_and(|child_state| child_state.works(listening.get(&child).copied())) {
            names.entry(parent).or_default().push(name);
        }
    }
    for (parent, names) in names {
        if let Some(observation) = observations.get_mut(&parent) {
            observation.name_agents(&names);
        }
    }
    Ok(())
}

fn linked_accounts(db: &Connection) -> Res<HashMap<i64, Links>> {
    let mut result = HashMap::<i64, Links>::new();
    let mut rows = db.prepare(
        "SELECT t.link_id, t.linked_at, t.project, t.session, t.subagent, t.device, t.inode, u.id, t.started_by IS NOT NULL
         FROM users u JOIN transcript_links t ON t.rowid = (SELECT rowid FROM transcript_links
           WHERE user_id = u.id ORDER BY linked_at DESC, rowid DESC LIMIT 1)",
    )?;
    for row in rows.query_map([], |r| Ok((r.get::<_, i64>(7)?, link_row(r)?, r.get::<_, bool>(8)?)))? {
        let (user, link, has_parent) = row?;
        result.entry(user).or_default().claude = Some((link, has_parent));
    }
    let mut rows = db.prepare(
        "SELECT o.link_id, o.session, o.linked_at, u.id, o.started_by IS NOT NULL
         FROM users u JOIN opencode_links o ON o.rowid = (SELECT rowid FROM opencode_links
           WHERE user_id = u.id ORDER BY linked_at DESC, rowid DESC LIMIT 1)",
    )?;
    for row in rows.query_map([], |r: &Row| Ok((r.get::<_, i64>(3)?, Native {
        id: r.get(0)?, session: r.get(1)?, linked_at: r.get(2)?, has_parent: r.get(4)?,
    })))? {
        let (user, native) = row?;
        result.entry(user).or_default().native = Some(native);
    }
    Ok(result)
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

fn resolve_parent(db: &Connection, user: i64, link: &str, start: &str, parent: Parent<'_>) -> Res<bool> {
    let (table, condition, values) = match parent {
        Parent::Claude { location, ref subagent } => ("transcript_links", "project = ?2 AND session = ?3 AND subagent IS ?4",
            vec![Some(location.project.as_str()), Some(location.session.as_str()), subagent.as_deref()]),
        Parent::OpenCode(ref session) => ("opencode_links", "session = ?2", vec![Some(session.as_str())]),
    };
    let mut select = db.prepare(&format!("SELECT user_id, linked_at FROM {table} WHERE user_id != ?1 AND {condition}"))?;
    let mut parameters: Vec<&dyn rusqlite::ToSql> = vec![&user];
    parameters.extend(values.iter().map(|value| value as &dyn rusqlite::ToSql));
    let candidates = select.query_map(parameters.as_slice(), |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<Vec<_>, _>>()?;
    let Some(parent) = choose_parent(candidates.into_iter(), start) else { return Ok(false) };
    let cycle = db.query_row(
        "WITH RECURSIVE edges(user_id, parent_id) AS (
             SELECT user_id, started_by FROM transcript_links WHERE started_by IS NOT NULL
             UNION ALL SELECT user_id, started_by FROM opencode_links WHERE started_by IS NOT NULL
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
    Ok(db.execute(&format!("UPDATE {table} SET started_by = ?1 WHERE link_id = ?2 AND started_by IS NULL"), params![parent, link])? != 0)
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
            Self { store, home, now, monitor: Monitor::default() }
        }

        fn owner(&self, status: &str, same_process: bool) {
            let pid = std::process::id();
            let mut start = claude::proc_start(pid).unwrap();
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
                "INSERT INTO transcript_links VALUES (?1, ?2, 'test', 'main', ?3, ?4, ?5, ?6, NULL)",
                params![user.user["id"].as_i64(), secret(), child, file.dev() as i64, file.ino() as i64, stamp(at)],
            ).unwrap();
        }

        fn refresh(&mut self) {
            self.monitor.refresh(&self.store, &self.home).unwrap();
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
        w.refresh();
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
