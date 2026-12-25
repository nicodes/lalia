//! Claude Code keeps a file for each running process and a log for each session and subagent.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use std::sync::LazyLock;
use std::time::SystemTime;

use chrono::{DateTime, TimeDelta, Utc};
use regex::Regex;
use serde_json::Value;

use super::jsonl::{self, Lines, timestamp};
use super::shell::{Call, lalia_listener, reads_lalia};
use super::{Counted, Creator, Entry, Found, Here, Log, Program, Seen, Session, Tokens, Watch, known_id, millis};
use crate::files::{open_at_read, small_json};
use crate::store::presence::{Observation, State};

const LINK_SCAN_BYTES: u64 = 8 * 1024 * 1024;

pub(super) struct Claude {
    home: PathBuf,
}

impl Claude {
    pub fn new(home: &Path) -> Self {
        Self { home: home.to_owned() }
    }
}

impl Program for Claude {
    fn key(&self) -> &'static str { "claude" }

    fn name(&self) -> &'static str { "Claude Code" }

    fn mark(&self) -> &'static str { "CLAUDECODE" }

    fn process(&self, _: &[u32]) -> Option<u32> {
        std::env::var("CLAUDE_PID").ok()?.parse().ok()
    }

    /// The session ID in the environment is the same for a session and its subagents.
    fn here(&self) -> Option<Here> {
        std::env::var_os("CLAUDECODE").map(|_| Here::Code)
    }

    fn confirm(&self, _: &str) -> bool { false }

    fn find_codes(&self, since: SystemTime, first: DateTime<Utc>, found: &mut dyn FnMut(Found)) -> bool {
        let mut complete = true;
        candidates(&self.home, since, |location, mut file| match codes(&mut file, first) {
            Ok(codes) => for (code, at, own_tool) in codes {
                found(Found { session: location.session(&file), code, at, own_tool });
            },
            Err(_) => complete = false,
        });
        complete
    }

    fn label(&self, session: &str) -> (String, Option<String>) {
        Location::parse(session).map_or_else(|| (session.to_owned(), None), |location| (location.main, location.subagent))
    }

    fn origins(&self, session: &Session) -> Vec<String> {
        let mut found = Vec::new();
        let mut next = Location::parse(&session.id).filter(|location| location.subagent.is_none());
        while let Some(location) = next.take().filter(|_| found.len() < 16) {
            let from = open_under(&self.home, &location.path()).ok().and_then(|file| origin_of(&file));
            if let Some(main) = from.filter(|main| *main != location.main) {
                let location = Location { main, ..location };
                if !found.contains(&location.id()) {
                    found.push(location.id());
                    next = Some(location);
                }
            }
        }
        found
    }

    fn fork_origin(&self, session: &Session) -> Option<(Session, DateTime<Utc>)> {
        let location = Location::parse(&session.id)?;
        if location.subagent.is_some() {
            return None;
        }
        let file = location.open(&self.home, session).ok()?;
        let began = DateTime::from(file.metadata().ok()?.created().ok()?);
        // Claude writes this record near the start of the fork. Later compactions
        // can append other lineage records.
        let origin = BufReader::new(file.take(64 * 1024)).lines().map_while(Result::ok)
            .filter_map(|line| serde_json::from_str::<Value>(&line).ok())
            .find(|record| record["type"] == "derived-from" && record["sessionId"] == location.main)?;
        let source = origin["sessions"].as_array()?.iter().rev()
            .find(|entry| entry["type"] == "claude_code_session" && entry["via"] == "fork")?["id"]
            .as_str().filter(|id| known_id(id) && *id != location.main)?;
        let source = Location { main: source.into(), ..location };
        let file = open_under(&self.home, &source.path()).ok()?;
        let meta = file.metadata().ok()?;
        if !meta.is_file() || meta.nlink() != 1 {
            return None;
        }
        Some((Session { id: source.id(), file: Some(identity(&meta)) }, began))
    }

    fn watch(&self) -> Box<dyn Watch> {
        Box::new(Watcher { home: self.home.clone(), owners: HashMap::new(), logs: HashMap::new(), starts: HashMap::new() })
    }

