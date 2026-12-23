//! Logs that a program writes as JSON lines and only appends to. Offsets refer to complete lines.

use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};
use std::ops::ControlFlow;
use std::os::unix::fs::FileExt;

use chrono::{DateTime, Utc};
use serde_json::Value;

use super::{Direction, Entry, Log, Walked, invalid_cursor};
use crate::error::{Error, Res, not_found};

const MAX_LINE: u64 = 16 * 1024 * 1024;
const WALK_BYTES: u64 = 8 * 1024 * 1024;

/// The entries of a line, each with its place in the line. The places only go up.
pub(super) type Entries = fn(&Value) -> Vec<(usize, Entry)>;

pub(super) struct Lines {
    pub file: File,
    /// Where the log starts in the file. A program can put copied records before it.
    pub start: u64,
    pub entries: Entries,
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
        parse().ok_or_else(invalid_cursor)
    }

    fn encode(self) -> String {
        format!("{}:{}", self.offset, self.block)
    }
}

impl Lines {
    fn check(&mut self, position: Position, end: u64) -> Res<Position> {
        if position.offset < self.start {
            return Err(invalid_cursor());
        }
        if position.offset > end {
            return Err(Error::new("CONFLICT", "The log changed. Reload its latest entries."));
        }
        if position.offset > 0 {
            self.file.seek(SeekFrom::Start(position.offset - 1)).map_err(read_failed)?;
            let mut byte = [0];
            self.file.read_exact(&mut byte).map_err(read_failed)?;
            if byte != [b'\n'] {
                return Err(invalid_cursor());
            }
        }
        Ok(position)
    }

    /// The entries of the line at an offset, and where the next line starts.
    fn line(&mut self, offset: u64, end: u64) -> Res<(u64, Vec<(usize, Entry)>)> {
        let (next, line) = line_at(&mut self.file, offset, end).map_err(read_failed)?;
        let mut entries = (self.entries)(&line);
        for (block, entry) in &mut entries {
            entry.id = Position { offset, block: *block }.encode();
        }
        Ok((next, entries))
    }
}

impl Log for Lines {
    fn walk(&mut self, from: Option<&str>, direction: Direction, visit: &mut dyn FnMut(Entry) -> ControlFlow<()>) -> Res<Walked> {
        let end = complete_end(&mut self.file).map_err(read_failed)?;
        let tail = Position { offset: end, block: 0 };
        let head = Position { offset: self.start, block: 0 };
        let start = match from {
            Some(cursor) => self.check(Position::parse(cursor)?, end)?,
            None if direction == Direction::Older => tail,
            None => head,
        };
        let mut at = start;
        let stopped = |to: Position, end| Ok(Walked { from: start.encode(), to: to.encode(), end });
        if direction == Direction::Newer {
            while at.offset < end && at.offset - start.offset < WALK_BYTES {
                let (next, entries) = self.line(at.offset, end)?;
                for (block, entry) in entries.into_iter().filter(|(block, _)| *block >= at.block) {
                    if visit(entry).is_break() {
                        return stopped(Position { block: block + 1, ..at }, false);
                    }
                }
                at = Position { offset: next, block: 0 };
            }
            return stopped(at, at.offset >= end);
        }
        if at.offset < end && at.block > 0 {
            let (_, entries) = self.line(at.offset, end)?;
            for (block, entry) in entries.into_iter().rev().filter(|(block, _)| *block < at.block) {
                if visit(entry).is_break() {
                    let to = Position { block, ..at };
                    return stopped(to, to == head);
                }
            }
        }
        at.block = 0;
        while at.offset > head.offset && start.offset - at.offset < WALK_BYTES {
            let offset = previous_line(&mut self.file, at.offset).map_err(read_failed)?;
            for (block, entry) in self.line(offset, at.offset)?.1.into_iter().rev() {
                if visit(entry).is_break() {
                    let to = Position { offset, block };
                    return stopped(to, to == head);
                }
            }
            at.offset = offset;
        }
        stopped(at, at.offset <= head.offset)
    }

    fn entry(&mut self, id: &str) -> Res<Entry> {
        let end = complete_end(&mut self.file).map_err(read_failed)?;
        let position = self.check(Position::parse(id)?, end)?;
        self.line(position.offset, end)?.1.into_iter().find(|(block, _)| *block == position.block)
            .map(|(_, entry)| entry).ok_or_else(|| not_found("Log entry"))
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
    if start == end {
        return Ok((end, Value::Null));
    }
    file.seek(SeekFrom::Start(start))?;
    let mut reader = BufReader::new(file.take(end - start));
    let mut bytes = Vec::new();
    let count = reader.by_ref().take(MAX_LINE + 1).read_until(b'\n', &mut bytes)? as u64;
    if count == 0 {
        return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
    }
    if bytes.last() == Some(&b'\n') && count <= MAX_LINE {
        return Ok((start + count, serde_json::from_slice(&bytes).unwrap_or(Value::Null)));
    }
    Ok((start + count + reader.skip_until(b'\n')? as u64, Value::Null))
}

fn read_failed(_: io::Error) -> Error {
    Error::new("CONFLICT", "The log could not be read. Reload its latest entries.")
}

pub(super) fn timestamp(line: &Value) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(line["timestamp"].as_str()?).ok().map(|at| at.to_utc())
}

/// Read new complete records up to the current file size. Keep the offset of a
/// partial last record so that it can be retried on the next pass.
pub(super) fn read_appended(file: &mut File, offset: &mut u64, mut visit: impl FnMut(Value)) -> io::Result<()> {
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

/// Where the first record is that a test accepts.
pub(super) fn place(file: &mut File, test: impl Fn(&Value) -> bool) -> Option<u64> {
    let (mut offset, end) = (0, complete_end(file).ok()?);
    while offset < end {
        let (next, line) = line_at(file, offset, end).ok()?;
        if test(&line) {
            return Some(offset);
        }
        offset = next;
    }
    None
}

/// The first record, if it is not extremely long.
pub(super) fn first(file: &mut File) -> Option<Value> {
    file.seek(SeekFrom::Start(0)).ok()?;
    let mut bytes = Vec::new();
    BufReader::new(file.take(1024 * 1024)).read_until(b'\n', &mut bytes).ok()?;
    serde_json::from_slice(&bytes).ok()
}

pub(super) fn first_timestamp(file: &mut File) -> Option<DateTime<Utc>> {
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
