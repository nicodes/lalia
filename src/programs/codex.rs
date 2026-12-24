//! Codex writes a log for each thread and holds a lock while a process has the thread open.
//! A subagent is a thread of its own.

mod log;
pub(super) mod wake;

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use chrono::{DateTime, TimeDelta, Utc};
use serde_json::Value;

use super::jsonl::{self, Lines, timestamp};
use super::shell::{Call, lalia_listener};
use super::{Counted, Creator, Here, Log, Program, Seen, Session, Tokens, Watch, known_id};
use crate::files::open_at_read;
use crate::store::presence::{Observation, State};

const MARK: &str = "CODEX_THREAD_ID";

pub(super) struct Codex {
    folder: PathBuf,
}

impl Codex {
    pub fn new(home: &Path) -> Self {
        let folder = std::env::var_os("CODEX_HOME").map(PathBuf::from).filter(|path| path.is_absolute());
        Self { folder: folder.unwrap_or_else(|| home.join(".codex")) }
    }
}

impl Program for Codex {
    fn key(&self) -> &'static str { "codex" }

    fn name(&self) -> &'static str { "Codex" }

    fn mark(&self) -> &'static str { MARK }

    /// The process that has the thread open. A variable alone is not enough: a client can give
    /// its own variables to a shell of another program.
    fn process(&self, _: &[u32]) -> Option<u32> {
        let id = std::env::var(MARK).ok().filter(|id| thread_id(id))?;
        match owner(&self.folder, &id, Locks::read().as_ref()) {
            Owner::Process(pid) => Some(pid),
            Owner::None | Owner::Unknown => None,
        }
    }

    fn here(&self) -> Option<Here> {
        std::env::var(MARK).ok().filter(|id| thread_id(id)).map(Here::Session)
    }

    fn confirm(&self, session: &str) -> bool {
        find(&self.folder, session).is_some()
    }

    /// With the ID itself and not its variable, because Codex applies its rules only to a
    /// command that it can read without a shell.
    fn wake(&self) -> Option<String> {
        let id = std::env::var(MARK).ok().filter(|id| thread_id(id))?;
        Some(format!("codex queue --thread {id} --message \"Read your Lalia inbox\""))
    }

    fn origins(&self, session: &Session) -> Vec<String> {
        let mut found: Vec<String> = Vec::new();
        let mut next = Some(session.id.clone());
        while let Some(id) = next.take().filter(|_| found.len() < 16) {
            next = find(&self.folder, &id).and_then(|(first, _)| first["payload"]["forked_from_id"].as_str().filter(|id| thread_id(id)).map(str::to_owned))
                .filter(|id| *id != session.id && !found.contains(id));
            found.extend(next.clone());
        }
        found
    }

    fn watch(&self) -> Box<dyn Watch> {
        Box::new(Watcher { folder: self.folder.clone(), threads: HashMap::new() })
    }

    fn count(&self, session: &Session, counted: &mut Counted) -> bool {
        let Some((_, mut file)) = find(&self.folder, &session.id) else { return false };
        if file.metadata().is_ok_and(|meta| meta.len() < counted.position) {
            counted.position = 0;
        }
        jsonl::read_appended(&mut file, &mut counted.position, |line| {
            let record = &line["payload"];
            // The history of the creator in this log has the ID of its own thread.
            if line["type"] != "token_usage_record" || record["thread_id"] != session.id.as_str() {
                return;
            }
            if let Some(id) = record["response_id"].as_str() && let Some(at) = timestamp(&line) {
                let usage = |name: &str| record["usage"][name].as_i64().unwrap_or(0).max(0);
                let cached = usage("cached_input_tokens");
                let tokens = Tokens { input: (usage("input_tokens") - cached).max(0), output: usage("output_tokens"), cached };
                counted.has_numbers = true;
                counted.answers.insert(id.to_owned(), (at, tokens));
            }
        }).is_ok()
    }