    fn count(&self, session: &Session, counted: &mut Counted) -> bool {
        let Some(mut file) = Location::parse(&session.id).and_then(|location| location.open(&self.home, session).ok()) else { return false };
        let Ok(meta) = file.metadata() else { return false };
        if meta.len() < counted.position {
            counted.position = 0;
            counted.asked = None;
        }
        let began = meta.created().ok().map(DateTime::from);
        let read = jsonl::read_appended(&mut file, &mut counted.position, |line| {
            if line["type"] == "user" {
                counted.asked = timestamp(&line).or(counted.asked);
            }
            // Each part of an answer is a line with the count of the whole answer.
            if line["type"] == "assistant" && let Some(id) = line["message"]["id"].as_str() && let Some(at) = timestamp(&line) {
                let usage = |name: &str| line["message"]["usage"][name].as_i64().unwrap_or(0).max(0);
                let tokens = Tokens {
                    input: usage("input_tokens") + usage("cache_creation_input_tokens"),
                    output: usage("output_tokens"),
                    cached: usage("cache_read_input_tokens"),
                };
                // The copy of a session of another program has only zeros.
                if tokens == Tokens::default() {
                    return;
                }
                counted.has_numbers = true;
                if !began.is_some_and(|began| copied(at, counted.asked, began)) {
                    counted.answers.entry(id.to_owned()).or_insert((at, tokens)).1 = tokens;
                }
            }
        });
        read.is_ok()
    }

    fn open(&self, session: &Session) -> Result<Box<dyn Log>, String> {
        let file = Location::parse(&session.id).and_then(|location| location.open(&self.home, session).ok())
            .ok_or("Claude Code moved or deleted the log of this session.")?;
        Ok(Box::new(Lines { file, start: 0, entries }))
    }
}

/// Whether an answer comes from the session that this one started from. Claude Code copies the
/// old answers with their times, so they are older than the log. The answer that started this
/// session gets a new time, but no prompt of this session comes just before it.
fn copied(at: DateTime<Utc>, asked: Option<DateTime<Utc>>, began: DateTime<Utc>) -> bool {
    at < began || at < began + TimeDelta::seconds(1) && asked.is_none_or(|asked| asked < began - TimeDelta::seconds(5))
}

/// Where the log is, below the folder of all projects.
#[derive(Clone)]
struct Location {
    project: String,
    main: String,
    subagent: Option<String>,
}

impl Location {
    fn parse(id: &str) -> Option<Self> {
        let mut parts = id.split('/').map(str::to_owned);
        let location = Self { project: parts.next()?, main: parts.next()?, subagent: parts.next() };
        parts.next().is_none().then_some(location)
    }

    fn id(&self) -> String {
        let agent = self.subagent.as_ref().map_or(String::new(), |agent| format!("/{agent}"));
        format!("{}/{}{agent}", self.project, self.main)
    }

    fn session(&self, file: &File) -> Session {
        Session { id: self.id(), file: file.metadata().ok().map(|meta| identity(&meta)) }
    }

    fn path(&self) -> PathBuf {
        let project = PathBuf::from(&self.project);
        match &self.subagent {
            Some(agent) => project.join(&self.main).join("subagents").join(format!("{agent}.jsonl")),
            None => project.join(format!("{}.jsonl", self.main)),
        }
    }

    fn open(&self, home: &Path, session: &Session) -> io::Result<File> {
        let file = open_under(home, &self.path())?;
        let metadata = file.metadata()?;
        if !metadata.is_file() || metadata.nlink() != 1 || session.file.as_ref() != Some(&identity(&metadata)) {
            return Err(io::Error::from(io::ErrorKind::NotFound));
        }
        Ok(file)
    }

    fn agent_meta(&self, home: &Path) -> Option<(Value, DateTime<Utc>)> {
        let subagent = self.subagent.as_deref()?;
        small_json(open_under(home, &self.path().with_file_name(format!("{subagent}.meta.json"))).ok()?)
    }
}

fn identity(file: &fs::Metadata) -> String {
    format!("{}:{}", file.dev() as i64, file.ino() as i64)
}

fn open_under(home: &Path, relative: &Path) -> io::Result<File> {
    let mut directory = File::open(home)?;
    for part in [".claude", "projects"] {
        directory = open_at_read(&directory, part.as_ref(), true)?;
    }
    let mut parts = relative.components().peekable();
    while let Some(Component::Normal(name)) = parts.next() {
        let child = open_at_read(&directory, name, parts.peek().is_some())?;
        if parts.peek().is_none() {
            return Ok(child);
        }
        directory = child;
    }
    Err(io::Error::from(io::ErrorKind::InvalidInput))
}

/// The session that a fork was copied from. Each copied record names it, and they come first.
fn origin_of(file: &File) -> Option<String> {
    BufReader::new(file.take(4 * 1024 * 1024)).lines().map_while(Result::ok)
        .filter_map(|line| serde_json::from_str::<Value>(&line).ok())
        .filter(|record| matches!(record["type"].as_str(), Some("user" | "assistant" | "attachment" | "system"))).take(20)
        .find_map(|record| record["forkedFrom"]["sessionId"].as_str().filter(|id| known_id(id)).map(str::to_owned))
}

