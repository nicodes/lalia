//! What Lalia learns about agents from the programs they run in.
//!
//! Each program has one adapter here. Only the adapter knows its program's files,
//! addresses and names. Everything else works with the traits below.

mod claude;
mod codex;
mod jsonl;
mod opencode;
mod shell;

pub(crate) use opencode::registration_hint as opencode_registration_hint;
pub(crate) use opencode::Workers as OpenCodeWorkers;
pub(crate) use codex::wake::Wake as CodexWake;

#[cfg(all(test, target_os = "linux"))]
pub(crate) use claude::proc_start;

use std::collections::HashMap;
use std::ops::ControlFlow;
use std::path::Path;
use std::sync::LazyLock;
use std::time::SystemTime;

use chrono::{DateTime, Utc};
use serde_json::{Value, json};

use crate::error::{Error, Res, invalid};
use crate::store::presence::Observation;

/// One agent in a program. Only the adapter can read these texts.
#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub(crate) struct Session {
    /// Two links to the same session have the same ID, and a child names its creator with it.
    pub id: String,
    /// Which file held the log, so that another file in its place is not trusted.
    pub file: Option<String>,
}

/// How a shell command finds the session that runs it.
pub(crate) enum Here {
    /// The environment names exactly this session.
    Session(String),
    /// The environment names the program only. A code in the command's output finds the session.
    Code,
}

/// A link code in the result of a command.
pub(crate) struct Found {
    pub session: Session,
    pub code: String,
    pub at: DateTime<Utc>,
    /// A tool of the program itself printed it, and not another program that it mirrors.
    pub own_tool: bool,
}

/// What a program says about a session now. Each part can be unknown.
#[derive(Default)]
pub(crate) struct Seen {
    pub state: Option<Observation>,
    /// The sessions of its subagents that still have an open turn, as far as it knows them.
    pub agents: Vec<String>,
    pub creator: Option<Creator>,
    pub model: Option<String>,
}

pub(crate) struct Creator {
    /// The ID of a session in the same program.
    pub session: String,
    /// When the child started.
    pub at: DateTime<Utc>,
}

pub(crate) trait Program: Send + Sync {
    /// Saved with each link, so it never changes.
    fn key(&self) -> &'static str;
    /// The name that people see.
    fn name(&self) -> &'static str;
    /// The variable that each shell of the program has.
    fn mark(&self) -> &'static str;
    /// The process that set the variable, if that is certain. `ancestors` are above this process.
    fn process(&self, ancestors: &[u32]) -> Option<u32>;
    /// How this process finds its session, if it runs in a shell of the program.
    fn here(&self) -> Option<Here>;
    /// What a background command must run at its end to start a new turn, if the end alone
    /// does not do that.
    fn wake(&self) -> Option<String> {
        None
    }
    /// Whether this is the ID of a session that exists on this computer.
    fn confirm(&self, session: &str) -> bool;
    /// Find link codes printed since a time. False means that not everything could be read.
    fn find_codes(&self, _since: SystemTime, _first: DateTime<Utc>, _found: &mut dyn FnMut(Found)) -> bool {
        true
    }
    /// A short session ID to show, and the ID of the subagent if the program separates them.
    fn label(&self, session: &str) -> (String, Option<String>) {
        (session.to_owned(), None)
    }
    /// The sessions from which a program copied the start of this one, the nearest first.
    fn origins(&self, _session: &Session) -> Vec<String> {
        vec![]
    }
    /// The source and creation time of an explicitly identified fork, for token attribution.
    fn fork_origin(&self, _session: &Session) -> Option<(Session, DateTime<Utc>)> {
        None
    }
    /// Look at sessions again and again. It keeps what it read between two looks.
    fn watch(&self) -> Box<dyn Watch>;
    /// Add the answers since the last look at a session. False means that Lalia cannot read it now.
    fn count(&self, _session: &Session, _counted: &mut Counted) -> bool {
        false
    }
    /// The log of a session, or one line that says why it is not available.
    fn open(&self, session: &Session) -> Result<Box<dyn Log>, String>;
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(crate) struct Tokens {
    /// Input that is new to the model, also if the program saves it in the cache.
    pub input: i64,
    pub output: i64,
    /// Input that the model read again from the cache.
    pub cached: i64,
}

impl Tokens {
    pub fn total(&self) -> i64 {
        self.input + self.output
    }