    fn open(&self, session: &Session) -> Result<Box<dyn Log>, String> {
        let (first, mut file) = find(&self.folder, &session.id)
            .ok_or("The log of this session is not in the folder of Codex any more, or Codex compressed it.")?;
        let start = own_start(&first, &mut file).ok_or("Lalia cannot see where this session starts in its log, because Codex copied another one into it.")?;
        Ok(Box::new(Lines { file, start, entries: log::entries }))
    }
}

/// A UUID, version 7: its first 48 bits are the time of its creation.
fn thread_id(id: &str) -> bool {
    id.len() == 36 && known_id(id) && created(id).is_some()
}

fn created(id: &str) -> Option<DateTime<Utc>> {
    let millis = i64::from_str_radix(&format!("{}{}", id.get(..8)?, id.get(9..13)?), 16).ok()?;
    DateTime::from_timestamp_millis(millis)
}

fn open_under(folder: &Path, parts: &[&str], is_directory: bool) -> io::Result<File> {
    let mut at = File::open(folder)?;
    for (index, part) in parts.iter().enumerate() {
        at = open_at_read(&at, part.as_ref(), is_directory || index + 1 < parts.len())?;
    }
    Ok(at)
}

/// The log of a thread and its first record. The folder has the local date of the creation,
/// and an archived log is in a folder without dates.
fn find(folder: &Path, id: &str) -> Option<(Value, File)> {
    if !thread_id(id) {
        return None;
    }
    let ending = format!("-{id}.jsonl");
    let days = [0, -1, 1].into_iter().filter_map(|day| created(id)?.checked_add_signed(TimeDelta::days(day)))
        .map(|at| at.format("sessions/%Y/%m/%d").to_string());
    days.chain(["archived_sessions".to_owned()]).find_map(|place| {
        let name = fs::read_dir(folder.join(&place)).ok()?.flatten().filter_map(|entry| entry.file_name().into_string().ok())
            .find(|name| name.starts_with("rollout-") && name.ends_with(&ending))?;
        let mut file = open_under(folder, &place.split('/').chain([name.as_str()]).collect::<Vec<_>>(), false).ok()?;
        if !file.metadata().is_ok_and(|meta| meta.is_file() && meta.nlink() == 1) {
            return None;
        }
        let first = jsonl::first(&mut file)?;
        (first["type"] == "session_meta" && first["payload"]["id"] == id).then_some((first, file))
    })
}

/// Where the own part of a log starts. Codex can write the history of the creator before the
/// first turn of a subagent, and gives these copies the time of the copy.
fn own_start(first: &Value, file: &mut File) -> Option<u64> {
    let payload = &first["payload"];
    if let Some(start) = payload["subagent_history_start_ordinal"].as_u64() {
        return jsonl::place(file, |record| record["ordinal"].as_u64().is_some_and(|ordinal| ordinal >= start));
    }
    let id = &payload["id"];
    if jsonl::place(file, |record| record["type"] == "session_meta" && record["payload"]["id"] != *id).is_none() {
        return Some(0);
    }
    jsonl::place(file, |record| record["payload"]["type"] == "thread_settings_applied" && record["payload"]["thread_id"] == *id)
}

struct Watcher {
    folder: PathBuf,
    threads: HashMap<String, Thread>,
}

struct Thread {
    file: File,
    creator: Option<Creator>,
    offset: u64,
    replay: Replay,
}

impl Watcher {
    /// Read what is new in the log of a thread.
    fn update(&mut self, id: &str) -> Option<&Thread> {
        // A file that is gone or in another place has no links left.
        if self.threads.get(id).is_some_and(|thread| !thread.file.metadata().is_ok_and(|meta| meta.nlink() == 1 && meta.len() >= thread.offset)) {
            self.threads.remove(id);
        }
        if !self.threads.contains_key(id) {
            let (first, mut file) = find(&self.folder, id)?;
            let offset = own_start(&first, &mut file)?;
            let meta = &first["payload"];
            let parent = meta["parent_thread_id"].as_str()
                .or_else(|| meta["source"]["subagent"]["thread_spawn"]["parent_thread_id"].as_str())
                .filter(|parent| *parent != id && thread_id(parent));
            let creator = parent.zip(timestamp(&first))
                .map(|(parent, at)| Creator { session: parent.to_owned(), at });
            self.threads.insert(id.to_owned(), Thread { file, creator, offset, replay: Replay::default() });
        }
        let Thread { file, offset, replay, .. } = self.threads.get_mut(id)?;
        if jsonl::read_appended(file, offset, |record| replay.record(&record)).is_err() {
            self.threads.remove(id);
        }
        self.threads.get(id)
    }
}

