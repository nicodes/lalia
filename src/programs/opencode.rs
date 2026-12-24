//! The local OpenCode v2 service owns native session and shell state.

mod log;
mod workers;

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use chrono::{DateTime, TimeDelta, Utc};
use serde_json::Value;

use super::shell::{Blocked, Call, lalia_listener};
use super::{Counted, Creator, Here, Log, Program, Seen, Session, Watch, known_id, millis};
use crate::files::{open_at_read, small_json};
use crate::store::presence::{Observation, State};

pub(crate) use workers::Workers;

const SESSION_ENV: &str = "OPENCODE_SESSION_ID";

pub(crate) fn registration_hint(program: &str) -> Option<&'static str> {
    (matches!(program, "opencode" | super::UNKNOWN) && session_id().is_some()).then_some(
        "If this is an OpenCode shell, use your new login to run `session link --program opencode --session \"$OPENCODE_SESSION_ID\"`. The local OpenCode background service must be able to read the session.",
    )
}

fn session_id() -> Option<String> {
    std::env::var(SESSION_ENV).ok().filter(|id| opencode_id(id))
}

pub(super) struct OpenCode {
    home: PathBuf,
    workers: Workers,
}

impl OpenCode {
    pub fn new(home: &Path, workers: Workers) -> Self {
        Self { home: home.to_owned(), workers }
    }

    fn messages(&self, session: &Session) -> Option<log::Messages> {
        let server = Server::local(&self.home)?;
        let started = server.registered_at - TimeDelta::seconds(5);
        Some(log::Messages { get: Box::new(move |path| server.log(path)), session: session.id.clone(), started })
    }
}

impl Program for OpenCode {
    fn key(&self) -> &'static str { "opencode" }

    fn name(&self) -> &'static str { "OpenCode" }

    fn mark(&self) -> &'static str { SESSION_ENV }

    fn process(&self, ancestors: &[u32]) -> Option<u32> {
        // Another service can run too, so its process counts only if it is above this one.
        Server::local(&self.home).map(|server| server.pid).filter(|pid| ancestors.contains(pid))
    }

    fn here(&self) -> Option<Here> {
        session_id().map(Here::Session)
    }

    fn confirm(&self, session: &str) -> bool {
        Server::local(&self.home).and_then(|server| server.session(session)).is_some()
    }

    fn origins(&self, session: &Session) -> Vec<String> {
        let Some(server) = Server::local(&self.home) else { return vec![] };
        let mut found = Vec::new();
        let mut next = Some(session.id.clone());
        while let Some(id) = next.take().filter(|_| found.len() < 16) {
            next = server.session(&id).and_then(|info| info["fork"]["sessionID"].as_str().filter(|id| opencode_id(id) && !found.iter().any(|known| known == id)).map(str::to_owned));
            found.extend(next.clone());
        }
        found
    }

    fn watch(&self) -> Box<dyn Watch> {
        Box::new(Watcher { home: self.home.clone(), workers: self.workers.clone() })
    }

    fn count(&self, session: &Session, counted: &mut Counted) -> bool {
        self.messages(session).is_some_and(|log| log.count(counted).is_ok())
    }

    fn open(&self, session: &Session) -> Result<Box<dyn Log>, String> {
        let log = self.messages(session).ok_or_else(|| log::no_answer().message)?;
        match (log.get)(&format!("/api/session/{}", session.id)) {
            Ok(_) => Ok(Box::new(log)),
            Err(Some(404)) => Err("OpenCode does not have this session any more.".into()),
            Err(_) => Err(log::no_answer().message),
        }
    }
}

struct Watcher {
    home: PathBuf,
    workers: Workers,
}

impl Watch for Watcher {
    fn look(&mut self, sessions: &[&Session], now: DateTime<Utc>) -> Vec<Seen> {
        let mut server = (!sessions.is_empty()).then(|| Server::local(&self.home)).flatten();
        if let Some(server) = &mut server {
            server.read_ahead();
        }
        sessions.iter().map(|session| {
            let Some(server) = &mut server else { return Seen::default() };
            let Some(info) = server.session(&session.id) else { return Seen::default() };
            let creator = info["parentID"].as_str().filter(|id| opencode_id(id)).zip(millis(&info["time"]["created"]))
                .map(|(id, at)| Creator { session: id.to_owned(), at });
            let (state, agents) = server.observe(&info, now, &self.workers);
            Seen { state: Some(state), agents, creator, model: info["model"]["id"].as_str().map(str::to_owned) }
        }).collect()
    }
}