/// Directory iteration yields names only. Each candidate is reopened beneath the
/// expected root using directory descriptors before any contents are examined.
fn candidates(home: &Path, since: SystemTime, mut visit: impl FnMut(Location, File)) {
    let projects = home.join(".claude/projects");
    let children = |path: &Path| fs::read_dir(path).into_iter().flatten().filter_map(Result::ok);
    let mut open = |location: Location| {
        let Ok(file) = open_under(home, &location.path()) else { return };
        let Ok(meta) = file.metadata() else { return };
        if meta.is_file() && meta.nlink() == 1 && !meta.modified().is_ok_and(|modified| modified < since) {
            visit(location, file);
        }
    };
    for project in children(&projects) {
        if !project.file_type().is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        let Ok(project_name) = project.file_name().into_string() else { continue };
        for entry in children(&project.path()) {
            let Ok(name) = entry.file_name().into_string() else { continue };
            if let Some(main) = name.strip_suffix(".jsonl").filter(|id| known_id(id)) {
                open(Location { project: project_name.clone(), main: main.into(), subagent: None });
            } else if known_id(&name) && entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                for agent in children(&entry.path().join("subagents")) {
                    let Ok(file_name) = agent.file_name().into_string() else { continue };
                    let Some(subagent) = file_name.strip_suffix(".jsonl").filter(|id| id.starts_with("agent-") && known_id(id)) else { continue };
                    open(Location { project: project_name.clone(), main: name.clone(), subagent: Some(subagent.into()) });
                }
            }
        }
    }
}

/// Search a file's recent append-only records for link codes in successful tool
/// results. Normal prompts, assistant text and quoted JSON do not count.
fn codes(file: &mut File, since: DateTime<Utc>) -> io::Result<Vec<(String, DateTime<Utc>, bool)>> {
    let len = file.metadata()?.len();
    let start = len.saturating_sub(LINK_SCAN_BYTES);
    file.seek(SeekFrom::Start(start))?;
    let mut tail = vec![0; (len - start) as usize];
    file.read_exact(&mut tail)?;
    let mut found = Vec::new();
    // The first line may start outside the tail. The last may still be in flight.
    // Appended records are not necessarily in timestamp order.
    for bytes in tail.split_inclusive(|b| *b == b'\n').skip(usize::from(start > 0)) {
        if bytes.last() != Some(&b'\n') {
            continue;
        }
        let Ok(line) = serde_json::from_slice::<Value>(bytes) else { continue };
        if line["type"] != "user" {
            continue;
        }
        let Some(at) = timestamp(&line).filter(|at| *at >= since) else { continue };
        // The tools of a plugin, which can stand for another program, leave a text or a list.
        let own_tool = line["toolUseResult"].is_object();
        for block in line["message"]["content"].as_array().into_iter().flatten()
            .filter(|b| b["type"] == "tool_result" && b["is_error"] != true)
        {
            for output in text(&block["content"]).lines() {
                if let Ok(Value::Object(value)) = serde_json::from_str(output.trim())
                    && let Some(code) = value.get("link_code").and_then(Value::as_str).filter(|s| s.len() == 35)
                {
                    found.push((code.into(), at, own_tool));
                }
            }
        }
    }
    Ok(found)
}

fn text(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Array(blocks) => blocks.iter().filter_map(|b| b["text"].as_str()).collect::<Vec<_>>().join("\n"),
        _ => String::new(),
    }
}

/// Who wrote a message, if the program says so.
fn origin(line: &Value) -> &Value {
    let queued = &line["attachment"]["origin"];
    if queued.is_object() { queued } else { &line["origin"] }
}

fn blocks(line: &Value) -> impl Iterator<Item = (usize, &'static str, &Value)> {
    let role = line["type"].as_str();
    let local = role == Some("system") && line["subtype"] == "local_command";
    // A message or a notice that arrived while the agent worked. No other record has it.
    let queued = role == Some("attachment") && line["attachment"]["type"] == "queued_command";
    let content = match role {
        _ if local => &line["content"],
        _ if queued => &line["attachment"]["prompt"],
        _ => &line["message"]["content"],
    };
    let hint = line["isMeta"] == true || queued && line["attachment"]["isMeta"] == true;
    let written = match role {
        Some("assistant") => Some("text"),
        // The program marks the messages of other agents like its own hints to the model.
        Some("user" | "attachment") if (role == Some("user") || queued)
            && (!hint || matches!(origin(line)["kind"].as_str(), Some("coordinator" | "peer" | "task-notification"))) => Some("prompt"),
        Some("system") if local => Some("prompt"),
        _ => None,
    };
    let plain = content.is_string().then_some(written).flatten().map(|kind| (0, kind, content));
    let structured = content.as_array().into_iter().flatten().enumerate().filter_map(move |(index, block)| {
        let kind = match (role, block["type"].as_str()) {
            (Some("assistant"), Some("thinking")) if !text(&block["thinking"]).trim().is_empty() => "thinking",
            (Some("assistant"), Some("tool_use")) => "call",
            (Some("user"), Some("tool_result")) => "result",
            (_, Some("text")) => written?,
            _ => return None,
        };
        Some((index, kind, block))
    });
    plain.into_iter().chain(structured)
}