    pub fn json(&self) -> Value {
        json!({ "total": self.total(), "input": self.input, "output": self.output, "cached": self.cached })
    }
}

impl std::ops::AddAssign for Tokens {
    fn add_assign(&mut self, other: Self) {
        self.input += other.input;
        self.output += other.output;
        self.cached += other.cached;
    }
}

/// The answers of the model in one session, without those of its subagents and without copies
/// of the answers of a session that this one started from.
#[derive(Default)]
pub(crate) struct Counted {
    /// Where the next look starts in a file.
    pub position: u64,
    /// The message after which the next look starts, if the program has messages.
    pub after: Option<String>,
    /// When the newest prompt or tool result came.
    pub asked: Option<DateTime<Utc>>,
    /// Whether the session has numbers. The copy of a session of another program has none.
    pub has_numbers: bool,
    /// When each answer began, and its tokens. A copy of an answer has the same ID.
    pub answers: HashMap<String, (DateTime<Utc>, Tokens)>,
}

pub(crate) trait Watch: Send {
    /// Answer for each session in the same order.
    fn look(&mut self, sessions: &[&Session], now: DateTime<Utc>) -> Vec<Seen>;
}

/// The adapters. If two of them know the same session, the first one is preferred, so
/// a program comes before one that only mirrors its sessions.
pub(crate) fn all(home: &Path) -> Vec<Box<dyn Program>> {
    all_with_workers(home, OpenCodeWorkers::default())
}

pub(crate) fn all_with_workers(home: &Path, workers: OpenCodeWorkers) -> Vec<Box<dyn Program>> {
    vec![Box::new(opencode::OpenCode::new(home, workers)), Box::new(codex::Codex::new(home)), Box::new(claude::Claude::new(home))]
}

/// A program's display name from its stored key. No session or log is needed.
pub(crate) fn name(key: &str) -> Option<&'static str> {
    static NAMES: LazyLock<HashMap<&'static str, &'static str>> = LazyLock::new(||
        all(Path::new("")).into_iter().map(|program| (program.key(), program.name())).collect());
    NAMES.get(key).copied()
}

/// What `here` answers if it is not certain which program runs this process.
pub(crate) const UNKNOWN: &str = "unknown";

/// The variables of programs without an adapter, as their documentation gives them. They
/// only prevent a link to the session of a program that started one of these.
const OTHER_MARKS: [&str; 2] = ["GROK_SESSION_ID", "COPILOT_AGENT_SESSION_ID"];

/// The program whose shell runs this process. An agent can start a different program, which
/// then inherits the variables of the first one, so one variable alone proves nothing if
/// there are several.
pub(crate) fn here(home: Option<&Path>) -> Option<(&'static str, Here)> {
    let programs = all(home.unwrap_or(Path::new("")));
    let set = |mark: &str| std::env::var_os(mark).is_some();
    let programs = programs.iter().filter(|program| set(program.mark())).collect::<Vec<_>>();
    let others = OTHER_MARKS.into_iter().filter(|mark| set(mark)).collect::<Vec<_>>();
    if let ([program], []) = (&programs[..], &others[..]) {
        return Some((program.key(), program.here()?));
    }
    if programs.is_empty() {
        return None;
    }
    let ancestors = ancestors();
    let marks = programs.iter().map(|program| (program.mark(), program.process(&ancestors)))
        .chain(others.into_iter().map(|mark| (mark, None))).collect::<Vec<_>>();
    let program = nearest(&marks, &ancestors, &inherited).and_then(|index| programs.get(index));
    Some(program.and_then(|program| Some((program.key(), program.here()?))).unwrap_or((UNKNOWN, Here::Code)))
}

/// Whether the program that runs this process has a variable itself. Then the value belongs to
/// the start of the program, and all its sessions and subagents get it.
pub(crate) fn shares(home: Option<&Path>, name: &str) -> bool {
    let ancestors = ancestors();
    all(home.unwrap_or(Path::new(""))).iter().filter(|program| std::env::var_os(program.mark()).is_some())
        .filter_map(|program| program.process(&ancestors)).any(|pid| inherited(pid, name))
}

/// What wakes the session of this process after a background command.
pub(crate) fn wake(home: Option<&Path>) -> Option<String> {
    let (key, _) = here(home)?;
    all(home.unwrap_or(Path::new(""))).iter().find(|program| program.key() == key)?.wake()
}

/// Which of several programs is the innermost, if that is certain. It must be an ancestor of
/// this process. Each other program must have marked it too, or have no part in this process.
fn nearest(marks: &[(&str, Option<u32>)], ancestors: &[u32], inherited: &dyn Fn(u32, &str) -> bool) -> Option<usize> {
    let distance = |pid: Option<u32>| ancestors.iter().position(|ancestor| Some(*ancestor) == pid);
    marks.iter().enumerate().filter_map(|(index, (_, pid))| {
        let near = distance(*pid)?;
        let outside = marks.iter().enumerate().all(|(other, (mark, process))| other == index
            || inherited(pid.expect("an ancestor"), mark) || process.is_some() && distance(*process).is_none());
        outside.then_some((near, index))
    }).min().map(|(_, index)| index)
}

/// The processes above this one, the nearest first. Empty if the system does not show them.
fn ancestors() -> Vec<u32> {
    ancestors_from(std::process::id())
}

fn ancestors_from(mut pid: u32) -> Vec<u32> {
    let mut found = Vec::new();
    while let Some(parent) = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()
        .and_then(|stat| stat.rsplit_once(')')?.1.split_whitespace().nth(1)?.parse().ok())
        .filter(|parent| *parent > 1 && !found.contains(parent))
    {
        found.push(parent);
        pid = parent;
    }
    found
}

