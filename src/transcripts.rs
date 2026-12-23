//! Read the Claude JSONL format in place. All file offsets refer to complete lines.

mod secrets;
mod context;
mod feedback;

pub(crate) use context::{Anchor, locate};
pub(crate) use feedback::Repeats;

use std::cell::OnceCell;
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

use chrono::{DateTime, Utc};
use serde_json::{Value, json};

use crate::error::{Error, Res, invalid, not_found};
use crate::files::open_at_read;
use crate::registry::Args;

const MAX_LINE: u64 = 16 * 1024 * 1024;
const LINK_SCAN_BYTES: u64 = 8 * 1024 * 1024;
const PAGE_SCAN_BYTES: u64 = 8 * 1024 * 1024;

pub(crate) fn safe_label(text: &str) -> String {
    secrets::scrub(text, false)
}

pub(crate) fn hide_agent_passcodes(text: &str) -> String {
    secrets::hide_agent_passcodes(text)
}

pub(crate) fn contains_agent_passcode(value: &Value) -> bool {
    match value {
        Value::String(text) => secrets::contains_agent_passcode(text.as_bytes()),
        Value::Array(values) => values.iter().any(contains_agent_passcode),
        Value::Object(values) => values.iter().any(|(key, value)| secrets::contains_agent_passcode(key.as_bytes()) || contains_agent_passcode(value)),
        _ => false,
    }
}

/// Checks the raw bytes, so a log or a dump needs no particular encoding or file type.
pub(crate) fn file_contains_agent_passcode(name: &str, bytes: &[u8]) -> bool {
    secrets::contains_agent_passcode(name.as_bytes()) || secrets::contains_agent_passcode(bytes)
}

#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub(crate) struct Location {
    pub project: String,
    pub session: String,
    pub subagent: Option<String>,
    pub device: i64,
    pub inode: i64,
}

impl Location {
    fn path(&self) -> PathBuf {
        let project = PathBuf::from(&self.project);
        match &self.subagent {
            Some(agent) => project.join(&self.session).join("subagents").join(format!("{agent}.jsonl")),
            None => project.join(format!("{}.jsonl", self.session)),
        }
    }

    pub fn open(&self, home: &Path) -> io::Result<File> {
        let file = open_under(home, &self.path())?;
        let metadata = file.metadata()?;
        if !metadata.is_file() || metadata.nlink() != 1 || (metadata.dev() as i64, metadata.ino() as i64) != (self.device, self.inode) {
            return Err(io::Error::from(io::ErrorKind::NotFound));
        }
        Ok(file)
    }

    pub(crate) fn agent_meta(&self, home: &Path) -> Option<(Value, DateTime<Utc>)> {
        let subagent = self.subagent.as_deref()?;
        let file = open_under(home, &self.path().with_file_name(format!("{subagent}.meta.json"))).ok()?;
        small_json(file)
    }
}

