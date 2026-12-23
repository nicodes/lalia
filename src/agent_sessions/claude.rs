//! Read Claude Code presence metadata and replay just the state records of its logs.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io;
use std::path::Path;
use std::sync::LazyLock;

use chrono::{DateTime, Utc};
use regex::Regex;
use serde_json::Value;

use crate::files::open_at_read;
use crate::store::presence::{Observation, State};
use crate::transcripts::{self, timestamp};

#[derive(Clone)]
pub(super) struct Owner {
    pid: u32,
    proc_start: u64,
    born: Option<DateTime<Utc>>,
    status: Option<String>,
    status_at: Option<DateTime<Utc>>,
}

impl Owner {
    pub fn alive(&self) -> bool {
        proc_start(self.pid) == Some(self.proc_start)
    }

    pub fn without_status(&self) -> Self {
        Self { status: None, status_at: None, ..self.clone() }
    }

    fn fallback(&self, now: DateTime<Utc>) -> Observation {
        let at = self.status_at.unwrap_or(now);
        match self.status.as_deref() {
            Some("busy") => Observation::new(State::Working, at),
            Some("idle") => Observation::new(State::Idle, at),
            _ => Observation::new(State::Idle, at).guess(),
        }
    }
}

pub(super) fn proc_start(pid: u32) -> Option<u64> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let mut fields = stat.rsplit_once(')')?.1.split_whitespace();
    if matches!(fields.next()?, "Z" | "X") {
        return None;
    }
    fields.nth(18)?.parse().ok()
}

pub(super) fn millis(value: &Value) -> Option<DateTime<Utc>> {
    DateTime::from_timestamp_millis(value.as_i64()?)
}

/// Include dead records, so an old PID does not fall back to Lalia activity.
pub(super) fn owners(home: &Path) -> HashMap<String, Owner> {
    let mut owners = HashMap::<String, Owner>::new();
    let directory = || {
        let root = open_at_read(&File::open(home)?, ".claude".as_ref(), true)?;
        open_at_read(&root, "sessions".as_ref(), true)
    };
    let Ok(directory) = directory() else { return owners };
    for entry in fs::read_dir(home.join(".claude/sessions")).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let Some(pid) = name.to_str().and_then(|n| n.strip_suffix(".json")).and_then(|n| n.parse::<u32>().ok()) else { continue };
        let Ok(file) = open_at_read(&directory, &name, false) else { continue };
        let Some((record, _)) = transcripts::small_json(file) else { continue };
        let Some(session) = record["sessionId"].as_str().filter(|id| transcripts::known_id(id)) else { continue };
        let Some(proc_start) = record["procStart"].as_u64().or_else(|| record["procStart"].as_str()?.parse().ok()) else { continue };
        if record["pid"].as_u64() != Some(u64::from(pid)) {
            continue;
        }
        let owner = Owner {
            pid, proc_start,
            born: millis(&record["sessionSince"]).or_else(|| millis(&record["startedAt"])),
            status: record["status"].as_str().map(str::to_owned),
            status_at: millis(&record["statusUpdatedAt"]),
        };
        let priority = |o: &Owner| (o.alive(), o.born);
        if owners.get(session).is_none_or(|old| priority(&owner) > priority(old)) {
            owners.insert(session.to_owned(), owner);
        }
    }
    owners
}

/// What an open tool call does to the turn that made it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Call {
    Work,
    /// It only waits for something else to end.
    Wait,
    /// A subagent does the work; its caller only waits for it.
    Agent,
    /// The command started at this time, and can listen for notifications at some point.
    Listener(DateTime<Utc>),
}

/// What an open turn waits for.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Blocked {
    pub agents: usize,
    /// It waits only while a listener is connected that started after this time.
    pub listener_after: Option<DateTime<Utc>>,
}

impl Call {
    /// The text only says that the command can listen. The connection of the listener
    /// says when it does, so the form of the command does not matter.
    pub fn shell(command: &str, at: DateTime<Utc>) -> Self {
        let listens = command.contains("lalia") && ["wait", "listen"].iter().any(|word| command.contains(word));
        if listens { Self::Listener(at) } else { Self::Work }
    }

    /// None if any of the open calls does work, or if there is none.
    pub fn blocked_on(calls: impl Iterator<Item = Self>) -> Option<Blocked> {
        let mut blocked = None::<Blocked>;
        for call in calls {
            let blocked = blocked.get_or_insert_default();
            match call {
                Self::Work => return None,
                Self::Wait => {}
                Self::Agent => blocked.agents += 1,
                Self::Listener(at) => blocked.listener_after = blocked.listener_after.max(Some(at)),
            }
        }
        blocked
    }
}