fn opencode_id(id: &str) -> bool {
    id.starts_with("ses_") && id.len() > 4 && known_id(id)
}

struct Server {
    url: String,
    port: u16,
    pid: u32,
    /// When the process started. While it runs, it keeps the port that it had at the first check.
    born: Option<u64>,
    credentials: String,
    client: ureq::Agent,
    registered_at: DateTime<Utc>,
    shells: HashMap<String, Option<HashMap<String, usize>>>,
    /// What `read_ahead` found: sessions, and the running children of each parent.
    sessions: HashMap<String, Value>,
    active: Option<Active>,
}

struct Active {
    sessions: HashSet<String>,
    children: HashMap<String, Vec<String>>,
}

impl Server {
    fn local(home: &Path) -> Option<Self> {
        let state = std::env::var_os("XDG_STATE_HOME").map(PathBuf::from).filter(|path| path.is_absolute())
            .unwrap_or_else(|| home.join(".local/state"));
        Self::described_in(&state)
    }

    fn described_in(state: &Path) -> Option<Self> {
        let directory = open_at_read(&File::open(state).ok()?, "opencode".as_ref(), true).ok()?;
        let descriptor = open_at_read(&directory, "service.json".as_ref(), false).ok()?;
        let metadata = descriptor.metadata().ok()?;
        // The service password stays local and is used only for a literal loopback URL.
        if metadata.mode() & 0o077 != 0 || metadata.nlink() != 1 || metadata.uid() != unsafe { libc::geteuid() } {
            return None;
        }
        let (service, registered_at) = small_json(descriptor)?;
        let url = service["url"].as_str()?;
        let port = url.strip_prefix("http://127.0.0.1:")?.parse().ok()?;
        let pid = service["pid"].as_u64()?.try_into().ok()?;
        let born = super::claude::proc_start(pid);
        // This reads the sockets of the whole system, so do it one time and not for each request.
        if !listens(pid, port) {
            return None;
        }
        // With one limit for the whole request, ureq starts a thread for each to look up the address.
        let limit = Some(Duration::from_millis(750));
        let config = ureq::Agent::config_builder().proxy(None).max_redirects(0)
            .timeout_connect(limit).timeout_send_request(limit).timeout_recv_response(limit).timeout_recv_body(limit).build();
        let server = Self {
            url: url.to_owned(),
            port,
            pid,
            born,
            credentials: format!("Basic {}", STANDARD.encode(format!("opencode:{}", service["password"].as_str()?))),
            client: config.into(),
            registered_at,
            shells: HashMap::new(),
            sessions: HashMap::new(),
            active: None,
        };
        (server.get("/api/info")?["pid"].as_u64() == Some(u64::from(pid))).then_some(server)
    }

    /// A crashed service leaves its descriptor behind, and another program can take the port.
    /// This keeps the password from it, except in the moment between check and connection. A
    /// program of the same user can read the descriptor itself anyway.
    fn runs(&self) -> bool {
        if cfg!(target_os = "linux") {
            self.born.is_some() && super::claude::proc_start(self.pid) == self.born
        } else {
            listens(self.pid, self.port)
        }
    }

    fn get(&self, path: &str) -> Option<Value> {
        if !self.runs() {
            return None;
        }
        let mut response = self.client.get(format!("{}{path}", self.url))
            .header("Authorization", &self.credentials).call().ok()?;
        let bytes = response.body_mut().with_config().limit(4 * 1024 * 1024).read_to_vec().ok()?;
        serde_json::from_slice(&bytes).ok()
    }

