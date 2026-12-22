//! Read the Claude JSONL format in place. All file offsets refer to complete lines.

use std::ffi::CString;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

use chrono::{DateTime, Utc};
use serde_json::{Value, json};

use crate::error::{Error, Res, invalid, not_found};

const MAX_LINE: u64 = 16 * 1024 * 1024;
const LINK_SCAN_BYTES: u64 = 8 * 1024 * 1024;
const PREVIEW: usize = 4096;

#[derive(Clone, Debug, PartialEq, Eq)]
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
}

fn open_at(directory: &File, component: &std::ffi::OsStr, is_directory: bool) -> io::Result<File> {
    let name = CString::new(component.as_bytes())?;
    let mut flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK;
    if is_directory {
        flags |= libc::O_DIRECTORY;
    }
    // SAFETY: the directory and C string remain live for the call, and a successful
    // open returns a new descriptor owned by this function.
    let fd = unsafe { libc::openat(directory.as_raw_fd(), name.as_ptr(), flags) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { File::from_raw_fd(fd) })
}

fn open_under(home: &Path, relative: &Path) -> io::Result<File> {
    let mut directory = File::open(home)?;
    for part in [".claude", "projects"] {
        directory = open_at(&directory, part.as_ref(), true)?;
    }
    let mut parts = relative.components().peekable();
    while let Some(Component::Normal(name)) = parts.next() {
        let child = open_at(&directory, name, parts.peek().is_some())?;
        if parts.peek().is_none() {
            return Ok(child);
        }
        directory = child;
    }
    Err(io::Error::from(io::ErrorKind::InvalidInput))
}

fn known_id(text: &str) -> bool {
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

fn tool_results(line: &Value) -> impl Iterator<Item = &Value> {
    line["message"]["content"].as_array().into_iter().flatten().filter(|b| {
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
        let Some(at) = line["timestamp"].as_str().and_then(|at| DateTime::parse_from_rfc3339(at).ok()).map(|at| at.to_utc())
            .filter(|at| *at >= since) else { continue };
        for block in tool_results(&line).filter(|b| b["is_error"] != true) {
            let content = text(&block["content"]);
            for output in content.lines() {
                let Ok(Value::Object(value)) = serde_json::from_str::<Value>(output.trim()) else { continue };
                if value.len() == 1 && let Some(code) = value.get("link_code").and_then(Value::as_str).filter(|s| s.len() == 35) {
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
}

impl Entry {
    fn json(self, position: Position, full: bool) -> Value {
        let size = self.text.len();
        let end = if full { size } else { self.text.floor_char_boundary(size.min(PREVIEW)) };
        json!({ "id": position.encode(), "at": self.at, "kind": self.kind, "text": &self.text[..end],
            "truncated": end < size, "size": size, "tool": self.tool, "tool_id": self.tool_id, "error": self.error })
    }
}

fn entries(line: &Value) -> Vec<(usize, Entry)> {
    let prompt = match line["type"].as_str() {
        Some("user") => true,
        Some("assistant") => false,
        _ => return vec![],
    };
    let at = line["timestamp"].as_str().map(str::to_owned);
    let content = &line["message"]["content"];
    let map = |block: &Value| {
        let mut entry = Entry { at: at.clone(), kind: if prompt { "prompt" } else { "text" }, text: String::new(), tool: None, tool_id: None, error: false };
        match block["type"].as_str() {
            Some("thinking") if !prompt => {
                entry.kind = "thinking";
                entry.text = text(&block["thinking"]);
                if entry.text.trim().is_empty() { return None; }
            }
            Some("tool_use") if !prompt => {
                entry.kind = "call";
                entry.tool = block["name"].as_str().map(str::to_owned);
                entry.tool_id = block["id"].as_str().map(str::to_owned);
                entry.text = match entry.tool.as_deref() {
                    Some("Bash" | "bash" | "shell") if block["input"]["command"].is_string() => text(&block["input"]["command"]),
                    _ => block["input"].to_string(),
                };
            }
            Some("tool_result") if prompt => {
                entry.kind = "result";
                entry.tool_id = block["tool_use_id"].as_str().map(str::to_owned);
                entry.error = block["is_error"] == true;
                entry.text = text(&block["content"]);
            }
            Some("text") if !prompt || line["isMeta"] != true => entry.text = text(&block["text"]),
            _ => return None,
        }
        Some(entry)
    };
    if let Some(body) = content.as_str() && (!prompt || line["isMeta"] != true) {
        return vec![(0, Entry { kind: if prompt { "prompt" } else { "text" }, at, text: body.into(), tool: None, tool_id: None, error: false })];
    }
    content.as_array().into_iter().flatten().enumerate().filter_map(|(i, b)| map(b).map(|entry| (i, entry))).collect()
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

pub(crate) fn read(file: &mut File, before: Option<&str>, after: Option<&str>, limit: usize) -> Res<Value> {
    let end = complete_end(file).map_err(read_failed)?;
    let tail = Position { offset: end, block: 0 };
    let mut data = Vec::new();
    let mut newer = tail;
    if let Some(after) = after {
        let mut pos = Position::parse(after)?;
        check_position(file, pos, end)?;
        'forward: while pos.offset < end {
            let (next, line) = line_at(file, pos.offset, end).map_err(read_failed)?;
            for (block, entry) in entries(&line).into_iter().filter(|(block, _)| *block >= pos.block) {
                let at = Position { offset: pos.offset, block };
                data.push((at, entry.json(at, false)));
                if data.len() == limit {
                    newer = Position { block: block + 1, ..at };
                    break 'forward;
                }
            }
            pos = Position { offset: next, block: 0 };
        }
    } else {
        let mut pos = before.map(Position::parse).transpose()?.unwrap_or(tail);
        check_position(file, pos, end)?;
        if before.is_some() {
            newer = pos;
        }
        if pos.offset < end && pos.block > 0 {
            let (_, line) = line_at(file, pos.offset, end).map_err(read_failed)?;
            data.extend(entries(&line).into_iter().rev().filter(|(block, _)| *block < pos.block).take(limit)
                .map(|(block, entry)| {
                    let at = Position { offset: pos.offset, block };
                    (at, entry.json(at, false))
                }));
        }
        while pos.offset > 0 && data.len() < limit {
            let start = previous_line(file, pos.offset).map_err(read_failed)?;
            let (_, line) = line_at(file, start, pos.offset).map_err(read_failed)?;
            data.extend(entries(&line).into_iter().rev().take(limit - data.len()).map(|(block, entry)| {
                let at = Position { offset: start, block };
                (at, entry.json(at, false))
            }));
            pos.offset = start;
        }
        data.reverse();
    }
    let older = data.first().map(|(position, _)| *position).filter(|p| *p != Position::default()).map(Position::encode);
    let data: Vec<_> = data.into_iter().map(|(_, entry)| entry).collect();
    Ok(json!({ "data": data, "older": older, "newer": newer.encode() }))
}

pub(crate) fn entry(file: &mut File, id: &str) -> Res<Value> {
    let pos = Position::parse(id)?;
    let end = complete_end(file).map_err(read_failed)?;
    check_position(file, pos, end)?;
    let (_, line) = line_at(file, pos.offset, end).map_err(read_failed)?;
    entries(&line).into_iter().find(|(block, _)| *block == pos.block).map(|(_, entry)| entry.json(pos, true))
        .ok_or_else(|| not_found("Transcript entry"))
}
