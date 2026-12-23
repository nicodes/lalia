//! What Lalia learns about agents from the programs they run in.
//!
//! Each program has one adapter here. Only the adapter knows its program's files,
//! addresses and names. Everything else works with the traits below.

mod claude;
mod jsonl;
mod opencode;
mod shell;

#[cfg(all(test, target_os = "linux"))]
pub(crate) use claude::proc_start;

use std::ops::ControlFlow;
use std::path::Path;
use std::time::SystemTime;

use chrono::{DateTime, Utc};
use serde_json::Value;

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
    /// Whether this process runs in a shell of the program.
    fn here(&self) -> Option<Here>;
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
    /// Look at sessions again and again. It keeps what it read between two looks.
    fn watch(&self) -> Box<dyn Watch>;
    /// Whether this adapter can read logs at all.
    fn has_logs(&self) -> bool {
        true
    }
    /// The log of a session, or none if it is gone or the program does not answer.
    fn open(&self, session: &Session) -> Option<Box<dyn Log>>;
}

pub(crate) trait Watch: Send {
    /// Answer for each session in the same order.
    fn look(&mut self, sessions: &[&Session], now: DateTime<Utc>) -> Vec<Seen>;
}

/// The adapters. If two of them know the same session, the first one is preferred, so
/// a program comes before one that only mirrors its sessions.
pub(crate) fn all(home: &Path) -> Vec<Box<dyn Program>> {
    vec![Box::new(opencode::OpenCode::new(home)), Box::new(claude::Claude::new(home))]
}

/// The first program whose shell runs this process.
pub(crate) fn here() -> Option<(&'static str, Here)> {
    // Only the environment matters, so no home is necessary.
    all(Path::new("")).iter().find_map(|program| Some((program.key(), program.here()?)))
}

/// One thing in a log, before its secrets are hidden.
pub(crate) struct Entry {
    /// Also a cursor just before the entry.
    pub id: String,
    pub at: Option<DateTime<Utc>>,
    /// `prompt`, `text`, `thinking`, `call` or `result`.
    pub kind: &'static str,
    pub text: String,
    pub tool: Option<String>,
    pub tool_id: Option<String>,
    pub error: bool,
    /// The program may have shortened the text.
    pub clipped: bool,
    /// The command, if the call runs one in a shell.
    pub command: Option<String>,
}

impl Entry {
    pub fn new(at: Option<DateTime<Utc>>, kind: &'static str, text: String) -> Self {
        Self { id: String::new(), at, kind, text, tool: None, tool_id: None, error: false, clipped: false, command: None }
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
    Box::new(jsonl::Lines { file, entries: claude::entries })
}