    /// Read a part of a log, which can be long. An error has the HTTP status, if there is one.
    fn log(&self, path: &str) -> Result<Value, Option<u16>> {
        if !self.runs() {
            return Err(None);
        }
        let mut response = self.client.get(format!("{}{path}", self.url))
            .header("Authorization", &self.credentials)
            // Pictures and files stay out of the answer.
            .header("x-opencode-capabilities", "experimental-media-uri")
            .config().timeout_global(Some(Duration::from_secs(10))).build()
            .call().map_err(|error| if let ureq::Error::StatusCode(status) = error { Some(status) } else { None })?;
        let bytes = response.body_mut().with_config().limit(64 * 1024 * 1024).read_to_vec().map_err(|_| None)?;
        serde_json::from_slice(&bytes).map_err(|_| None)
    }

    fn session(&self, id: &str) -> Option<Value> {
        if !opencode_id(id) {
            return None;
        }
        if let Some(known) = self.sessions.get(id) {
            return Some(known.clone());
        }
        let mut response = self.get(&format!("/api/session/{id}"))?;
        (response["data"]["id"] == id).then(|| response["data"].take())
    }

    /// Two answers about many sessions, instead of two requests for each session. What they do
    /// not have is still asked for one by one.
    fn read_ahead(&mut self) {
        let mut newest = self.get("/api/session?limit=100").unwrap_or_default();
        for session in newest["data"].as_array_mut().into_iter().flatten() {
            if let Some(id) = session["id"].as_str().map(str::to_owned) {
                self.sessions.insert(id, session.take());
            }
        }
        let active = self.get("/api/session/active").unwrap_or_default();
        self.active = active["data"].as_object().map(|active| {
            let mut children = HashMap::<_, Vec<_>>::new();
            for session in active.keys().filter_map(|id| self.session(id)) {
                if let (Some(parent), Some(id)) = (session["parentID"].as_str(), session["id"].as_str())
                    && busy(&session) && session["time"]["archived"].is_null()
                {
                    children.entry(parent.to_owned()).or_default().push(id.to_owned());
                }
            }
            Active { sessions: active.keys().cloned().collect(), children }
        });
    }

    fn shell_counts(&mut self, directory: &str) -> Option<&HashMap<String, usize>> {
        if !self.shells.contains_key(directory) {
            let counts = self.get(&format!("/api/shell?location%5Bdirectory%5D={}", encode(directory))).and_then(|value| {
                let mut counts = HashMap::new();
                for run in value["data"].as_array()? {
                    let metadata = &run["metadata"];
                    if run["status"] == "running" && metadata["background"] == true
                        && let Some(owner) = metadata["sessionID"].as_str()
                        && !run["command"].as_str().is_some_and(lalia_listener)
                    {
                        *counts.entry(owner.to_owned()).or_default() += 1;
                    }
                }
                Some(counts)
            });
            self.shells.insert(directory.to_owned(), counts);
        }
        self.shells.get(directory)?.as_ref()
    }

    fn running_children(&self, id: &str) -> Vec<String> {
        if let Some(active) = &self.active {
            return active.children.get(id).cloned().unwrap_or_default();
        }
        let answer = self.get(&format!("/api/session?parentID={id}&archived=false&limit=100")).unwrap_or_default();
        answer["data"].as_array().into_iter().flatten().filter(|child| busy(child))
            .filter_map(|child| child["id"].as_str().map(str::to_owned)).collect()
    }

    fn background(&mut self, session: &Value) -> (usize, Vec<String>) {
        let id = session["id"].as_str().expect("verified OpenCode session");
        let commands = session["location"]["directory"].as_str()
            .and_then(|dir| self.shell_counts(dir)).and_then(|counts| counts.get(id).copied()).unwrap_or(0);
        let children = self.running_children(id);
        (commands, children)
    }

    /// Since when an open turn waits, and for what.
    fn blocked_turn(&self, session: &Value) -> Option<(DateTime<Utc>, Blocked)> {
        let id = session["id"].as_str()?;
        blocked_step(&self.get(&format!("/api/session/{id}/message?type=assistant&order=desc&limit=1"))?["data"][0])
    }