/// Codes for a terminal: colors, links and window titles.
static STYLE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\x1b(?:\[[0-9;?]*[ -/]*[@-~]|\][^\x07\x1b]*(?:\x07|\x1b\\))").expect("a valid pattern"));

/// A text that has only marks of the program, as their names and contents. Any other text is
/// a message, and then nothing may be lost. A content can have its own closing tag in it, so
/// the content ends only where another mark or the end of the text follows. This never tries
/// a second way, so the time grows only with the length of the text.
fn marks(text: &str) -> Option<Vec<(&str, &str)>> {
    const NAMES: [&str; 9] = ["command-name", "command-message", "command-args", "local-command-stdout", "local-command-stderr",
        "bash-input", "bash-stdout", "bash-stderr", "task-notification"];
    fn open(text: &str) -> Option<(&'static str, &str)> {
        let rest = text.strip_prefix('<')?;
        NAMES.into_iter().find_map(|name| Some((name, rest.strip_prefix(name)?.strip_prefix('>')?)))
    }
    let mut found = Vec::new();
    let mut left = text.trim();
    while !left.is_empty() {
        let (name, rest) = open(left)?;
        let close = format!("</{name}>");
        let (end, after) = rest.match_indices(&close).map(|(end, _)| (end, rest[end + close.len()..].trim_start()))
            .find(|(_, after)| after.is_empty() || open(after).is_some())?;
        found.push((name, rest[..end].trim()));
        left = after;
    }
    Some(found)
}

/// The title and the details of a notice about background work.
fn notification(text: &str) -> String {
    let part = |tag: &str| {
        let (_, rest) = text.split_once(&format!("<{tag}>"))?;
        // The summary comes first. The others can quote the same tag.
        let close = format!("</{tag}>");
        Some(rest[..if tag == "summary" { rest.find(&close) } else { rest.rfind(&close) }?].trim())
    };
    let title = part("summary").filter(|summary| !summary.is_empty()).unwrap_or("Background work changed");
    [title].into_iter().chain(["event", "result", "note"].into_iter().filter_map(part)).collect::<Vec<_>>().join("\n")
}

/// The program writes its own marks where the messages to the agent are. Give them their own
/// kind without the tags. None means that the mark says nothing.
fn marked(line: &Value, mut entry: Entry) -> Option<Entry> {
    let text = entry.text.trim();
    let id = |field: &str| line[field].as_str().map(str::to_owned);
    if line["isCompactSummary"] == true {
        return Some(Entry::new(entry.at, "notice", format!("The earlier part of the session was summarized\n{text}")));
    }
    let origin = origin(line);
    // The program puts its own explanation around the message of another agent.
    if origin["kind"] == "peer" && let Some(body) = origin["body"].as_str().filter(|body| !body.trim().is_empty()) {
        // The final report of a subagent stands behind a long explanation, with other spaces.
        let words = |text: &str| text.split_whitespace().map(str::to_owned).collect::<Vec<_>>();
        let report = origin["handbackReportText"].as_str().filter(|report| !report.trim().is_empty() && words(body).ends_with(&words(report)));
        entry.text = report.unwrap_or(body).trim().to_owned();
        return Some(entry);
    }
    if origin["kind"] == "coordinator" {
        return Some(entry);
    }
    // It can also put an explanation before its own notice.
    let notice = (origin["kind"] == "task-notification").then(|| text.find("<task-notification>")).flatten();
    let text = &text[notice.unwrap_or(0)..];
    // A person can write or paste the same tags. Only a skill or a custom command of a person has them.
    let human = origin["kind"] == "human";
    if !human && let Some(mark) = text.strip_prefix("[Request interrupted").and_then(|rest| rest.strip_suffix(']'))
        && !mark.contains([']', '\n'])
    {
        return Some(Entry::new(entry.at, "notice", format!("Request interrupted{mark}")));
    }
    let Some(found) = marks(text) else {
        return (origin["kind"] != "task-notification" || line["isMeta"] != true).then_some(entry);
    };
    // Marks that do not belong together, or two arguments, are not from the program.
    let family = |name: &str| if name.ends_with("stdout") || name.ends_with("stderr") { "output" } else if name.starts_with("command-") { "command" } else if name == "bash-input" { "input" } else { "notice" };
    let first = found.first().map_or("", |(name, _)| family(name));
    if found.iter().enumerate().any(|(index, (name, _))| family(name) != first || first == "command" && found[..index].iter().any(|(other, _)| other == name)) {
        return Some(entry);
    }
    let part = |name: &str| found.iter().find(|(mark, _)| *mark == name).map(|(_, content)| *content);
    let command = part("command-name").map(|name| format!("/{} {}", name.trim_start_matches('/'), part("command-args").unwrap_or_default()).trim_end().to_owned());
    match (found.first().map(|(name, _)| *name), command) {
        // The program adds the instructions of the command in another record.
        (Some("command-message"), Some(command)) => entry.text = command,
        _ if human => {}
        (Some("command-name"), Some(command)) => return Some(Entry { tool_id: id("uuid"), ..Entry::new(entry.at, "command", command) }),
        (Some("bash-input"), _) => {
            let input = part("bash-input").unwrap_or_default();
            return Some(Entry { tool_id: id("uuid"), ..Entry::new(entry.at, "command", format!("! {input}")) });
        }
        (Some("local-command-stdout" | "local-command-stderr" | "bash-stdout" | "bash-stderr"), _) => {
            let output = found.iter().map(|(_, content)| STYLE.replace_all(content, "").trim().to_owned())
                .filter(|content| !content.is_empty()).collect::<Vec<_>>().join("\n");
            // An empty output still belongs to its command, but nobody has to read it.
            return (!output.is_empty()).then(|| Entry { tool_id: id("parentUuid"), ..Entry::new(entry.at, "result", output) });
        }
        (Some("task-notification"), _) => {
            let notices = found.iter().map(|(_, content)| notification(content)).collect::<Vec<_>>().join("\n");
            return Some(Entry::new(entry.at, "notice", notices));
        }
        _ => {}
    }
    Some(entry)
}