impl Watch for Watcher {
    fn look(&mut self, sessions: &[&Session], now: DateTime<Utc>) -> Vec<Seen> {
        let locks = (!sessions.is_empty()).then(Locks::read).flatten();
        let mut used = HashSet::new();
        let seen = sessions.iter().map(|session| {
            let id = session.id.as_str();
            used.insert(id.to_owned());
            let Some(contacts) = self.update(id).map(|thread| thread.replay.contacts.iter().cloned().collect::<Vec<_>>()) else { return Seen::default() };
            used.extend(contacts.iter().cloned());
            let owner = owner(&self.folder, id, locks.as_ref());
            // The children live in the process of their parent.
            let alive = !matches!(owner, Owner::None);
            // An interaction can also name a parent or peer. The other log identifies its creator.
            let agents = contacts.into_iter().filter(|contact| alive && self.update(contact).is_some_and(|thread| {
                thread.replay.works() && thread.creator.as_ref().is_some_and(|creator| creator.session == id)
            })).collect::<Vec<_>>();
            let commands = if let Owner::Process(pid) = owner { commands(pid, id, now) } else { vec![] };
            let thread = &self.threads[id];
            let state = thread.replay.observation(&owner, thread.creator.is_some(), &commands, agents.len(), now);
            let creator = thread.creator.as_ref().map(|creator| Creator { session: creator.session.clone(), at: creator.at });
            Seen { state: Some(state), agents, creator, model: thread.replay.model.clone() }
        }).collect();
        self.threads.retain(|id, _| used.contains(id));
        seen
    }
}

/// Which process has a thread open.
#[derive(Debug, PartialEq, Eq)]
enum Owner {
    Process(u32),
    None,
    /// This system or this version of Codex does not show it.
    Unknown,
}

/// The process of each exclusive file lock, by the inode. A try to take the lock would show
/// the same, but could stop Codex from taking it in that moment.
struct Locks(HashMap<u64, u32>);

impl Locks {
    fn read() -> Option<Self> {
        fs::read_to_string("/proc/locks").ok().map(|text| Self::parse(&text))
    }

    fn parse(text: &str) -> Self {
        Self(text.lines().filter_map(|line| {
            let fields = line.split_whitespace().collect::<Vec<_>>();
            let [_, "FLOCK", _, "WRITE", pid, place, ..] = fields[..] else { return None };
            Some((place.rsplit(':').next()?.parse().ok()?, pid.parse().ok()?))
        }).collect())
    }
}

fn owner(folder: &Path, id: &str, locks: Option<&Locks>) -> Owner {
    const FOLDER: &str = "thread-writer-locks";
    let Some(locks) = locks.filter(|_| folder.join(FOLDER).is_dir()) else { return Owner::Unknown };
    open_under(folder, &[FOLDER, &format!("{id}.lock")], false).ok().and_then(|file| file.metadata().ok())
        .and_then(|meta| locks.0.get(&meta.ino())).map_or(Owner::None, |pid| Owner::Process(*pid))
}