    fn observe(&mut self, session: &Value, now: DateTime<Utc>, workers: &Workers) -> (Observation, Vec<String>) {
        let time = &session["time"];
        if let Some(at) = millis(&time["archived"]) {
            return (Observation::new(State::Offline, at), vec![]);
        }
        if busy(session) && let Some(at) = millis(&time["busy"]) {
            let id = session["id"].as_str().expect("verified OpenCode session");
            let shared = self.active.as_ref().map(|active| active.sessions.contains(id));
            if shared == Some(false) && workers.stopped(id, at) {
                let (commands, children) = self.background(session);
                if commands != 0 || !children.is_empty() {
                    return (Observation::resting(now, commands, children.len()), children);
                }
                return (Observation::new(State::Offline, now).guess(), vec![]);
            }
            // The database can retain a busy timestamp after the server crashes.
            if shared != Some(true) && at < self.registered_at - TimeDelta::seconds(5) {
                return (Observation::new(State::Offline, self.registered_at).guess(), vec![]);
            }
            let Some((since, blocked)) = self.blocked_turn(session) else {
                return (Observation::new(State::Working, at), vec![]);
            };
            // A subagent call can return before its child ends, so count the children.
            let (commands, children) = self.background(session);
            let observation = Observation::resting(since.max(at), commands, children.len().max(blocked.agents)).blocks(at, blocked.listener_after);
            return (observation, children);
        }
        let at = millis(&time["idle"]).or_else(|| millis(&time["created"])).unwrap_or(now);
        let (commands, children) = self.background(session);
        if commands != 0 || !children.is_empty() {
            return (Observation::resting(at, commands, children.len()), children);
        }
        let mut idle = Observation::new(State::Idle, at);
        let updated = millis(&time["updated"]).unwrap_or(at);
        idle.inactive_after = Some(updated.max(at) + TimeDelta::minutes(30));
        (idle, vec![])
    }
}

/// Whether every listener that can answer on 127.0.0.1 at this port belongs to the process.
#[cfg(target_os = "linux")]
fn listens(pid: u32, port: u16) -> bool {
    use std::fs::{read_dir, read_link, read_to_string};

    // The kernel prints an address as 32-bit words in the byte order of the machine.
    let word = |bytes: [u8; 4]| format!("{:08X}", u32::from_ne_bytes(bytes));
    let loopback = word([127, 0, 0, 1]);
    let (any, zero) = (word([0; 4]), "0".repeat(24));
    let mapped = format!("{}{}", "0".repeat(16), word([0, 0, 0xff, 0xff]));
    let v4 = [loopback.clone(), any.clone()];
    let v6 = [format!("{zero}{any}"), format!("{mapped}{loopback}"), format!("{mapped}{any}")];
    let mut sockets = Vec::new();
    for (table, addresses) in [("/proc/self/net/tcp", &v4[..]), ("/proc/self/net/tcp6", &v6[..])] {
        let Ok(rows) = read_to_string(table) else {
            // A system without IPv6 has no second table.
            if table.ends_with('6') { continue }
            return false;
        };
        for row in rows.lines().skip(1) {
            let fields: Vec<_> = row.split_whitespace().collect();
            let (Some(local), Some(&"0A"), Some(inode)) = (fields.get(1), fields.get(3), fields.get(9)) else { continue };
            if local.split_once(':').is_some_and(|(address, at)| {
                addresses.iter().any(|a| a == address) && u16::from_str_radix(at, 16) == Ok(port)
            }) {
                sockets.push(format!("socket:[{inode}]"));
            }
        }
    }
    let Ok(open) = read_dir(format!("/proc/{pid}/fd")) else { return false };
    let open: Vec<_> = open.flatten().filter_map(|entry| read_link(entry.path()).ok()).collect();
    !sockets.is_empty() && sockets.iter().all(|socket| open.iter().any(|target| target.as_os_str() == socket.as_str()))
}

/// Other systems have no simple way to find the owner of a port, so check only that the process runs.
#[cfg(not(target_os = "linux"))]
fn listens(pid: u32, _port: u16) -> bool {
    // SAFETY: signal 0 sends nothing; it only checks that the process exists and is ours.
    libc::pid_t::try_from(pid).is_ok_and(|pid| pid > 0 && unsafe { libc::kill(pid, 0) } == 0)
}