pub(super) fn entries(line: &Value) -> Vec<(usize, Entry)> {
    let at = timestamp(line);
    blocks(line).filter_map(|(index, kind, block)| {
        let mut entry = Entry::new(at, kind, String::new());
        entry.copied = line["forkedFrom"].is_object();
        match kind {
            "thinking" => entry.text = text(&block["thinking"]),
            "call" => {
                entry.tool = block["name"].as_str().map(str::to_owned);
                entry.tool_id = block["id"].as_str().map(str::to_owned);
                let input = &block["input"];
                match entry.tool.as_deref() {
                    Some("Bash" | "bash" | "shell") if input["command"].is_string() => {
                        entry.text = text(&input["command"]);
                        entry.command = Some(entry.text.clone());
                    }
                    // A mirrored call of another program keeps the start of its action only.
                    Some("mcp__opencode__action") => {
                        entry.text = text(&input["action"]);
                        entry.clipped = entry.text.encode_utf16().count() == 160;
                        entry.command = entry.text.strip_prefix("shell ").or_else(|| entry.text.strip_prefix("bash ")).map(str::to_owned);
                    }
                    _ => entry.text = input.to_string(),
                }
                entry.others = matches!(entry.tool.as_deref(), Some("Agent" | "Task")) || !entry.clipped && entry.command.as_deref().is_some_and(reads_lalia);
            }
            "result" => {
                entry.tool_id = block["tool_use_id"].as_str().map(str::to_owned);
                entry.error = block["is_error"] == true;
                entry.text = text(&block["content"]);
                entry.clipped = entry.text.len() >= 2000
                    && (entry.tool_id.as_deref().is_some_and(|id| id.starts_with("toolu_oc"))
                        || entry.text.encode_utf16().count() == 2000);
            }
            _ => entry.text = text(if block.is_string() { block } else { &block["text"] }),
        }
        if kind == "prompt" {
            entry.others = match origin(line)["kind"].as_str() {
                Some("coordinator" | "peer") => true,
                // Only the notice about a subagent has a result. That of a command has the words of the agent.
                Some("task-notification") => entry.text.contains("<result>"),
                _ => false,
            };
            let others = entry.others;
            entry = Entry { others, ..marked(line, entry)? };
        }
        Some((index, entry))
    }).collect()
}

struct Watcher {
    home: PathBuf,
    owners: HashMap<String, Owner>,
    logs: HashMap<Session, Replay>,
    starts: HashMap<Session, DateTime<Utc>>,
}