pub(crate) fn small_json(file: File) -> Option<(Value, DateTime<Utc>)> {
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() || metadata.len() > 64 * 1024 {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(64 * 1024 + 1).read_to_end(&mut bytes).ok()?;
    Some((serde_json::from_slice(&bytes).ok()?, metadata.modified().ok()?.into()))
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

pub(crate) fn known_id(text: &str) -> bool {
    !text.is_empty() && text.len() <= 100 && text.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Directory iteration yields names only. Each candidate is reopened beneath the
/// expected root using directory descriptors before any contents are examined.
pub(crate) fn candidates(home: &Path, since: SystemTime, mut visit: impl FnMut(Location, File)) {
    let projects = home.join(".claude/projects");
    let children = |path: &Path| fs::read_dir(path).into_iter().flatten().filter_map(Result::ok);
    let mut open = |mut location: Location| {
        let Ok(file) = open_under(home, &location.path()) else { return };
        let Ok(meta) = file.metadata() else { return };
        if !meta.is_file() || meta.nlink() != 1 || meta.modified().is_ok_and(|modified| modified < since) {
            return;
        }
        location.inode = meta.ino() as i64;
        location.device = meta.dev() as i64;
        visit(location, file);
    };
    for project in children(&projects) {
        if !project.file_type().is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        let Ok(project_name) = project.file_name().into_string() else { continue };
        for entry in children(&project.path()) {
            let Ok(name) = entry.file_name().into_string() else { continue };
            if let Some(session) = name.strip_suffix(".jsonl").filter(|id| known_id(id)) {
                open(Location { project: project_name.clone(), session: session.into(), subagent: None, inode: 0, device: 0 });
            } else if known_id(&name) && entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                for agent in children(&entry.path().join("subagents")) {
                    let Ok(file_name) = agent.file_name().into_string() else { continue };
                    let Some(subagent) = file_name.strip_suffix(".jsonl").filter(|id| id.starts_with("agent-") && known_id(id)) else { continue };
                    open(Location { project: project_name.clone(), session: name.clone(), subagent: Some(subagent.into()), inode: 0, device: 0 });
                }
            }
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
struct Position {
    offset: u64,
    block: usize,
}

impl Position {
    fn parse(text: &str) -> Res<Self> {
        let parse = || {
            let (offset, block) = text.split_once(':')?;
            Some(Self { offset: offset.parse().ok()?, block: block.parse().ok()? })
        };
        parse().ok_or_else(|| invalid("Invalid transcript cursor or entry ID."))
    }

    fn encode(self) -> String {
        format!("{}:{}", self.offset, self.block)
    }
}

/// Find the last newline strictly before `end`, reading backwards in chunks.
fn last_newline(file: &mut File, mut end: u64) -> io::Result<Option<u64>> {
    let mut bytes = [0; 4096];
    while end > 0 {
        let start = end.saturating_sub(bytes.len() as u64);
        let chunk = &mut bytes[..(end - start) as usize];
        file.seek(SeekFrom::Start(start))?;
        file.read_exact(chunk)?;
        if let Some(offset) = chunk.iter().rposition(|&b| b == b'\n') {
            return Ok(Some(start + offset as u64));
        }
        end = start;
    }
    Ok(None)
}

fn complete_end(file: &mut File) -> io::Result<u64> {
    Ok(last_newline(file, file.metadata()?.len())?.map_or(0, |offset| offset + 1))
}

fn previous_line(file: &mut File, end: u64) -> io::Result<u64> {
    Ok(last_newline(file, end.saturating_sub(1))?.map_or(0, |offset| offset + 1))
}

fn line_at(file: &mut File, start: u64, end: u64) -> io::Result<(u64, Value)> {
    file.seek(SeekFrom::Start(start))?;
    let mut reader = BufReader::new(file.take(end - start));
    let mut bytes = Vec::new();
    let count = reader.by_ref().take(MAX_LINE + 1).read_until(b'\n', &mut bytes)? as u64;
    if count == 0 && start < end {
        return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
    }
    if bytes.last() == Some(&b'\n') && count <= MAX_LINE {
        return Ok((start + count, serde_json::from_slice(&bytes).unwrap_or(Value::Null)));
    }
    Ok((start + count + reader.skip_until(b'\n')? as u64, Value::Null))
}

fn text(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Array(blocks) => blocks.iter().filter_map(|b| b["text"].as_str()).collect::<Vec<_>>().join("\n"),
        _ => String::new(),
    }
}

pub(crate) fn timestamp(line: &Value) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(line["timestamp"].as_str()?).ok().map(|at| at.to_utc())
}

/// Read new complete records up to the current file size. Keep the offset of a
/// partial last record so that it can be retried on the next pass.
pub(crate) fn read_appended(file: &mut File, offset: &mut u64, mut visit: impl FnMut(Value)) -> io::Result<()> {
    let len = file.metadata()?.len();
    file.seek(SeekFrom::Start(*offset))?;
    let mut reader = BufReader::with_capacity(64 * 1024, file.take(len.saturating_sub(*offset)));
    let mut bytes = Vec::new();
    loop {
        bytes.clear();
        let read = reader.by_ref().take(MAX_LINE + 1).read_until(b'\n', &mut bytes)? as u64;
        if read == 0 {
            break;
        }
        if bytes.last() == Some(&b'\n') {
            *offset += read;
            if read <= MAX_LINE && let Ok(record) = serde_json::from_slice(&bytes) {
                visit(record);
            }
        } else if read > MAX_LINE {
            // Oversized records are not state evidence. Keep the position at
            // the record until its newline has been written.
            let skipped = reader.skip_until(b'\n')? as u64;
            let next = *offset + read + skipped;
            let mut end = [0];
            if next < len || reader.get_ref().get_ref().read_at(&mut end, next - 1)? == 1 && end[0] == b'\n' {
                *offset = next;
            } else {
                break;
            }
        } else {
            break;
        }
    }
    Ok(())
}

pub(crate) fn first_timestamp(file: &mut File) -> Option<DateTime<Utc>> {
    file.seek(SeekFrom::Start(0)).ok()?;
    let mut reader = BufReader::new(file.take(1024 * 1024));
    let mut bytes = Vec::new();
    while reader.read_until(b'\n', &mut bytes).ok()? != 0 {
        if let Ok(record) = serde_json::from_slice(&bytes) && let Some(at) = timestamp(&record) {
            return Some(at);
        }
        bytes.clear();
    }
    None
}

fn tool_results(line: &Value) -> impl Iterator<Item = (usize, &Value)> {
    line["message"]["content"].as_array().into_iter().flatten().enumerate().filter(|(_, b)| {
        line["type"] == "user" && b["type"] == "tool_result" && b["tool_use_id"].as_str().is_some_and(|id| !id.is_empty())
    })
}

/// Search a file's recent append-only records for exact code objects in successful
/// tool results. Normal prompts, assistant text and quoted JSON do not count.
pub(crate) fn codes(file: &mut File, since: DateTime<Utc>) -> io::Result<Vec<(String, DateTime<Utc>)>> {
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
        let Some(at) = timestamp(&line).filter(|at| *at >= since) else { continue };
        for (_, block) in tool_results(&line).filter(|(_, b)| b["is_error"] != true) {
            let content = text(&block["content"]);
            for output in content.lines() {
                let Ok(Value::Object(value)) = serde_json::from_str::<Value>(output.trim()) else { continue };
                if value.keys().all(|key| matches!(key.as_str(), "link_code" | "opencode" | "note")) && let Some(code) = value.get("link_code").and_then(Value::as_str).filter(|s| s.len() == 35) {
                    found.push((code.into(), at));
                }
            }
        }
    }
    Ok(found)
}

struct Entry {
    at: Option<String>,
    kind: &'static str,
    text: String,
    tool: Option<String>,
    tool_id: Option<String>,
    error: bool,
    source_clipped: bool,
}

impl Entry {
    fn scrub(mut self) -> Self {
        self.source_clipped = self.kind == "result" && self.text.len() >= 2000
            && (self.tool_id.as_deref().is_some_and(|id| id.starts_with("toolu_oc"))
                || self.text.encode_utf16().count() == 2000);
        self.text = secrets::scrub(&self.text, self.source_clipped);
        self.tool = self.tool.map(|s| secrets::scrub(&s, false));
        self.tool_id = self.tool_id.map(|s| secrets::scrub(&s, false));
        self
    }

    fn json(&self, position: Position, text: &str, size: usize, next: Option<usize>, command: Option<String>) -> Value {
        json!({ "id": position.encode(), "at": self.at, "kind": self.kind, "text": text,
            "truncated": next.is_some(), "size": size, "next_offset": next, "command": command,
            "source_clipped": self.source_clipped,
            "tool": self.tool.as_deref().map(|s| &s[..s.floor_char_boundary(s.len().min(128))]),
            "tool_id": self.tool_id.as_deref().map(|s| &s[..s.floor_char_boundary(s.len().min(128))]), "error": self.error })
    }
}

fn blocks(line: &Value) -> impl Iterator<Item = (usize, &'static str, &Value)> {
    let role = line["type"].as_str();
    let content = &line["message"]["content"];
    let written = match role {
        Some("assistant") => Some("text"),
        Some("user") if line["isMeta"] != true => Some("prompt"),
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

fn entries(line: &Value) -> Vec<(usize, Entry)> {
    let at = timestamp(line).map(crate::store::stamp);
    blocks(line).map(|(index, kind, block)| {
        let mut entry = Entry { at: at.clone(), kind, text: String::new(), tool: None, tool_id: None, error: false, source_clipped: false };
        match kind {
            "thinking" => entry.text = text(&block["thinking"]),
            "call" => {
                entry.tool = block["name"].as_str().map(str::to_owned);
                entry.tool_id = block["id"].as_str().map(str::to_owned);
                entry.text = match entry.tool.as_deref() {
                    Some("Bash" | "bash" | "shell") if block["input"]["command"].is_string() => text(&block["input"]["command"]),
                    Some("mcp__opencode__action") => {
                        let action = block["input"]["action"].as_str().unwrap_or_default();
                        secrets::scrub(action, action.encode_utf16().count() == 160)
                    }
                    _ => block["input"].to_string(),
                };
            }
            "result" => {
                entry.tool_id = block["tool_use_id"].as_str().map(str::to_owned);
                entry.error = block["is_error"] == true;
                entry.text = text(&block["content"]);
            }
            _ if block.is_string() => entry.text = text(block),
            _ => entry.text = text(&block["text"]),
        }
        (index, entry)
    }).collect()
}

fn check_position(file: &mut File, position: Position, end: u64) -> Res<()> {
    if position.offset > end {
        return Err(Error::new("CONFLICT", "The transcript changed. Reload its latest entries."));
    }
    if position.offset > 0 {
        file.seek(SeekFrom::Start(position.offset - 1)).map_err(read_failed)?;
        let mut byte = [0];
        file.read_exact(&mut byte).map_err(read_failed)?;
        if byte != [b'\n'] {
            return Err(invalid("Invalid transcript cursor or entry ID."));
        }
    }
    Ok(())
}

fn read_failed(_: io::Error) -> Error {
    Error::new("CONFLICT", "The transcript could not be read. Reload its latest entries.")
}

pub(crate) struct Outline<'a> {
    pub args: &'a Args,
    pub username: &'a str,
    pub link_id: &'a str,
    /// What to hide from an agent. A human administrator sees the whole log.
    pub hidden: Option<Hidden>,
}

/// Finds the entries that send or repeat feedback. A call and its result are hidden together,
/// because one of them can name the subject of the other, for example in the path of a draft.
pub(crate) struct Hidden {
    feedback: Repeats,
    tools: OnceCell<HashSet<String>>,
}

impl Hidden {
    pub fn new(feedback: Repeats) -> Self {
        Self { feedback, tools: OnceCell::new() }
    }

    fn hides(&self, file: &mut File, at: Position, entry: &Entry) -> Res<bool> {
        if self.feedback.hides(entry) {
            return Ok(true);
        }
        let Some(id) = &entry.tool_id else { return Ok(false) };
        if self.tools.get().is_none() {
            let _ = self.tools.set(self.scan(file, at.offset).map_err(read_failed)?);
        }
        Ok(self.tools.get().is_some_and(|tools| tools.contains(id)))
    }

    /// The tool IDs of hidden entries in all that one page can reach, and a little more.
    fn scan(&self, file: &mut File, from: u64) -> io::Result<HashSet<String>> {
        let reach = PAGE_SCAN_BYTES + PAGE_SCAN_BYTES / 8;
        let end = complete_end(file)?;
        let mut offset = previous_line(file, from.saturating_sub(reach) + 1)?;
        let mut tools = HashSet::new();
        while offset < end.min(from + reach) {
            let (next, line) = line_at(file, offset, end)?;
            tools.extend(entries(&line).into_iter().filter(|(_, entry)| self.feedback.hides(entry)).filter_map(|(_, entry)| entry.tool_id));
            offset = next;
        }
        Ok(tools)
    }
}

impl Outline<'_> {
    fn preview(&self, file: &mut File, at: Position, entry: Entry) -> Res<Option<Value>> {
        let entry = self.visible(file, at, entry)?;
        if self.args.opt("kind").is_some_and(|kind| kind != entry.kind) {
            return Ok(None);
        }
        Ok(self.show(at, entry))
    }

    fn visible(&self, file: &mut File, at: Position, entry: Entry) -> Res<Entry> {
        match &self.hidden {
            Some(hidden) if hidden.hides(file, at, &entry)? => Ok(Entry {
                at: entry.at, kind: "hidden", text: "This entry is hidden.".into(), tool: None, tool_id: None, error: false, source_clipped: false,
            }),
            _ => Ok(entry),
        }
    }

    fn show(&self, at: Position, entry: Entry) -> Option<Value> {
        let entry = entry.scrub();
        if self.args.opt("text").is_some_and(|query| !entry.text.contains(query)) {
            return None;
        }
        let size = entry.text.len();
        let budget = match entry.kind {
            "call" => 240,
            "result" => 180,
            "thinking" | "prompt" => 400,
            _ => 1600,
        };
        let mut end = entry.text.floor_char_boundary(size.min(budget));
        if entry.kind == "call" {
            end = entry.text[..end].find(['\r', '\n']).unwrap_or(end);
        }
        let clipped = (end < size).then_some(end);
        let command = clipped.map(|_| self.command(at, None));
        Some(entry.json(at, &entry.text[..end], size, clipped, command))
    }

    /// Add the entries of one line, last first, until there are `limit`.
    fn collect(&self, file: &mut File, offset: u64, line: Vec<(usize, Entry)>, limit: usize, data: &mut Vec<(Position, Value)>) -> Res<()> {
        for (block, entry) in line.into_iter().rev() {
            if data.len() == limit {
                break;
            }
            let at = Position { offset, block };
            if let Some(value) = self.preview(file, at, entry)? {
                data.push((at, value));
            }
        }
        Ok(())
    }

    fn command(&self, at: Position, offset: Option<usize>) -> String {
        let mut command = format!("lalia session entry {} --link-id {} --id {}",
            self.username, self.link_id, at.encode());
        if let Some(offset) = offset {
            command.push_str(&format!(" --offset {offset}"));
        }
        command
    }
}

struct Page {
    data: Vec<(Position, Value)>,
    older: Option<Position>,
    newer: Position,
}

impl Page {
    fn json(self) -> Value {
        let data: Vec<_> = self.data.into_iter().map(|(_, entry)| entry).collect();
        json!({ "data": data, "older": self.older.map(Position::encode), "newer": self.newer.encode() })
    }
}

fn page(file: &mut File, end: u64, before: Option<Position>, after: Option<Position>, limit: usize, outline: &Outline<'_>) -> Res<Page> {
    let tail = Position { offset: end, block: 0 };
    let mut data = Vec::new();
    let mut newer = before.unwrap_or(tail);
    let older;
    if let Some(mut pos) = after {
        check_position(file, pos, end)?;
        let start = pos;
        'forward: while pos.offset < end {
            let (next, line) = line_at(file, pos.offset, end).map_err(read_failed)?;
            for (block, entry) in entries(&line).into_iter().filter(|(block, _)| *block >= pos.block) {
                let at = Position { offset: pos.offset, block };
                if let Some(value) = outline.preview(file, at, entry)? {
                    data.push((at, value));
                }
                if data.len() == limit {
                    newer = Position { block: block + 1, ..at };
                    break 'forward;
                }
            }
            pos = Position { offset: next, block: 0 };
            if pos.offset - start.offset >= PAGE_SCAN_BYTES {
                newer = pos;
                break;
            }
        }
        older = data.first().map_or(start, |(at, _)| *at);
    } else {
        let mut pos = before.unwrap_or(tail);
        let start = pos;
        check_position(file, pos, end)?;
        if pos.offset < end && pos.block > 0 && limit > 0 {
            let (_, line) = line_at(file, pos.offset, end).map_err(read_failed)?;
            outline.collect(file, pos.offset, entries(&line).into_iter().filter(|(block, _)| *block < pos.block).collect(), limit, &mut data)?;
        }
        while pos.offset > 0 && data.len() < limit {
            let start = previous_line(file, pos.offset).map_err(read_failed)?;
            let (_, line) = line_at(file, start, pos.offset).map_err(read_failed)?;
            outline.collect(file, start, entries(&line), limit, &mut data)?;
            pos.offset = start;
            if newer.offset - pos.offset >= PAGE_SCAN_BYTES {
                break;
            }
        }
        older = if data.len() == limit {
            data.last().map_or(start, |(at, _)| *at)
        } else {
            Position { offset: pos.offset, block: 0 }
        };
        data.reverse();
    }
    Ok(Page { data, older: (older != Position::default()).then_some(older), newer })
}

pub(crate) fn read(file: &mut File, outline: &Outline<'_>) -> Res<Value> {
    let before = outline.args.opt("before").map(Position::parse).transpose()?;
    let after = outline.args.opt("after").map(Position::parse).transpose()?;
    if before.is_some() && after.is_some() {
        return Err(invalid("Use either before or after, not both."));
    }
    let end = complete_end(file).map_err(read_failed)?;
    let limit = outline.args.opt_int("limit").unwrap_or(12) as usize;
    Ok(page(file, end, before, after, limit, outline)?.json())
}

pub(crate) fn around(file: &mut File, anchor: Anchor, outline: &Outline<'_>) -> Res<Value> {
    let limit = outline.args.opt_int("limit").unwrap_or(8) as usize;
    let at = anchor.position;
    let mut earlier = page(file, anchor.end, Some(at), None, limit / 2, outline)?;
    let mut later = page(file, anchor.end, None, Some(at), limit - earlier.data.len(), outline)?;
    let remaining = limit - later.data.len();
    if remaining > earlier.data.len() {
        earlier = page(file, anchor.end, Some(at), None, remaining, outline)?;
    }
    earlier.data.append(&mut later.data);
    earlier.newer = later.newer;
    let mut answer = earlier.json();
    answer["anchor"] = json!(at.encode());
    answer["confirmed"] = json!(anchor.confirmed);
    Ok(answer)
}

pub(crate) fn entry(file: &mut File, outline: &Outline<'_>) -> Res<Value> {
    let pos = Position::parse(outline.args.str("id"))?;
    let end = complete_end(file).map_err(read_failed)?;
    check_position(file, pos, end)?;
    let (_, line) = line_at(file, pos.offset, end).map_err(read_failed)?;
    let (_, entry) = entries(&line).into_iter().find(|(block, _)| *block == pos.block)
        .ok_or_else(|| not_found("Transcript entry"))?;
    let entry = outline.visible(file, pos, entry)?.scrub();
    let size = entry.text.len();
    let start = outline.args.opt_int("offset").unwrap_or(0) as usize;
    if start > size || !entry.text.is_char_boundary(start) {
        return Err(invalid("Invalid entry offset. Use next_offset from the previous result."));
    }
    let limit = outline.args.opt_int("limit").unwrap_or(4096) as usize;
    let end = entry.text.floor_char_boundary(size.min(start.saturating_add(limit)));
    let next = (end < size).then_some(end);
    Ok(entry.json(pos, &entry.text[start..end], size, next, next.map(|end| outline.command(pos, Some(end)))))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use crate::store::{secret, stamp};
    use crate::store::activity::Moment;

    #[test]
    fn outlines_details_and_filters_only_see_scrubbed_text() {
        let path = std::env::temp_dir().join(format!("lalia-scrub-{}", secret()));
        let passcode = "01234567-89abcdef-ghjkmnpq-rstvwxyz";
        let escaped = passcode.replace('-', r"\u002d");
        let payload = format!(r#"opening {{\"passcode\":\"{escaped}\",\"token\":\"{passcode}\"}} closing"#);
        let partial = &passcode[..13];
        let clipped = format!("{} {partial}", "é".repeat(2000 - partial.len() - 1));
        let private = "-----BEGIN OPENSSH PRIVATE KEY-----\nkeymaterial\n-----END OPENSSH PRIVATE KEY-----";
        let line = json!({ "type": "user", "timestamp": stamp(Utc::now()), "message": { "content": [
            { "type": "tool_result", "tool_use_id": "toolu_oc1", "content": payload },
            { "type": "tool_result", "tool_use_id": "toolu_oc2", "content": clipped },
            { "type": "tool_result", "tool_use_id": "toolu_oc3", "content": private },
            { "type": "tool_result", "tool_use_id": "toolu_oc4", "content":
                format!("{}{}", " ".repeat(176), "ghp_madeupKeyForTestingRedactionOnly012345") },
        ] } });
        fs::write(&path, format!("{line}\n")).unwrap();
        let mut file = File::open(&path).unwrap();
        let outline = |args| Outline { args, username: "atlas-1", link_id: "test-link", hidden: None };
        let defaults = Args::default();
        let answer = read(&mut file, &outline(&defaults)).unwrap();
        assert_eq!(answer["data"][0]["text"], r#"opening {\"passcode\":\"[redacted]\",\"token\":\"[redacted]\"} closing"#);
        assert_eq!(answer["data"][2]["text"], "[redacted]");
        assert!(!answer.to_string().contains("ghp_"));
        let detail_args = Args([("id".into(), json!("0:1")), ("offset".into(), json!(0))].into());
        let detail = entry(&mut file, &outline(&detail_args)).unwrap();
        assert!(!detail.to_string().contains(partial));
        assert_eq!(detail["source_clipped"], true);
        assert!(detail["text"].as_str().unwrap().ends_with("[redacted]"));
        let detail_args = Args([("id".into(), json!("0:3")), ("offset".into(), json!(180))].into());
        assert!(!entry(&mut file, &outline(&detail_args)).unwrap().to_string().contains("KeyForTesting"));
        let filter = Args([("text".into(), json!(partial))].into());
        assert_eq!(read(&mut file, &outline(&filter)).unwrap()["data"], json!([]));
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn a_call_and_its_result_are_hidden_together_in_each_order_and_in_a_large_log() {
        let path = std::env::temp_dir().join(format!("lalia-hidden-{}", secret()));
        let mut repeats = Repeats::default();
        repeats.add(&Repeats::fingerprint("Finds zeppelin errors early"));
        let record = |role: &str, block: Value| json!({ "type": role, "timestamp": stamp(Utc::now()), "message": { "content": [block] } }).to_string() + "\n";
        let call = |id: &str, command: &str| record("assistant", json!({ "type": "tool_use", "id": id, "name": "Bash", "input": { "command": command } }));
        let result = |id: &str, text: &str| record("user", json!({ "type": "tool_result", "tool_use_id": id, "content": text }));
        let mut log = [
            call("t1", "cat /tmp/about-hermes-1.md"), result("t1", "Finds zeppelin errors early"),
            result("t2", "Wrote file /tmp/about-hermes-1.md"), call("t2", "lalia feedback send hermes-1 --body-file /tmp/about-hermes-1.md"),
            call("t3", "ls"), result("t3", "README.md"),
        ].concat();
        let start = log.len();
        for index in 0.. {
            if log.len() - start > 8_200_000 { break; }
            log.push_str(&result(&format!("lost-{index}"), &"some words of ordinary output ".repeat(70)));
        }
        fs::write(&path, &log).unwrap();
        let mut file = File::open(&path).unwrap();
        let outline = |args| Outline { args, username: "atlas-1", link_id: "test-link", hidden: Some(Hidden::new(repeats.clone())) };
        let first = Args([("after".into(), json!("0:0")), ("limit".into(), json!(6))].into());
        let page = read(&mut file, &outline(&first)).unwrap();
        let shown: Vec<_> = page["data"].as_array().unwrap().iter().map(|entry| entry["text"].as_str().unwrap()).collect();
        assert_eq!(shown, [&["This entry is hidden."; 4][..], &["ls", "README.md"]].concat());
        for entry in &page["data"].as_array().unwrap()[..4] {
            let expected = json!({ "id": entry["id"], "at": entry["at"], "kind": "hidden", "text": "This entry is hidden.", "size": 21,
                "truncated": false, "next_offset": null, "command": null, "source_clipped": false, "tool": null, "tool_id": null, "error": false });
            assert_eq!(entry, &expected);
        }
        let search = Args([("text".into(), json!("nothing-matches"))].into());
        let started = std::time::Instant::now();
        assert_eq!(read(&mut file, &outline(&search)).unwrap()["data"], json!([]));
        let took = started.elapsed();
        println!("searched {} bytes in {took:?}", log.len());
        assert!(took < std::time::Duration::from_secs(10), "{took:?}");
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn a_large_log_is_scanned_in_place_past_oversized_and_out_of_order_records() {
        let path = std::env::temp_dir().join(format!("lalia-large-{}", secret()));
        let mut file = fs::OpenOptions::new().read(true).write(true).create_new(true).open(&path).unwrap();
        let now = Utc::now();
        let line = |at| json!({ "type": "assistant", "timestamp": stamp(at), "message": { "content": "example" } });
        writeln!(file, "{}", line(now + chrono::TimeDelta::seconds(1))).unwrap();
        let offset = file.stream_position().unwrap();
        writeln!(file, "{}", line(now)).unwrap();
        file.seek(SeekFrom::Start(320 * 1024 * 1024)).unwrap();
        writeln!(file, "\n{}", line(now - chrono::TimeDelta::seconds(1))).unwrap();
        write!(file, "{}", line(now + chrono::TimeDelta::hours(1))).unwrap();
        let moment = Moment { user: 1, username: "atlas-1".into(), at: now, source: None };
        let anchor = locate(&mut file, &moment).unwrap().unwrap();
        assert_eq!(anchor.position.offset, offset);
        assert!(anchor.end > 300 * 1024 * 1024);
        let after_unpublished = Moment { at: now + chrono::TimeDelta::minutes(1), ..moment };
        assert!(locate(&mut file, &after_unpublished).unwrap().is_none());
        fs::remove_file(path).unwrap();
    }
}