/// The shell commands of a thread that run now, and when each started. The log names a
/// command only when it ends, but each one is a child of Codex with the ID of its thread.
fn commands(pid: u32, id: &str, now: DateTime<Utc>) -> Vec<(String, DateTime<Utc>)> {
    let mark = format!("{MARK}={id}");
    let children = fs::read_dir(format!("/proc/{pid}/task")).into_iter().flatten().flatten()
        .filter_map(|task| fs::read_to_string(task.path().join("children")).ok()).collect::<Vec<_>>();
    children.iter().flat_map(|children| children.split_whitespace()).filter_map(|child| {
        let read = |name: &str| fs::read(format!("/proc/{child}/{name}")).ok();
        if !read("environ")?.split(|byte| *byte == 0).any(|entry| entry == mark.as_bytes()) {
            return None;
        }
        let arguments = String::from_utf8_lossy(&read("cmdline")?).trim_end_matches('\0').split('\0').map(str::to_owned).collect::<Vec<_>>();
        Some((script(&arguments), super::started(child.parse().ok()?, now)?))
    }).collect()
}

/// What a shell runs, from the arguments of its process or of a sandbox around it.
fn script(arguments: &[String]) -> String {
    arguments.iter().position(|argument| matches!(argument.as_str(), "-c" | "-lc")).and_then(|index| arguments.get(index + 1))
        .cloned().unwrap_or_else(|| arguments.join(" "))
}

/// Whether a command only listens, also if it wakes its own session after that.
fn listens(command: &str) -> bool {
    let wake = command.rfind("codex queue ").unwrap_or(command.len());
    lalia_listener(command) || lalia_listener(command[..wake].trim_end().trim_end_matches([';', '&', '|']))
}

/// What an open call can do to its turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Open {
    Work,
    /// It runs a command, or waits for one.
    Shell,
    /// It waits for a message of a subagent.
    Agents,
}

impl Open {
    fn new(name: &str, input: &str) -> Self {
        match name {
            "exec_command" | "write_stdin" | "shell_command" | "shell" => Self::Shell,
            "wait_agent" => Self::Agents,
            // A script that calls other tools, and the call that waits for a long one.
            "exec" if !["exec_command", "write_stdin"].iter().any(|tool| input.contains(tool)) => Self::Work,
            "exec" | "wait" => Self::Shell,
            _ => Self::Work,
        }
    }
}

/// What the log says about the thread.
#[derive(Default)]
struct Replay {
    turn: Option<(bool, DateTime<Utc>)>,
    calls: HashMap<String, Open>,
    contacts: HashSet<String>,
    at: Option<DateTime<Utc>>,
    model: Option<String>,
}

impl Replay {
    fn works(&self) -> bool {
        self.turn.is_some_and(|(open, _)| open)
    }

    fn record(&mut self, record: &Value) {
        let Some(at) = timestamp(record) else { return };
        let payload = &record["payload"];
        let text = |field: &str| payload[field].as_str().unwrap_or_default();
        match (record["type"].as_str().unwrap_or_default(), text("type")) {
            ("turn_context", _) => {
                if let Some(model) = payload["model"].as_str() {
                    self.model = Some(model.to_owned());
                }
                return;
            }
            ("event_msg", "task_started") => {
                self.turn = Some((true, at));
                self.calls.clear();
            }
            ("event_msg", "task_complete" | "turn_aborted") => {
                self.turn = Some((false, at));
                self.calls.clear();
            }
            ("event_msg", "item_completed") => {
                let item = &payload["item"];
                let contacts = match item["type"].as_str() {
                    Some("SubAgentActivity") if item["kind"] != "completed" => std::slice::from_ref(&item["agent_thread_id"]),
                    Some("CollabAgentToolCall") => item["receiver_thread_ids"].as_array().map_or(&[][..], Vec::as_slice),
                    _ => &[],
                };
                self.contacts.extend(contacts.iter().filter_map(Value::as_str).filter(|id| thread_id(id)).map(str::to_owned));
                return;
            }
            ("response_item", "function_call") => { self.calls.insert(text("call_id").to_owned(), Open::new(text("name"), text("arguments"))); }
            ("response_item", "custom_tool_call") => { self.calls.insert(text("call_id").to_owned(), Open::new(text("name"), text("input"))); }
            ("response_item", "function_call_output" | "custom_tool_call_output") => { self.calls.remove(text("call_id")); }
            _ => return,
        }
        self.at = Some(at);
    }