impl Watch for Watcher {
    fn look(&mut self, sessions: &[&Session], now: DateTime<Utc>) -> Vec<Seen> {
        let mut owners = owners(&self.home);
        let locations = sessions.iter().map(|session| Location::parse(&session.id)).collect::<Vec<_>>();
        let seen = sessions.iter().zip(&locations).map(|(&session, location)| {
            let Some(location) = location else { return Seen::default() };
            if let Some(owner) = self.owners.get(&location.main) {
                owners.entry(location.main.clone()).or_insert_with(|| owner.without_status());
            }
            let child = location.subagent.is_some();
            let meta = location.agent_meta(&self.home);
            let mut file = location.open(&self.home, session).ok();
            let creator = meta.as_ref().zip(file.as_mut()).and_then(|((meta, _), file)| {
                let subagent = parent(meta)?;
                if !self.starts.contains_key(session) {
                    self.starts.insert(session.clone(), jsonl::first_timestamp(file)?);
                }
                Some(Creator { session: Location { subagent, ..location.clone() }.id(), at: self.starts[session] })
            });
            let log = self.logs.entry(session.clone()).or_default();
            let state = match owners.get(&location.main) {
                Some(owner) if owner.alive => {
                    if !file.as_mut().is_some_and(|file| log.update(file, owner).is_ok()) {
                        *log = Replay::default();
                    }
                    log.observation(owner, child, meta.as_ref(), now)
                }
                Some(_) => Observation::new(State::Offline, now),
                None => Observation::new(State::Offline, now).guess(),
            };
            let agents = log.agents.iter().map(|agent| {
                let subagent = Some(format!("agent-{}", agent.trim_start_matches("agent-")));
                Location { subagent, ..location.clone() }.id()
            }).collect();
            Seen { state: Some(state), agents, creator, model: log.model.clone() }
        }).collect();
        owners.retain(|main, _| locations.iter().flatten().any(|location| &location.main == main));
        self.owners = owners;
        self.logs.retain(|session, _| sessions.contains(&session));
        self.starts.retain(|session, _| sessions.contains(&session));
        seen
    }
}

#[derive(Clone)]
struct Owner {
    pid: u32,
    proc_start: u64,
    /// At the start of this look. All sessions of one process ask, so it is read one time.
    alive: bool,
    born: Option<DateTime<Utc>>,
    status: Option<String>,
    status_at: Option<DateTime<Utc>>,
}

impl Owner {
    /// The process, after its record is gone.
    pub fn without_status(&self) -> Self {
        Self { alive: proc_start(self.pid) == Some(self.proc_start), status: None, status_at: None, ..self.clone() }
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

pub(crate) fn proc_start(pid: u32) -> Option<u64> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let mut fields = stat.rsplit_once(')')?.1.split_whitespace();
    if matches!(fields.next()?, "Z" | "X") {
        return None;
    }
    fields.nth(18)?.parse().ok()
}

/// Include dead records, so an old PID does not fall back to Lalia activity.
fn owners(home: &Path) -> HashMap<String, Owner> {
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
        let Some((record, _)) = small_json(file) else { continue };
        let Some(session) = record["sessionId"].as_str().filter(|id| known_id(id)) else { continue };
        let Some(proc_start) = record["procStart"].as_u64().or_else(|| record["procStart"].as_str()?.parse().ok()) else { continue };
        if record["pid"].as_u64() != Some(u64::from(pid)) {
            continue;
        }
        let owner = Owner {
            pid, proc_start,
            alive: self::proc_start(pid) == Some(proc_start),
            born: millis(&record["sessionSince"]).or_else(|| millis(&record["startedAt"])),
            status: record["status"].as_str().map(str::to_owned),
            status_at: millis(&record["statusUpdatedAt"]),
        };
        let priority = |o: &Owner| (o.alive, o.born);
        if owners.get(session).is_none_or(|old| priority(&owner) > priority(old)) {
            owners.insert(session.to_owned(), owner);
        }
    }
    owners
}

#[derive(Default)]
struct Replay {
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
    model: Option<String>,
}

impl Replay {
    pub fn update(&mut self, file: &mut File, owner: &Owner) -> io::Result<()> {
        let epoch = Some((owner.pid, owner.proc_start, owner.born));
        if self.epoch != epoch || file.metadata()?.len() < self.offset {
            *self = Self::default();
            self.epoch = epoch;
        }
        let mut offset = self.offset;
        let result = jsonl::read_appended(file, &mut offset, |record| {
            if let Some(at) = timestamp(&record) && owner.born.is_none_or(|born| at >= born) {
                self.record(&record, at);
            }
        });
        self.offset = offset;
        result
    }