#[derive(Default)]
pub(super) struct Log {
    offset: u64,
    epoch: Option<(u32, u64, Option<DateTime<Utc>>)>,
    turn: Option<(bool, DateTime<Utc>)>,
    tools: HashMap<String, (Call, bool)>, // tool use ID => call, and whether it ends as a listener
    /// Projection records can put a result before its tool call.
    results: HashSet<String>,
    commands: HashMap<String, Option<String>>, // task ID => tool use ID, if known
    agents: HashSet<String>,
    finished: HashSet<String>,
    agent_count: usize,
    at: Option<DateTime<Utc>>,
}

impl Log {
    pub fn update(&mut self, file: &mut File, owner: &Owner) -> io::Result<()> {
        let epoch = Some((owner.pid, owner.proc_start, owner.born));
        if self.epoch != epoch || file.metadata()?.len() < self.offset {
            *self = Self::default();
            self.epoch = epoch;
        }
        let mut offset = self.offset;
        let result = transcripts::read_appended(file, &mut offset, |record| {
            if let Some(at) = timestamp(&record) && owner.born.is_none_or(|born| at >= born) {
                self.record(&record, at);
            }
        });
        self.offset = offset;
        result
    }

    pub fn observation(&self, owner: &Owner, child: bool, meta: Option<&(Value, DateTime<Utc>)>, now: DateTime<Utc>) -> Observation {
        if !owner.alive() {
            return Observation::new(State::Offline, now);
        }
        if child && let Some((meta, at)) = meta && meta["finished"] == true && self.at.is_none_or(|last| last <= *at) {
            return Observation::closed_child(*at, self.commands.len(), self.agent_count);
        }
        match self.turn.filter(|(_, at)| child || owner.born.is_none_or(|born| *at >= born)) {
            Some((true, at)) => match Call::blocked_on(self.tools.values().map(|(call, _)| *call)) {
                Some(blocked) => Observation::resting(self.at.unwrap_or(at), self.commands.len(), self.agent_count + blocked.agents)
                    .blocks(at, blocked.listener_after),
                None => Observation::new(State::Working, at),
            },
            Some((false, at)) if child => Observation::closed_child(self.at.unwrap_or(at), self.commands.len(), self.agent_count),
            Some((false, at)) => Observation::resting(self.at.unwrap_or(at), self.commands.len(), self.agent_count),
            None if child => Observation::new(State::Offline, now).guess(),
            None => owner.fallback(now),
        }
    }

    pub fn background_counts(&self) -> (usize, usize) {
        (self.commands.len(), self.agent_count)
    }

    fn transition(&mut self, active: bool, at: DateTime<Utc>) {
        if self.turn.is_none_or(|(working, _)| working != active) {
            self.turn = Some((active, at));
        }
        self.at = Some(at);
        if !active {
            self.tools.clear();
            self.results.clear();
        }
    }