    fn observation(&self, owner: &Owner, child: bool, commands: &[(String, DateTime<Utc>)], agents: usize, now: DateTime<Utc>) -> Observation {
        let last = self.at.unwrap_or(now);
        if *owner == Owner::None {
            return Observation::new(State::Offline, last);
        }
        let background = commands.iter().filter(|(command, _)| !listens(command)).count();
        let mut observation = match self.turn {
            Some((true, at)) => match self.blocked(commands) {
                Some(listener_after) => Observation::resting(last, background, agents).blocks(at, listener_after),
                None => Observation::new(State::Working, at).with_background(background, agents),
            },
            _ => Observation::resting(last, background, agents),
        };
        if *owner == Owner::Unknown {
            observation = observation.guess();
        }
        // A subagent stays open after its work for as long as its parent.
        if (*owner == Owner::Unknown || child && !self.works()) && background == 0 && agents == 0 {
            observation.inactive_after = Some(last + TimeDelta::minutes(30));
        }
        observation
    }

    /// Whether an open turn only waits, and for a listener that started after which time.
    fn blocked(&self, commands: &[(String, DateTime<Utc>)]) -> Option<Option<DateTime<Utc>>> {
        let calls = self.calls.values().flat_map(|call| match call {
            Open::Work => vec![Call::Work],
            Open::Agents => vec![Call::Wait],
            Open::Shell if commands.is_empty() => vec![Call::Work],
            Open::Shell => commands.iter().map(|(command, at)| Call::shell(command, *at)).collect(),
        });
        Call::blocked_on(calls).map(|blocked| blocked.listener_after)
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use serde_json::json;

    use super::*;
    use crate::store::secret;

    const MAIN: &str = "01a2a1fb-5994-7ba0-b052-572dfc49a9b1";
    const CHILD: &str = "01a2a1fb-5a27-7412-ada1-08b7362f2241";

    fn at(second: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_798_013_934 + second, 0).unwrap()
    }

    fn line(second: i64, kind: &str, payload: Value) -> Value {
        json!({ "timestamp": at(second).to_rfc3339(), "type": kind, "payload": payload })
    }

    fn event(second: i64, kind: &str) -> Value {
        line(second, "event_msg", json!({ "type": kind }))
    }

    fn call(second: i64, name: &str, input: &str) -> Value {
        line(second, "response_item", json!({ "type": "function_call", "call_id": name, "name": name, "arguments": input }))
    }

    struct Home(PathBuf);

    impl Home {
        fn new() -> Self {
            Self(std::env::temp_dir().join(format!("lalia-codex-{}", secret())))
        }

        fn write(&self, place: &str, id: &str, lines: &[Value]) -> PathBuf {
            fs::create_dir_all(self.0.join(place)).unwrap();
            let path = self.0.join(place).join(format!("rollout-2026-12-23T01-18-54-{id}.jsonl"));
            fs::write(&path, lines.iter().map(|line| format!("{line}\n")).collect::<String>()).unwrap();
            path
        }
    }

    impl Drop for Home {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_thread_is_found_by_the_day_of_its_id() {
        let home = Home::new();
        let meta = |id: &str| [line(0, "session_meta", json!({ "id": id }))];
        for place in ["sessions/2026/12/22", "sessions/2026/12/23", "sessions/2026/12/24", "archived_sessions"] {
            let path = home.write(place, MAIN, &meta(MAIN));
            assert!(find(&home.0, MAIN).is_some(), "{place}");
            fs::remove_file(path).unwrap();
        }
        home.write("sessions/2026/12/20", MAIN, &meta(MAIN));
        home.write("sessions/2026/12/23", CHILD, &meta(MAIN));
        assert!(find(&home.0, MAIN).is_none(), "another day");
        assert!(find(&home.0, CHILD).is_none(), "the log of another thread");
        assert!(find(&home.0, "../../secret").is_none());
    }