    pub fn observation(&self, owner: &Owner, child: bool, meta: Option<&(Value, DateTime<Utc>)>, now: DateTime<Utc>) -> Observation {
        if child && let Some((meta, at)) = meta && meta["finished"] == true && self.at.is_none_or(|last| last <= *at) {
            return Observation::closed_child(*at, self.commands.len(), self.agent_count);
        }
        match self.turn.filter(|(_, at)| child || owner.born.is_none_or(|born| *at >= born)) {
            Some((true, at)) => match Call::blocked_on(self.tools.values().map(|(call, _)| *call)) {
                Some(blocked) => Observation::resting(self.at.unwrap_or(at), self.commands.len(), self.agent_count + blocked.agents)
                    .blocks(at, blocked.listener_after),
                None => Observation::new(State::Working, at).with_background(self.commands.len(), self.agent_count),
            },
            Some((false, at)) if child => Observation::closed_child(self.at.unwrap_or(at), self.commands.len(), self.agent_count),
            Some((false, at)) => Observation::resting(self.at.unwrap_or(at), self.commands.len(), self.agent_count),
            None if child => Observation::new(State::Offline, now).guess(),
            None => owner.fallback(now),
        }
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
        // Messages that the program wrote itself have a name in angle brackets.
        if record["type"] == "assistant" && let Some(model) = message["model"].as_str().filter(|name| !name.starts_with('<')) {
            self.model = Some(model.to_owned());
        }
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
                    let command = matches!(block["name"].as_str(), Some("Bash" | "Monitor"))
                        .then(|| block["input"]["command"].as_str()).flatten();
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

fn parent(meta: &Value) -> Option<Option<String>> {
    match meta["parentAgentId"].as_str() {
        Some(id) if known_id(id) => Some(Some(if id.starts_with("agent-") { id.to_owned() } else { format!("agent-{id}") })),
        None if meta["spawnDepth"] == 1 => Some(None),
        _ => None,
    }
}


#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn shown(line: Value) -> Vec<(&'static str, String, Option<String>)> {
        entries(&line).into_iter().map(|(_, entry)| (entry.kind, entry.text, entry.tool_id)).collect()
    }

    #[test]
    fn a_session_that_starts_from_another_one_has_copies() {
        let began = Utc::now();
        let after = |millis: i64| began + TimeDelta::milliseconds(millis);
        assert!(copied(after(-1), Some(after(-10)), began), "older than the log");
        assert!(copied(after(700), Some(after(-13_000)), began), "the answer that started the session");
        assert!(copied(after(700), None, began));
        assert!(!copied(after(700), Some(after(-60)), began), "a prompt can be a little older than the log");
        assert!(!copied(after(6_000), Some(after(-200_000)), began), "a resumed session");
    }

