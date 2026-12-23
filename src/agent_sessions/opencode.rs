//! The local OpenCode v2 service owns native session and shell state.

use std::collections::HashMap;
use std::fs::File;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use chrono::{DateTime, TimeDelta, Utc};
use serde_json::Value;

use super::claude::{Blocked, Call, lalia_listener, millis};
use crate::files::open_at_read;
use crate::store::presence::{Observation, State};
use crate::transcripts::{known_id, small_json};

pub(crate) fn opencode_id(id: &str) -> bool {
    id.starts_with("ses_") && id.len() > 4 && known_id(id)
}

pub(super) struct Server {
    url: String,
    credentials: String,
    client: ureq::Agent,
    registered_at: DateTime<Utc>,
    shells: HashMap<String, Option<HashMap<String, usize>>>,
}

impl Server {
    pub fn local(home: &Path) -> Option<Self> {
        let state = std::env::var_os("XDG_STATE_HOME").map(PathBuf::from).filter(|path| path.is_absolute())
            .unwrap_or_else(|| home.join(".local/state"));
        let directory = open_at_read(&File::open(state).ok()?, "opencode".as_ref(), true).ok()?;
        let descriptor = open_at_read(&directory, "service.json".as_ref(), false).ok()?;
        let metadata = descriptor.metadata().ok()?;
        // The service password stays local and is used only for a literal loopback URL.
        if metadata.mode() & 0o077 != 0 || metadata.nlink() != 1 || metadata.uid() != unsafe { libc::geteuid() } {
            return None;
        }
        let (service, registered_at) = small_json(descriptor)?;
        let url = service["url"].as_str()?;
        url.strip_prefix("http://127.0.0.1:")?.parse::<u16>().ok()?;
        let pid = service["pid"].as_u64()?;
        let config = ureq::Agent::config_builder().proxy(None).max_redirects(0)
            .timeout_global(Some(Duration::from_millis(750))).build();
        let server = Self {
            url: url.to_owned(),
            credentials: format!("Basic {}", STANDARD.encode(format!("opencode:{}", service["password"].as_str()?))),
            client: config.into(),
            registered_at,
            shells: HashMap::new(),
        };
        (server.get("/api/info")?["pid"].as_u64() == Some(pid)).then_some(server)
    }

    fn get(&self, path: &str) -> Option<Value> {
        let mut response = self.client.get(format!("{}{path}", self.url))
            .header("Authorization", &self.credentials).call().ok()?;
        let bytes = response.body_mut().with_config().limit(4 * 1024 * 1024).read_to_vec().ok()?;
        serde_json::from_slice(&bytes).ok()
    }

    pub fn session(&self, id: &str) -> Option<Value> {
        if !opencode_id(id) {
            return None;
        }
        let mut response = self.get(&format!("/api/session/{id}"))?;
        (response["data"]["id"] == id).then(|| response["data"].take())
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

    fn running_children(&self, id: &str) -> Option<usize> {
        let answer = self.get(&format!("/api/session?parentID={id}&archived=false&limit=100"))?;
        Some(answer["data"].as_array()?.iter().filter(|child| busy(child)).count())
    }

    fn background(&mut self, session: &Value, projected: (usize, usize)) -> (usize, usize) {
        let id = session["id"].as_str().expect("verified OpenCode session");
        let commands = session["location"]["directory"].as_str()
            .and_then(|dir| self.shell_counts(dir)).map_or(projected.0, |counts| counts.get(id).copied().unwrap_or(0).max(projected.0));
        let children = self.running_children(id).map_or(projected.1, |count| count.max(projected.1));
        (commands, children)
    }

    /// Since when an open turn waits, and for what.
    fn blocked_turn(&self, session: &Value) -> Option<(DateTime<Utc>, Blocked)> {
        let id = session["id"].as_str()?;
        blocked_step(&self.get(&format!("/api/session/{id}/message?type=assistant&order=desc&limit=1"))?["data"][0])
    }

    pub fn observe(&mut self, session: &Value, projected: (usize, usize), now: DateTime<Utc>) -> Observation {
        let time = &session["time"];
        if let Some(at) = millis(&time["archived"]) {
            return Observation::new(State::Offline, at);
        }
        if busy(session) && let Some(at) = millis(&time["busy"]) {
            // The database can retain a busy timestamp after the server crashes.
            if at < self.registered_at - TimeDelta::seconds(5) {
                return Observation::new(State::Offline, self.registered_at).guess();
            }
            let Some((since, blocked)) = self.blocked_turn(session) else {
                return Observation::new(State::Working, at);
            };
            // A subagent call can return before its child ends, so count the children.
            let (commands, children) = self.background(session, projected);
            return Observation::resting(since.max(at), commands, children.max(blocked.agents)).blocks(at, blocked.listener_after);
        }
        let at = millis(&time["idle"]).or_else(|| millis(&time["created"])).unwrap_or(now);
        let (commands, children) = self.background(session, projected);
        if commands != 0 || children != 0 {
            return Observation::resting(at, commands, children);
        }
        let mut idle = Observation::new(State::Idle, at);
        let updated = millis(&time["updated"]).unwrap_or(at);
        idle.inactive_after = Some(updated.max(at) + TimeDelta::minutes(30));
        idle
    }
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
            credentials: String::new(),
            client: ureq::Agent::config_builder().proxy(None)
                .timeout_global(Some(Duration::from_millis(100))).build().into(),
            registered_at: now,
            shells: HashMap::new(),
        };
        let store = Store::open(Path::new(":memory:")).unwrap();
        let agent = store.register("atlas", false).unwrap();
        let actor = store.authenticate(Some(&agent.token)).unwrap();
        let mut session = json!({
            "id": "ses_child", "parentID": "ses_parent",
            "time": { "idle": now.timestamp_millis() }
        });
        let mut check = |session: &Value, projected, expected| {
            let observed = server.observe(session, projected, now);
            store.observe_harnesses(HashMap::from([(actor.id, observed)]));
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
}