/// When a process started. The system counts it from its own start, in hundredths of a second.
#[cfg(target_os = "linux")]
fn started(pid: u32, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    // SAFETY: sysconf only reads a constant of the system.
    let ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) } as f64;
    let uptime: f64 = std::fs::read_to_string("/proc/uptime").ok()?.split_whitespace().next()?.parse().ok()?;
    let age = uptime - claude::proc_start(pid)? as f64 / ticks;
    now.checked_sub_signed(chrono::TimeDelta::milliseconds((age * 1000.0) as i64))
}

#[cfg(not(target_os = "linux"))]
fn started(_: u32, _: DateTime<Utc>) -> Option<DateTime<Utc>> {
    None
}

/// Whether a process started with the value that a variable has here.
fn inherited(pid: u32, name: &str) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Some(value) = std::env::var_os(name) else { return false };
    let expected = [name.as_bytes(), b"=", value.as_bytes()].concat();
    std::fs::read(format!("/proc/{pid}/environ")).is_ok_and(|all| all.split(|byte| *byte == 0).any(|entry| entry == expected))
}

/// One thing in a log, before its secrets are hidden.
pub(crate) struct Entry {
    /// Also a cursor just before the entry.
    pub id: String,
    pub at: Option<DateTime<Utc>>,
    /// `prompt`, `text`, `thinking`, `call` or `result`. A `command` controls the program and
    /// asks nothing of the agent. A `notice` comes from the program: its first line says what
    /// happened, and the rest is detail. A `result` can belong to a command, as to a call.
    pub kind: &'static str,
    pub text: String,
    pub tool: Option<String>,
    pub tool_id: Option<String>,
    pub error: bool,
    /// The program may have shortened the text.
    pub clipped: bool,
    /// The program copied it from another session, so the agent did not write it here.
    pub copied: bool,
    /// Another agent wrote the text. Of a call, it wrote the result.
    pub others: bool,
    /// The command, if the call runs one in a shell.
    pub command: Option<String>,
}

impl Entry {
    pub fn new(at: Option<DateTime<Utc>>, kind: &'static str, text: String) -> Self {
        Self { id: String::new(), at, kind, text, tool: None, tool_id: None, error: false, clipped: false, copied: false, others: false, command: None }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Direction {
    Older,
    Newer,
}

/// Which part of a log was read. Both ends are cursors.
pub(crate) struct Walked {
    pub from: String,
    pub to: String,
    /// Nothing is left in this direction now.
    pub end: bool,
}

pub(crate) trait Log {
    /// Visit entries from a cursor until the visitor stops or enough was read. Without a
    /// cursor, start at the far end of the log.
    fn walk(&mut self, from: Option<&str>, direction: Direction, visit: &mut dyn FnMut(Entry) -> ControlFlow<()>) -> Res<Walked>;
    fn entry(&mut self, id: &str) -> Res<Entry>;
}

pub(crate) fn known_id(text: &str) -> bool {
    !text.is_empty() && text.len() <= 100 && text.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn millis(value: &Value) -> Option<DateTime<Utc>> {
    DateTime::from_timestamp_millis(value.as_i64()?)
}

fn invalid_cursor() -> Error {
    invalid("Invalid log cursor or entry ID. It must come from the same log.")
}

#[cfg(test)]
pub(crate) fn claude_log(file: std::fs::File) -> Box<dyn Log> {
    Box::new(jsonl::Lines { file, start: 0, entries: claude::entries })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_nearest_of_several_programs_runs_this_process() {
        const A: &str = "OPENCODE_SESSION_ID";
        const B: &str = "CLAUDECODE";
        const C: &str = "GROK_SESSION_ID";
        // Each case: the marks with their processes, what a process inherited, the answer.
        type Case<'a> = (&'a str, &'a [(&'a str, Option<u32>)], &'a [(u32, &'a str)], Option<usize>);
        let cases: [Case<'_>; 9] = [
            ("OpenCode (30) started Claude Code (10)", &[(A, Some(30)), (B, Some(10))], &[(10, A)], Some(1)),
            ("Claude Code (30) started OpenCode (10)", &[(A, Some(10)), (B, Some(30))], &[(10, B)], Some(0)),
            ("Claude Code (99) uses an OpenCode service that already ran", &[(A, Some(10)), (B, Some(99))], &[], Some(0)),
            ("Claude Code, OpenCode, Claude Code", &[(A, Some(30)), (B, Some(10))], &[(10, A), (30, B)], Some(1)),
            ("Claude Code started an unknown OpenCode process", &[(A, None), (B, Some(30))], &[], None),
            ("Claude Code started a program without an adapter", &[(B, Some(30)), (C, None)], &[], None),
            ("a program without an adapter started Claude Code", &[(B, Some(10)), (C, None)], &[(10, C)], Some(0)),
            ("Codex (99) gave its variables to an OpenCode service that already ran", &[(A, Some(10)), ("CODEX_THREAD_ID", Some(99))], &[], Some(0)),
            ("the processes are not visible", &[(A, None), (B, Some(99))], &[], None),
        ];
        for (case, marks, inherited, expected) in cases {
            assert_eq!(nearest(marks, &[5, 10, 20, 30], &|pid, mark| inherited.contains(&(pid, mark))), expected, "{case}");
        }
    }
}