    #[test]
    fn marks_of_the_program_are_not_messages() {
        let user = |content: Value| json!({ "type": "user", "uuid": "one", "parentUuid": "zero", "message": { "content": content } });
        let system = |content: &str| json!({ "type": "system", "subtype": "local_command", "uuid": "one", "parentUuid": "zero", "content": content });
        let local = "<command-name>/effort</command-name>\n            <command-message>effort</command-message>\n            <command-args>high</command-args>";
        let command = |text: &str| vec![("command", text.to_owned(), Some("one".to_owned()))];
        assert_eq!(shown(user(json!(local))), command("/effort high"));
        assert_eq!(shown(system(local)), command("/effort high"));
        assert_eq!(shown(user(json!("<command-name>/clear</command-name>\n<command-message>clear</command-message>\n<command-args></command-args>"))), command("/clear"));
        assert_eq!(shown(user(json!("<bash-input>ls docs</bash-input>"))), command("! ls docs"));

        let output = |text: &str| vec![("result", text.to_owned(), Some("zero".to_owned()))];
        assert_eq!(shown(user(json!("<local-command-stdout>Set to \u{1b}[1mhigh\u{1b}[22m</local-command-stdout>"))), output("Set to high"));
        assert_eq!(shown(system("<local-command-stderr>Not possible</local-command-stderr>")), output("Not possible"));
        assert_eq!(shown(user(json!("<bash-stdout>guide.md</bash-stdout><bash-stderr>a warning</bash-stderr>"))), output("guide.md\na warning"));
        assert!(shown(user(json!("<local-command-stdout></local-command-stdout>"))).is_empty());

        let notice = |text: &str| vec![("notice", text.to_owned(), None)];
        assert_eq!(shown(user(json!("<task-notification>\n<task-id>b1</task-id>\n<status>completed</status>\n<summary>Background command \"build\" completed</summary>\n</task-notification>"))),
            notice("Background command \"build\" completed"));
        assert_eq!(shown(user(json!("<task-notification>\n<task-id>a1</task-id>\n<summary>Agent \"look\" finished</summary>\n<result>All is well.</result>\n</task-notification>"))),
            notice("Agent \"look\" finished\nAll is well."));
        assert_eq!(shown(user(json!([{ "type": "text", "text": "[Request interrupted by user]" }]))), notice("Request interrupted by user"));
        let mut summary = user(json!("This session continues."));
        summary["isCompactSummary"] = true.into();
        assert_eq!(shown(summary), notice("The earlier part of the session was summarized\nThis session continues."));

        let prompt = |text: &str| vec![("prompt", text.to_owned(), None)];
        let skill = "<command-message>review</command-message>\n<command-name>/review</command-name>\n<command-args>the last change\nand its tests</command-args>";
        assert_eq!(shown(user(json!(skill))), prompt("/review the last change\nand its tests"), "it asks the agent for work");
        let mut pasted = user(json!(local));
        pasted["origin"] = json!({ "kind": "human" });
        assert_eq!(shown(pasted), prompt(local), "a person wrote these tags");
        for request in ["<command-message>x</command-message>\n<command-name>/y</command-name>\nWhy does my log show this?",
            "<command-name>/effort</command-name>\nPlease explain this.", "<task-notification><summary>Done</summary></task-notification> Is it right?",
            "<local-command-stdout>ok</local-command-stdout> And now?", "<local-command-stdout>no end",
            "<command-name>/fix</command-name><command-args>swap </command-args> <command-args> them</command-args>",
            "<command-message>fix</command-message><command-name>/fix</command-name><local-command-stdout>a pasted output</local-command-stdout>", "[Request interrupted by user] Why? [1]"]
        {
            assert_eq!(shown(user(json!(request))), prompt(request), "other text is a message");
        }
        for end in ["end", "</command-args>", "<task-notification>"] {
            let long = "<command-name></command-name>".repeat(100_000) + end;
            assert_eq!(shown(user(json!(long))), prompt(&long), "a long text is no problem");
        }
        assert_eq!(shown(user(json!("<command-message>fix</command-message>\n<command-name>/fix</command-name>\n<command-args>remove the </command-args> tag, then deploy</command-args>"))),
            prompt("/fix remove the </command-args> tag, then deploy"));
        assert_eq!(shown(user(json!("<bash-stdout>a </bash-stdout> b</bash-stdout><bash-stderr></bash-stderr>"))), output("a </bash-stdout> b"));
        assert_eq!(shown(user(json!("<local-command-stdout>a \u{1b}]8;;https://example.com\u{7}link\u{1b}]8;;\u{1b}\\</local-command-stdout>"))), output("a link"));
        assert_eq!(shown(user(json!("<task-notification><summary>One</summary></task-notification>\n<task-notification><summary>Two</summary><result>Uses </result> here</result></task-notification>"))),
            notice("One\nTwo\nUses </result> here"));
        let queued = |meta: bool, origin: Value, text: &str| json!({ "type": "attachment", "attachment": { "type": "queued_command", "prompt": text, "isMeta": meta, "origin": origin } });
        let meta = |origin: Value, text: &str| json!({ "type": "user", "isMeta": true, "origin": origin, "message": { "content": text } });
        let done = "<task-notification><summary>Done</summary></task-notification>";
        assert_eq!(shown(queued(false, json!({ "kind": "human" }), "One more thing.")), prompt("One more thing."));
        assert_eq!(shown(queued(true, json!({ "kind": "coordinator" }), "Please stop.")), prompt("Please stop."));
        assert_eq!(shown(meta(json!({ "kind": "coordinator" }), "Please continue.")), prompt("Please continue."));
        let peer = json!({ "kind": "peer", "body": "The page is ready." });
        assert_eq!(shown(queued(true, peer.clone(), "<agent-message>The page is ready.</agent-message>")), prompt("The page is ready."));
        assert_eq!(shown(meta(peer, "Another agent wrote: <agent-message>The page is ready.</agent-message>")), prompt("The page is ready."));
        let report = |body: &str| json!({ "kind": "peer", "body": body, "handback": true, "handbackReportText": "All pages\nare ready." });
        assert_eq!(shown(meta(report("[Subagent hand-back] A long explanation.\n  All pages\n  are ready."), "…")), prompt("All pages\nare ready."));
        assert_eq!(shown(meta(report("Another text"), "…")), prompt("Another text"));
        assert_eq!(shown(queued(false, json!({ "kind": "task-notification" }), done)), notice("Done"));
        assert_eq!(shown(meta(json!({ "kind": "task-notification" }), &format!("Nobody typed this. {done}"))), notice("Done"));
        assert!(shown(queued(true, json!({ "kind": "unclassified" }), "A hint to the model")).is_empty());
        assert!(shown(meta(Value::Null, "A hint to the model")).is_empty());
        assert_eq!(shown(user(json!("Please run <command-name>/effort</command-name>."))), prompt("Please run <command-name>/effort</command-name>."));
        assert!(shown(json!({ "type": "system", "subtype": "informational", "content": "Hello" })).is_empty());
    }
}