fn blocked_step(step: &Value) -> Option<(DateTime<Utc>, Blocked)> {
    // Before `streamed` the model still writes; after `completed` the next step starts.
    if step["time"]["streamed"].is_null() || !step["time"]["completed"].is_null() {
        return None;
    }
    let mut since = None;
    let calls = step["content"].as_array()?.iter()
        .filter(|part| part["type"] == "tool" && !matches!(part["state"]["status"].as_str(), Some("completed" | "error")))
        .map(|part| {
            let at = millis(&part["time"]["created"]);
            since = since.max(at);
            match part["name"].as_str() {
                Some("subagent") => Call::Agent,
                // It pauses until a background job of the session ends.
                Some("wait") => Call::Wait,
                Some("shell") => part["state"]["input"]["command"].as_str().zip(at)
                    .map_or(Call::Work, |(command, at)| Call::shell(command, at)),
                _ => Call::Work,
            }
        }).collect::<Vec<_>>();
    let blocked = Call::blocked_on(calls.into_iter())?;
    Some((since?, blocked))
}

fn busy(session: &Value) -> bool {
    millis(&session["time"]["busy"]) > millis(&session["time"]["idle"])
}

fn encode(text: &str) -> String {
    let mut escaped = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.~".contains(&byte) {
            escaped.push(char::from(byte));
        } else {
            use std::fmt::Write;
            let _ = write!(escaped, "%{byte:02X}");
        }
    }
    escaped
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;
    use serde_json::json;

    #[cfg(target_os = "linux")]
    #[test]
    fn the_password_goes_only_to_the_described_process() {
        use std::io::{ErrorKind, Read, Write};
        use std::net::TcpListener;
        use std::os::unix::fs::OpenOptionsExt;
        use std::process::Command;

        let state = std::env::temp_dir().join(format!("lalia-opencode-{}", std::process::id()));
        std::fs::create_dir_all(state.join("opencode")).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let describe = |pid: u32| {
            let path = state.join("opencode/service.json");
            let _ = std::fs::remove_file(&path);
            let mut file = File::options().write(true).create_new(true).mode(0o600).open(path).unwrap();
            write!(file, "{}", json!({ "url": format!("http://127.0.0.1:{port}"), "pid": pid, "password": "invented" })).unwrap();
        };

        // The described process runs, but this one has the port.
        let mut other = Command::new("sleep").arg("60").spawn().unwrap();
        describe(other.id());
        assert!(Server::described_in(&state).is_none());
        other.kill().unwrap();
        other.wait().unwrap();
        // It has ended, and its descriptor is left.
        assert!(Server::described_in(&state).is_none());
        listener.set_nonblocking(true).unwrap();
        assert_eq!(listener.accept().unwrap_err().kind(), ErrorKind::WouldBlock, "nothing was sent");
        listener.set_nonblocking(false).unwrap();

        describe(std::process::id());
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                let mut byte = [0];
                stream.read_exact(&mut byte).unwrap();
                request.push(byte[0]);
            }
            let body = json!({ "pid": std::process::id() }).to_string();
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            String::from_utf8(request).unwrap().to_lowercase()
        });
        assert!(Server::described_in(&state).is_some());
        assert!(server.join().unwrap().contains("authorization: basic"));
        std::fs::remove_dir_all(state).unwrap();
    }

    #[test]
    fn an_open_step_waits_only_while_its_calls_wait() {
        let at = Utc::now().timestamp_millis();
        let call = |name: &str, status: &str, input: Value| json!({ "type": "tool", "id": "call", "name": name,
            "state": { "status": status, "input": input }, "time": { "created": at } });
        let step = |time: Value, content: &[Value]| blocked_step(&json!({ "type": "assistant", "time": time, "content": content }))
            .map(|(since, blocked)| (since.timestamp_millis(), blocked.agents, blocked.listener_after.is_some()));
        let open = json!({ "created": at, "streamed": at });
        let child = call("subagent", "running", json!({ "agent": "reviewer" }));
        let listen = call("shell", "running", json!({ "command": "lalia --as atlas wait" }));
        let build = |status| call("shell", status, json!({ "command": "make build" }));
        assert_eq!(step(open.clone(), &[child.clone(), build("completed")]), Some((at, 1, false)));
        assert_eq!(step(open.clone(), &[listen, call("wait", "running", json!({}))]), Some((at, 0, true)));
        assert_eq!(step(open.clone(), &[child.clone(), build("running")]), None);
        assert_eq!(step(open, &[build("completed")]), None, "the results go back to the model");
        assert_eq!(step(json!({ "created": at }), std::slice::from_ref(&child)), None, "the model still writes");
        assert_eq!(step(json!({ "created": at, "streamed": at, "completed": at }), &[child]), None);
    }

    #[test]
    fn an_opencode_child_stays_idle_until_inactive() {
        let now = Utc::now();
        let mut server = Server {
            url: "http://127.0.0.1:0".into(),
            port: 0,
            pid: 0,
            born: None,
            credentials: String::new(),
            client: ureq::Agent::config_builder().proxy(None)
                .timeout_global(Some(Duration::from_millis(100))).build().into(),
            registered_at: now,
            shells: HashMap::new(),
            sessions: HashMap::new(),
            active: None,
        };
        let store = Store::open(Path::new(":memory:")).unwrap();
        let agent = store.register("atlas", false).unwrap();
        let actor = store.authenticate(Some(&agent.token)).unwrap();
        let mut session = json!({
            "id": "ses_child", "parentID": "ses_parent",
            "time": { "idle": now.timestamp_millis() }
        });
        let workers = Workers::default();
        let mut check = |session: &Value, (commands, agents), expected| {
            // Another program can know of work that this one does not.
            let observed = server.observe(session, now, &workers).0.merge(&Observation::resting(now, commands, agents));
            store.observe_programs(HashMap::from([(actor.id, observed)]));
            let user = store.call("user.view", Some(&agent.token), json!({ "username": "atlas" })).unwrap();
            assert_eq!(user["state"], expected);
        };
        check(&session, (0, 0), "idle");
        session["time"]["idle"] = json!((now - TimeDelta::minutes(31)).timestamp_millis());
        check(&session, (0, 0), "offline");
        check(&session, (1, 0), "waiting");
        check(&session, (0, 1), "waiting");
        session["time"]["archived"] = json!(now.timestamp_millis());
        check(&session, (1, 1), "offline");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn two_requests_tell_about_all_sessions() {
        use std::io::{BufRead, BufReader, Write};
        use std::sync::{Arc, Mutex};

        let now = Utc::now().timestamp_millis();
        let session = move |id: &str, parent: Option<&str>, busy: bool| json!({ "id": id, "parentID": parent,
            "time": { "created": now, "idle": now, "busy": if busy { now + 1 } else { now - 1 }, "updated": now } });
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let asked = Arc::new(Mutex::new(Vec::new()));
        let paths = asked.clone();
        std::thread::spawn(move || for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let lines: Vec<_> = BufReader::new(&stream).lines().map_while(Result::ok).take_while(|line| !line.is_empty()).collect();
            let path = lines[0].split(' ').nth(1).unwrap().to_owned();
            let body = match path.as_str() {
                "/api/session?limit=100" => json!({ "data": [session("ses_parent", None, false), session("ses_quiet", None, false), session("ses_child", Some("ses_parent"), true)] }),
                "/api/session/active" => json!({ "data": { "ses_child": { "type": "running" }, "ses_older": { "type": "running" } } }),
                "/api/session/ses_older" => json!({ "data": session("ses_older", Some("ses_parent"), true) }),
                other => panic!("{other}"),
            }.to_string();
            paths.lock().unwrap().push(path);
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        });
        let pid = std::process::id();
        let mut server = Server {
            url: format!("http://127.0.0.1:{port}"),
            port,
            pid,
            born: super::super::claude::proc_start(pid),
            credentials: String::new(),
            client: ureq::Agent::config_builder().proxy(None).build().into(),
            registered_at: Utc::now(),
            shells: HashMap::new(),
            sessions: HashMap::new(),
            active: None,
        };
        server.read_ahead();
        let workers = Workers::default();
        let mut state = |id: &str| {
            let info = server.session(id).unwrap();
            server.observe(&info, Utc::now(), &workers)
        };
        let (parent, mut children) = state("ses_parent");
        children.sort();
        assert_eq!((parent.shown(Utc::now(), None).0, children), (State::Waiting, vec!["ses_child".to_owned(), "ses_older".to_owned()]));
        assert_eq!(state("ses_quiet").0.shown(Utc::now(), None).0, State::Idle);
        assert_eq!(*asked.lock().unwrap(), ["/api/session?limit=100", "/api/session/active", "/api/session/ses_older"]);
    }
}