    #[test]
    fn a_subagent_starts_after_the_history_of_its_creator() {
        let home = Home::new();
        let numbered = |lines: Vec<Value>| lines.into_iter().enumerate().map(|(ordinal, mut line)| { line["ordinal"] = ordinal.into(); line }).collect::<Vec<_>>();
        let prompt = |second, text: &str| line(second, "event_msg", json!({ "type": "item_completed", "item": { "type": "UserMessage", "content": [{ "type": "text", "text": text }] } }));
        let copied = |start: Option<u64>| numbered(vec![
            line(0, "session_meta", json!({ "id": CHILD, "parent_thread_id": MAIN, "forked_from_id": MAIN, "subagent_history_start_ordinal": start })),
            line(0, "session_meta", json!({ "id": MAIN })), event(0, "task_started"), prompt(0, "the task of the creator"),
            line(1, "event_msg", json!({ "type": "thread_settings_applied", "thread_id": CHILD })), prompt(1, "the task of the subagent"),
        ]);
        let codex = Codex { folder: home.0.clone() };
        let session = Session { id: CHILD.into(), file: None };
        for start in [Some(4), None] {
            home.write("sessions/2026/12/23", CHILD, &copied(start));
            let mut log = codex.open(&session).unwrap();
            for direction in [super::super::Direction::Newer, super::super::Direction::Older] {
                let mut texts = Vec::new();
                let walked = log.walk(None, direction, &mut |entry| { texts.push(entry.text); std::ops::ControlFlow::Continue(()) }).unwrap();
                assert_eq!((texts, walked.end), (vec!["the task of the subagent".to_owned()], true));
            }
            assert!(log.entry("0:0").is_err(), "a copied record is not an entry of this log");
            let seen = codex.watch().look(&[&session], at(2)).remove(0);
            assert_eq!(seen.creator.unwrap().session, MAIN);
            assert_ne!(seen.state.unwrap().shown(at(2), None).0, State::Working, "the open turn is of the creator");
            assert_eq!(codex.origins(&session), [MAIN]);
        }
        let mut unknown = copied(None);
        unknown.remove(4);
        home.write("sessions/2026/12/23", CHILD, &unknown);
        assert!(codex.open(&session).is_err());
    }

    #[test]
    fn a_watcher_reads_only_what_is_new() {
        let home = Home::new();
        let path = home.write("sessions/2026/12/23", MAIN, &[line(0, "session_meta", json!({ "id": MAIN })), event(0, "task_started"),
            line(0, "turn_context", json!({ "model": "gpt-demo" })),
            line(1, "event_msg", json!({ "type": "item_completed", "item": { "type": "CollabAgentToolCall", "receiver_thread_ids": [CHILD] } }))]);
        home.write("sessions/2026/12/23", CHILD, &[line(1, "session_meta", json!({
            "id": CHILD, "source": { "subagent": { "thread_spawn": { "parent_thread_id": MAIN } } }
        })), event(1, "task_started")]);
        let mut watcher = Codex { folder: home.0.clone() }.watch();
        let session = Session { id: MAIN.into(), file: None };
        let seen = watcher.look(&[&session], at(2)).remove(0);
        assert_eq!((seen.state.unwrap().shown(at(2), None).0, seen.model.as_deref(), seen.agents), (State::Working, Some("gpt-demo"), vec![CHILD.to_owned()]));
        let mut file = File::options().append(true).open(path).unwrap();
        writeln!(file, "{}", event(5, "task_complete")).unwrap();
        assert_ne!(watcher.look(&[&session], at(6)).remove(0).state.unwrap().shown(at(6), None).0, State::Working);
    }