    fn record(&mut self, record: &Value, at: DateTime<Utc>) {
        let message = &record["message"];
        let content = &message["content"];
        match record["type"].as_str() {
            Some("queue-operation") => {
                if let Some(id) = record["stoppedTaskId"].as_str() {
                    self.finish(id, at);
                }
                if let Some(text) = record["content"].as_str() {
                    self.notification(text, at);
                }
            }
            Some("attachment") => {
                let attachment = &record["attachment"];
                if attachment["type"] == "task_status" && terminal(attachment["status"].as_str())
                    && let Some(id) = attachment["taskId"].as_str()
                {
                    self.finish(id, at);
                }
                // A notice that arrives during a turn.
                if attachment["type"] == "queued_command" && attachment["commandMode"] == "task-notification"
                    && let Some(text) = attachment["prompt"].as_str()
                {
                    self.notification(text, at);
                }
            }
            Some("system") if record["subtype"] == "turn_duration" => {
                if let Some(count) = record["pendingBackgroundAgentCount"].as_u64() {
                    self.agent_count = count.try_into().unwrap_or(usize::MAX);
                    if count == 0 {
                        self.agents.clear();
                    }
                }
                self.transition(false, at);
            }
            Some("assistant") if !message["isApiErrorMessage"].as_bool().unwrap_or(false) => {
                let mut new_call = false;
                for block in content.as_array().into_iter().flatten().filter(|b| b["type"] == "tool_use") {
                    let Some(id) = block["id"].as_str() else { continue };
                    let command = (block["name"] == "Bash").then(|| block["input"]["command"].as_str()).flatten();
                    let call = match block["name"].as_str() {
                        Some("Agent" | "Task") => Call::Agent,
                        _ => command.map_or(Call::Work, |command| Call::shell(command, at)),
                    };
                    let listener = command.is_some_and(lalia_listener);
                    if listener {
                        self.commands.retain(|_, call| call.as_deref() != Some(id));
                    }
                    if !self.results.contains(id) {
                        self.tools.insert(id.to_owned(), (call, listener));
                        new_call = true;
                    }
                }
                if new_call {
                    self.transition(true, at);
                } else if matches!(message["stop_reason"].as_str(), Some("end_turn" | "stop_sequence" | "max_tokens"))
                    && self.tools.is_empty()
                {
                    self.transition(false, at);
                }
            }
            Some("user") => {
                if let Some(text) = content.as_str() {
                    // The program can put an explanation before its own notice.
                    let notice = (record["origin"]["kind"] == "task-notification").then(|| text.find("<task-notification>")).flatten();
                    let text = &text[notice.unwrap_or(0)..];
                    if self.notification(text, at) || record["isMeta"] == true || record["isVisibleInTranscriptOnly"] == true {
                        return;
                    }
                    if text.starts_with("[Request interrupted by user") {
                        self.transition(false, at);
                    } else if !text.trim().is_empty() && !text.starts_with("<local-command-") {
                        self.transition(true, at);
                    }
                    return;
                }
                let mut results = content.as_array().into_iter().flatten().filter(|b| b["type"] == "tool_result");
                if let Some(block) = results.next() {
                    let listener = self.result(block);
                    if let Some(second) = results.next() {
                        // A structured result belongs to a single call, never to a batch.
                        self.result(second);
                        results.for_each(|result| { self.result(result); });
                    } else {
                        let detail = &record["toolUseResult"];
                        if block["is_error"] != true && matches!(detail["task_type"].as_str(), Some("local_agent" | "local_bash"))
                            && let Some(id) = detail["task_id"].as_str()
                        {
                            self.finish(id, at);
                        }
                        self.background(detail, block["tool_use_id"].as_str(), listener, at);
                    }
                } else if let Some(blocks) = content.as_array() && record["isMeta"] != true {
                    for text in blocks.iter().filter_map(|b| b["text"].as_str()) {
                        if !self.notification(text, at) && !text.starts_with("<local-command-") {
                            self.transition(!text.starts_with("[Request interrupted by user"), at);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn result(&mut self, block: &Value) -> bool {
        let Some(id) = block["tool_use_id"].as_str() else { return false };
        self.results.insert(id.to_owned());
        self.tools.remove(id).is_some_and(|(_, listener)| listener)
    }

    fn background(&mut self, result: &Value, call: Option<&str>, listener: bool, at: DateTime<Utc>) {
        if !listener && let Some(id) = result["backgroundTaskId"].as_str() && !self.finished.contains(id) {
            self.commands.insert(id.to_owned(), call.map(str::to_owned));
            self.at = Some(at);
        }
        if result["isAsync"] == true && result["status"] == "async_launched"
            && let Some(id) = result["agentId"].as_str() && !self.finished.contains(id) && self.agents.insert(id.to_owned())
        {
            self.agent_count += 1;
            self.at = Some(at);
        }
    }

    fn notification(&mut self, text: &str, at: DateTime<Utc>) -> bool {
        let text = text.trim_start();
        let mut text = text.strip_prefix("<system-reminder>").map(str::trim_start).unwrap_or(text);
        let mut found = false;
        while let Some((task, rest)) = text.strip_prefix("<task-notification>").and_then(|text| text.split_once("</task-notification>")) {
            let tag = |open, close| task.split_once(open)?.1.split_once(close).map(|(value, _)| value.trim());
            if terminal(tag("<status>", "</status>")) && let Some(id) = tag("<task-id>", "</task-id>") {
                self.finish(id, at);
            }
            found = true;
            text = rest.trim_start();
        }
        found
    }

    fn finish(&mut self, id: &str, at: DateTime<Utc>) {
        self.finished.insert(id.to_owned());
        let agent = self.agents.remove(id);
        if agent {
            self.agent_count = self.agent_count.saturating_sub(1);
        }
        let command = self.commands.remove(id).is_some();
        if agent || command {
            self.at = Some(at);
        }
    }
}

fn terminal(status: Option<&str>) -> bool {
    matches!(status, Some("completed" | "failed" | "killed" | "stopped" | "cancelled"))
}

/// A word of a shell command, also with quotes or a command substitution in it.
const VALUE: &str = r#"(?:"(?:\$\([^)]*\)|[^"])*"|'[^']*'|\$\([^)]*\)|[^[:space:];&|"'])+"#;

pub(super) fn lalia_listener(command: &str) -> bool {
    static LISTENER: LazyLock<Regex> = LazyLock::new(|| Regex::new(&format!(
        r#"^[[:blank:]]*(?:(?:exec|command|nohup)[[:blank:]]+)*(?:[A-Za-z_][A-Za-z_0-9]*={VALUE}[[:blank:]]+)*(?:[^[:space:];&|]+/)?lalia(?:[[:blank:]]+--[a-z-]+(?:(?:=|[[:blank:]]+){VALUE})?)*[[:blank:]]+(?:wait|listen)(?:[[:blank:]]|$)"#,
    )).expect("listener pattern"));
    let command = command.trim();
    let mut bytes = command.bytes().enumerate().peekable();
    let mut quote = None;
    let mut substitutions = Vec::new();
    let mut start = 0;
    let mut last = "";
    while let Some((index, byte)) = bytes.next() {
        match (quote, byte) {
            (Some(b'\''), b'\'') => quote = None,
            (Some(b'\''), _) => {}
            (_, b'\\') => { bytes.next(); }
            (_, b'$') if bytes.peek().is_some_and(|(_, next)| *next == b'(') => {
                bytes.next();
                substitutions.push(quote.take());
            }
            (Some(open), close) if open == close => quote = None,
            (None, b'\'' | b'"' | b'`') => quote = Some(byte),
            (None, b'(') if !substitutions.is_empty() => substitutions.push(None),
            (None, b')') if !substitutions.is_empty() => quote = substitutions.pop().flatten(),
            (None, b'&') if command.as_bytes().get(index.wrapping_sub(1)).is_some_and(|b| matches!(b, b'<' | b'>'))
                || bytes.peek().is_some_and(|(_, next)| *next == b'>') => {}
            (None, b';' | b'&' | b'|' | b'\n') if substitutions.is_empty() => {
                let part = command[start..index].trim();
                if !part.is_empty() {
                    last = part;
                }
                start = index + 1;
            }
            _ => {}
        }
    }
    let part = command[start..].trim();
    if !part.is_empty() {
        last = part;
    }
    quote.is_none() && substitutions.is_empty() && LISTENER.is_match(last)
}

pub(super) fn parent(meta: &Value) -> Option<Option<String>> {
    match meta["parentAgentId"].as_str() {
        Some(id) if transcripts::known_id(id) => Some(Some(if id.starts_with("agent-") { id.to_owned() } else { format!("agent-{id}") })),
        None if meta["spawnDepth"] == 1 => Some(None),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{Blocked, Call, lalia_listener};
    use chrono::Utc;

    #[test]
    fn a_turn_waits_only_if_no_open_call_does_work() {
        let at = Utc::now();
        let blocked = |calls: &[Call]| Call::blocked_on(calls.iter().copied());
        let listening = Call::shell("cd demo && timeout 60 lalia --as atlas wait | tail -5", at);
        assert_eq!(blocked(&[]), None, "the model writes");
        assert_eq!(blocked(&[Call::Agent, Call::Wait, Call::Agent]), Some(Blocked { agents: 2, listener_after: None }));
        assert_eq!(blocked(&[listening, Call::Agent]), Some(Blocked { agents: 1, listener_after: Some(at) }));
        assert_eq!(blocked(&[Call::Agent, listening, Call::shell("make build", at)]), None);
    }

    #[test]
    fn counts_only_the_last_simple_command_when_excluding_a_listener() {
        assert!(lalia_listener(r#"lalia --as atlas ticket comment 42 'ready; still here'; lalia --as atlas wait --read "$(ids; more)" 2>&1"#));
        assert!(lalia_listener(r#"lalia --as "$(cat "$HOME/my login")" wait"#));
        assert!(lalia_listener("command lalia --login-stdin wait --timeout 60 < login"));
        assert!(!lalia_listener("lalia --login-stdin message send demo wait"));
        assert!(lalia_listener("prepare &&\n lalia --as atlas listen;"));
        assert!(!lalia_listener("lalia wait; do-work"));
        assert!(!lalia_listener(r#"printf "ready; lalia wait""#));
        assert!(!lalia_listener(r#"lalia wait ';' && printf '%s' 'done'"#));
    }
}