    #[test]
    fn handoffs_to_a_parent_or_peer_do_not_add_subagents() {
        const LEAD: &str = "01a2a1fb-5900-7ba0-b052-572dfc49a9b1";
        const PEER: &str = "01a2a1fb-5a28-7412-ada1-08b7362f2241";
        let home = Home::new();
        let day = "sessions/2026/12/23";
        let activity = |second, kind: &str, target: &str| line(second, "event_msg", json!({
            "type": "item_completed", "item": { "type": "SubAgentActivity", "kind": kind, "agent_thread_id": target }
        }));
        let manager = home.write(day, MAIN, &[line(0, "session_meta", json!({ "id": MAIN, "parent_thread_id": LEAD })),
            event(0, "task_started"), activity(1, "spawned", CHILD), call(1, "wait_agent", "{}")]);
        let worker = home.write(day, CHILD, &[line(1, "session_meta", json!({ "id": CHILD, "parent_thread_id": MAIN })),
            event(1, "task_started"), event(2, "task_complete")]);
        home.write(day, PEER, &[line(1, "session_meta", json!({ "id": PEER, "parent_thread_id": LEAD })), event(1, "task_started")]);

        let mut watcher = Codex { folder: home.0.clone() }.watch();
        let [main, child] = [MAIN, CHILD].map(|id| Session { id: id.into(), file: None });
        let mut check = |session: &Session, second, state, waits, agents: &[&str]| {
            let now = at(second);
            let seen = watcher.look(&[session], now).remove(0);
            let shown = seen.state.unwrap().shown(now, None);
            assert_eq!((shown.0, shown.1.as_deref()), (state, waits));
            assert_eq!(seen.agents, agents);
        };
        check(&child, 3, State::Idle, None, &[]);

        let mut worker = File::options().append(true).open(worker).unwrap();
        writeln!(worker, "{}", event(4, "task_started")).unwrap();
        check(&main, 5, State::Waiting, Some("1 subagent"), &[CHILD]);

        writeln!(worker, "{}", activity(6, "interacted", MAIN)).unwrap();
        writeln!(worker, "{}", event(7, "task_complete")).unwrap();
        check(&child, 8, State::Idle, None, &[]);

        let peer_handoff = line(9, "event_msg", json!({ "type": "item_completed", "item": {
            "type": "CollabAgentToolCall", "tool": "sendInput", "receiver_thread_ids": [PEER]
        }}));
        let mut manager = File::options().append(true).open(manager).unwrap();
        writeln!(manager, "{peer_handoff}").unwrap();
        writeln!(manager, "{}", event(10, "task_complete")).unwrap();
        check(&main, 11, State::Idle, None, &[]);
    }

    #[test]
    fn each_answer_of_the_thread_has_its_tokens() {
        let home = Home::new();
        let usage = |thread: &str, id: &str, output: i64| line(1, "token_usage_record", json!({ "thread_id": thread, "response_id": id,
            "usage": { "input_tokens": 1100, "cached_input_tokens": 1000, "cache_write_input_tokens": 50, "output_tokens": output, "reasoning_output_tokens": 2 } }));
        let path = home.write("sessions/2026/12/23", CHILD, &[line(0, "session_meta", json!({ "id": CHILD })), usage(MAIN, "copied", 900), usage(CHILD, "one", 5)]);
        let codex = Codex { folder: home.0.clone() };
        let (session, mut counted) = (Session { id: CHILD.into(), file: None }, Counted::default());
        let mut count = || {
            assert!(codex.count(&session, &mut counted));
            let mut sum = Tokens::default();
            counted.answers.values().for_each(|(_, tokens)| sum += *tokens);
            sum
        };
        assert_eq!(count(), Tokens { input: 100, output: 5, cached: 1000 });
        writeln!(File::options().append(true).open(path).unwrap(), "{}", usage(CHILD, "two", 7)).unwrap();
        assert_eq!(count(), Tokens { input: 200, output: 12, cached: 2000 });
    }

    #[test]
    fn states_follow_the_turn_the_process_and_its_commands() {
        let wait = "lalia wait; codex queue --thread \"$CODEX_THREAD_ID\" --message \"Read your Lalia inbox\"";
        let replay = |lines: &[Value]| { let mut replay = Replay::default(); lines.iter().for_each(|line| replay.record(line)); replay };
        let open = replay(&[event(0, "task_started"), call(1, "exec_command", "{}")]);
        let done = replay(&[event(0, "task_started"), event(3, "task_complete")]);
        let (own, now) = (Owner::Process(7), at(9));
        // Each case: the thread, its owner, the commands with their start, the subagents, since when it listens, the answer.
        let wait = [(wait, 2)];
        let make = [("make", 2)];
        let agents = replay(&[event(0, "task_started"), call(1, "wait_agent", "{}")]);
        let script = replay(&[event(0, "task_started"), line(1, "response_item", json!({ "type": "custom_tool_call", "call_id": "a", "name": "exec",
            "input": "await tools.exec_command({cmd: 'lalia wait'})" }))]);
        type Case<'a> = (&'a str, &'a Replay, &'a Owner, &'a [(&'a str, i64)], usize, Option<i64>, (State, Option<&'a str>));
        let cases: [Case<'_>; 11] = [
            ("a command", &open, &own, &make, 0, None, (State::Working, None)),
            ("a command that Lalia cannot see", &open, &own, &[], 0, None, (State::Working, None)),
            ("a listener that did not connect yet", &open, &own, &wait, 0, None, (State::Working, None)),
            ("an agent that only listens", &open, &own, &wait, 0, Some(3), (State::Idle, None)),
            ("the same in a script", &script, &own, &wait, 0, Some(3), (State::Idle, None)),
            ("a listener and a command", &open, &own, &[wait[0], make[0]], 0, Some(3), (State::Working, None)),
            ("a turn that waits for a subagent", &agents, &own, &[], 1, None, (State::Waiting, Some("1 subagent"))),
            ("no process", &open, &Owner::None, &make, 1, None, (State::Offline, None)),
            ("after the turn", &done, &own, &[], 0, None, (State::Idle, None)),
            ("a listener in the background", &done, &own, &wait, 0, Some(3), (State::Idle, None)),
            ("a command in the background", &done, &own, &make, 0, None, (State::Waiting, Some("1 background command"))),
        ];
        for (case, replay, owner, commands, agents, listening, expected) in cases {
            let commands = commands.iter().map(|(command, second)| ((*command).to_owned(), at(*second))).collect::<Vec<_>>();
            let (state, waiting_for) = replay.observation(owner, false, &commands, agents, now).shown(now, listening.map(at));
            assert_eq!((state, waiting_for.as_deref()), expected, "{case}");
        }
        let later = |owner, child| done.observation(owner, child, &[], 0, now).shown(at(3600), None).0;
        assert_eq!(later(&own, false), State::Idle);
        assert_eq!(later(&own, true), State::Offline, "a subagent has no process of its own");
        assert_eq!(later(&Owner::Unknown, false), State::Offline);
    }

    #[test]
    fn the_kernel_names_the_owner_of_a_lock() {
        let locks = Locks::parse("1: POSIX  ADVISORY  WRITE 5 08:20:11 0 EOF\n2: FLOCK  ADVISORY  WRITE 42 08:20:1234 0 EOF\n2: -> FLOCK  ADVISORY  WRITE 43 08:20:1235 0 EOF\nother");
        assert_eq!(locks.0, HashMap::from([(1234, 42)]));
    }

    #[test]
    fn a_listener_can_wake_its_own_session() {
        let arguments = |text: &[&str]| script(&text.iter().map(|part| (*part).to_owned()).collect::<Vec<_>>());
        assert_eq!(arguments(&["/bin/bash", "-lc", "lalia wait"]), "lalia wait");
        assert_eq!(arguments(&["sleep", "5"]), "sleep 5");
        for command in ["lalia wait", "lalia --login-file /tmp/login wait; codex queue --thread x --message 'Read it'", "lalia wait && codex queue --thread x --message y"] {
            assert!(listens(command), "{command}");
        }
        for command in ["make", "make; codex queue --thread x --message y", "codex queue --thread x --message y"] {
            assert!(!listens(command), "{command}");
        }
    }
}
