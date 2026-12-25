//! The log of an OpenCode session, read from the local service each time.
//!
//! A message changes while the model writes it and while its tools run. A cursor never
//! goes past something that can still change, so that a reader who follows a log misses
//! nothing. The parts of a message come first and then the results, in the order in
//! which they ended.

use std::ops::ControlFlow;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{DateTime, Utc};
use serde_json::{Value, json};

use super::busy;
use crate::error::{Error, Res, not_found};
use crate::programs::shell::reads_lalia;
use crate::programs::{Counted, Direction, Entry, Log, Tokens, Walked, invalid_cursor, known_id, millis};

/// The place of the first result in a message. No message has so many parts.
const RESULTS: usize = 100_000;
/// The place after everything in a message.
const END: usize = 2 * RESULTS;
const PAGE: usize = 40;
const WALK_MESSAGES: usize = 1000;

/// Ask the service for a path. An error has the HTTP status, if there was an answer.
pub(super) type Get = Box<dyn Fn(&str) -> Result<Value, Option<u16>>>;

pub(super) struct Messages {
    pub get: Get,
    pub session: String,
    /// When the service started. It does not continue what was open before.
    pub started: DateTime<Utc>,
}

/// A place in the log: in this message, before the entry with this number.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Position {
    message: String,
    block: usize,
}

impl Position {
    /// Before the first message of any log.
    fn start() -> Self {
        Self { message: "start".into(), block: 0 }
    }

    fn is_start(&self) -> bool {
        *self == Self::start()
    }

    fn parse(text: &str) -> Res<Self> {
        let (message, block) = text.split_once(':').ok_or_else(invalid_cursor)?;
        let position = Self { message: message.into(), block: block.parse().map_err(|_| invalid_cursor())? };
        let known = message.starts_with("msg_") && known_id(message) && position.block <= END;
        if known || position.is_start() { Ok(position) } else { Err(invalid_cursor()) }
    }

    fn encode(&self) -> String {
        format!("{}:{}", self.message, self.block)
    }
}

/// What a message shows. Entries from `until` on can still change.
struct Shown {
    entries: Vec<(usize, Entry)>,
    until: usize,
}

pub(super) fn no_answer() -> Error {
    Error::new("CONFLICT", "The local OpenCode service does not answer, so Lalia cannot read the log now.")
}

fn id(message: &Value) -> Res<String> {
    message["id"].as_str().filter(|id| known_id(id)).map(str::to_owned).ok_or_else(no_answer)
}

impl Messages {
    fn message(&self, id: &str) -> Res<Value> {
        let mut answer = (self.get)(&format!("/api/session/{}/message/{id}", self.session)).map_err(|status| match status {
            Some(404) => Error::new("CONFLICT", "The log changed. Reload its latest entries."),
            _ => no_answer(),
        })?;
        Ok(answer["data"].take())
    }

    /// The messages next to another one, or at one end of the log. The nearest is first.
    fn beside(&self, message: Option<&str>, direction: Direction) -> Res<Vec<Value>> {
        let order = if direction == Direction::Newer { "asc" } else { "desc" };
        // An answer has cursors only for its own ends, but this text works for any message.
        let from = match message {
            Some(id) => format!("cursor={}", URL_SAFE_NO_PAD.encode(json!({ "id": id, "order": order, "direction": "next" }).to_string())),
            None => format!("order={order}"),
        };
        let mut answer = (self.get)(&format!("/api/session/{}/message?limit={PAGE}&{from}", self.session)).map_err(|_| no_answer())?;
        match answer["data"].take() {
            Value::Array(messages) => Ok(messages),
            _ => Err(no_answer()),
        }
    }

    /// Show a message that can still change only as far as it is finished. It is not always the
    /// last one: a person can run a command while the model writes.
    fn show(&self, message: &Value) -> Res<Shown> {
        let created = millis(&message["time"]["created"]);
        // The service left everything open that it did not finish before it stopped.
        let unfinished = message["time"]["completed"].is_null() && created.is_none_or(|at| at >= self.started);
        match message["type"].as_str() {
            Some("shell") => return Ok(show(message, unfinished)),
            Some("assistant") if unfinished => {}
            _ => return Ok(show(message, false)),
        }
        let session = (self.get)(&format!("/api/session/{}", self.session)).map_err(|_| no_answer())?;
        let turn = &session["data"];
        if busy(turn) && created.is_none_or(|at| millis(&turn["time"]["busy"]).is_none_or(|start| at >= start)) {
            return Ok(show(message, true));
        }
        // The turn ended, perhaps after this message was read. A new turn never continues it.
        Ok(show(&self.message(&id(message)?)?, false))
    }

    /// Add the tokens of the answers and of the summaries that the program made. The numbers of
    /// a message are there when it is finished.
    pub fn count(&self, counted: &mut Counted) -> Res<()> {
        let mut at = counted.after.clone();
        // The program can remove a message. Then there is nothing after it, and the count starts again.
        if let Some(id) = &at && (self.get)(&format!("/api/session/{}/message/{id}", self.session)).is_err_and(|status| status == Some(404)) {
            at = None;
        }
        let (mut open, mut finished) = (false, false);
        loop {
            let page = self.beside(at.as_deref(), Direction::Newer)?;
            for message in &page {
                let id = id(message)?;
                let created = millis(&message["time"]["created"]);
                let running = match message["type"].as_str() {
                    Some("assistant") => message["time"]["completed"].is_null(),
                    Some("compaction") => message["status"] == "running",
                    _ => {
                        if !open {
                            counted.after = Some(id.clone());
                        }
                        at = Some(id);
                        continue;
                    }
                };
                at = Some(id.clone());
                // A later answer shows that the program does not continue an open one.
                open = running && created.is_none_or(|at| at >= self.started);
                if open {
                    continue;
                }
                counted.after = Some(id.clone());
                finished = true;
                let number = |value: &Value| value.as_f64().unwrap_or(0.0).max(0.0) as i64;
                let tokens = &message["tokens"];
                let tokens = Tokens {
                    input: number(&tokens["input"]) + number(&tokens["cache"]["write"]),
                    output: number(&tokens["output"]) + number(&tokens["reasoning"]),
                    cached: number(&tokens["cache"]["read"]),
                };
                if tokens != Tokens::default() && let Some(created) = created {
                    counted.has_numbers = true;
                    if !copied(&id) {
                        counted.answers.insert(id, (created, tokens));
                    }
                }
            }
            if page.len() < PAGE {
                // The first answer of a session can still be open.
                counted.has_numbers |= !finished && counted.answers.is_empty();
                return Ok(());
            }
        }
    }

    fn newer(&self, from: Position, visit: &mut dyn FnMut(Entry) -> ControlFlow<()>) -> Res<Walked> {
        let mut at = from.clone();
        let mut messages = Vec::new();
        if !from.is_start() {
            messages.push(self.message(&from.message)?);
        }
        let mut seen = 0;
        loop {
            let page = self.beside(Some(&at.message).filter(|_| !at.is_start()).map(String::as_str), Direction::Newer)?;
            let end = page.len() < PAGE;
            messages.extend(page);
            seen += messages.len();
            for message in messages.drain(..) {
                let id = id(&message)?;
                let start = if id == from.message { from.block } else { 0 };
                let shown = self.show(&message)?;
                for (block, entry) in shown.entries {
                    if (start..shown.until).contains(&block) && visit(entry).is_break() {
                        return Ok(Walked { from: from.encode(), to: Position { message: id, block: block + 1 }.encode(), end: false });
                    }
                }
                at = Position { message: id, block: shown.until.max(start) };
                // A reader comes back to this message, so what follows has to wait.
                if shown.until < END {
                    return Ok(Walked { from: from.encode(), to: at.encode(), end: true });
                }
            }
            if end || seen >= WALK_MESSAGES {
                return Ok(Walked { from: from.encode(), to: at.encode(), end });
            }
        }
    }

    fn older(&self, from: Option<Position>, visit: &mut dyn FnMut(Entry) -> ControlFlow<()>) -> Res<Walked> {
        let (page, mut end) = match &from {
            Some(from) if from.is_start() => (vec![], true),
            Some(from) => (vec![self.message(&from.message)?], false),
            None => {
                let page = self.beside(None, Direction::Older)?;
                let end = page.len() < PAGE;
                (page, end)
            }
        };
        let mut messages = page.iter().map(|message| Ok((id(message)?, self.show(message)?))).collect::<Res<Vec<_>>>()?;
        let mut start = from;
        if start.is_none() {
            // The end of the log for a reader is the first message that can still change.
            let open = messages.iter().rposition(|(_, shown)| shown.until < END).unwrap_or(0);
            messages.drain(..open);
            start = messages.first().map(|(message, shown)| Position { message: message.clone(), block: shown.until });
        }
        let start = start.unwrap_or_else(Position::start);
        let mut at = start.clone();
        let mut seen = 0;
        loop {
            seen += messages.len();
            for (id, shown) in messages.drain(..) {
                let until = shown.until.min(if id == start.message { start.block } else { END });
                for (block, entry) in shown.entries.into_iter().rev() {
                    if block < until && visit(entry).is_break() {
                        return Ok(Walked { from: start.encode(), to: Position { message: id, block }.encode(), end: false });
                    }
                }
                at = Position { message: id, block: 0 };
            }
            if end || seen >= WALK_MESSAGES {
                return Ok(Walked { from: start.encode(), to: at.encode(), end });
            }
            let page = self.beside(Some(&at.message), Direction::Older)?;
            end = page.len() < PAGE;
            messages = page.iter().map(|message| Ok((id(message)?, self.show(message)?))).collect::<Res<Vec<_>>>()?;
        }
    }
}

impl Log for Messages {
    fn walk(&mut self, from: Option<&str>, direction: Direction, visit: &mut dyn FnMut(Entry) -> ControlFlow<()>) -> Res<Walked> {
        let from = from.map(Position::parse).transpose()?;
        match direction {
            Direction::Newer => self.newer(from.unwrap_or_else(Position::start), visit),
            Direction::Older => self.older(from, visit),
        }
    }

    fn entry(&mut self, id: &str) -> Res<Entry> {
        let position = Position::parse(id)?;
        if position.is_start() {
            return Err(not_found("Log entry"));
        }
        let shown = self.show(&self.message(&position.message)?)?;
        if position.block >= shown.until {
            return Err(Error::new("CONFLICT", "This entry is not finished yet. Try again later."));
        }
        shown.entries.into_iter().find(|(block, _)| *block == position.block).map(|(_, entry)| entry).ok_or_else(|| not_found("Log entry"))
    }
}

/// A fork gives each copied message a new ID with the number of the old one at the end.
fn copied(id: &str) -> bool {
    id.strip_prefix("msg_").and_then(|id| id.rsplit_once('_'))
        .is_some_and(|(_, number)| !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit()))
}

/// Whether the program cut a result. Only `grep` cuts lines and does not say it.
fn cut(tool: &Value, state: &Value, text: &str) -> bool {
    state["metadata"]["truncated"] == true || tool == "grep" && text.lines().any(|line| line.ends_with("..."))
}

fn background_notice(message: &Value, text: &str) -> Option<String> {
    let text = text.trim();
    let (kind, rest) = text.strip_prefix("<background-result kind=\"")?.split_once('"')?;
    let (subject, source) = match kind {
        "shell" => ("Background command", "shell"),
        "subagent" => ("Background subagent", "subagent"),
        "codemode" => ("Background script", "codemode"),
        "image" => ("Background image generation", "generate_image"),
        "video" => ("Background video generation", "generate_video"),
        _ => ("Background work", kind),
    };
    let metadata = &message["metadata"];
    if metadata["source"] != source {
        return None;
    }
    let (_, rest) = rest.split_once(" state=\"")?;
    let (state, rest) = rest.split_once('"')?;
    let status = match state {
        "error" => "failed",
        "cancelled" => "was cancelled",
        "running" => "is still running",
        "completed" if metadata["timeout"] == true => "timed out",
        "completed" if metadata["killed"] == true => "was stopped",
        "completed" if metadata["signal"].is_string() || metadata["exit"].as_i64().is_some_and(|exit| exit != 0) => "failed",
        "completed" => "finished",
        _ => return None,
    };
    let rest = rest.strip_suffix("\n</background-result>")?;
    let title = format!("{subject} {status}");
    if let Some(output) = rest.strip_prefix(">\n") {
        Some(format!("{title}\n{output}"))
    } else {
        let (attribute, value) = rest.split_once("=\"")?;
        // The last attribute is not escaped. Use its exact copy when available,
        // even if the value itself contains the sequence that ends the opening tag.
        let (value, output) = message["description"].as_str()
            .and_then(|description| Some((description, value.strip_prefix(description)?.strip_prefix("\">\n")?)))
            .or_else(|| value.split_once("\">\n"))?;
        match attribute {
            " command" => Some(format!("{title}\n{value}\n\n{output}")),
            " description" => Some(format!("{title}\n{output}")),
            _ => None,
        }
    }
}

/// The entries of a message. If it is open, the model still writes it or its tools run.
fn show(message: &Value, open: bool) -> Shown {
    let time = &message["time"];
    let at = millis(&time["created"]);
    let mut entries = Vec::new();
    let mut until = END;
    match message["type"].as_str() {
        Some("user" | "synthetic") => if let Some(text) = message["text"].as_str().filter(|text| !text.trim().is_empty()) {
            let notice = (message["type"] == "synthetic").then(|| background_notice(message, text)).flatten();
            let (kind, text) = notice.map_or_else(|| ("prompt", text.to_owned()), |text| ("notice", text));
            entries.push((0, Entry { others: message["metadata"]["source"] == "subagent", ..Entry::new(at, kind, text) }));
        },
        Some("assistant") => {
            let parts = message["content"].as_array().map(Vec::as_slice).unwrap_or_default();
            let written = !open || !time["streamed"].is_null();
            let mut results = Vec::new();
            for (index, part) in parts.iter().enumerate() {
                let state = &part["state"];
                // The model can write several parts at the same time, so a later part proves nothing.
                let finished = written || if part["type"] == "tool" { state["status"] != "streaming" } else { !part["time"]["completed"].is_null() };
                if !finished {
                    until = until.min(index);
                }
                match part["type"].as_str() {
                    Some(kind @ ("text" | "reasoning")) => if let Some(text) = part["text"].as_str().filter(|text| !text.trim().is_empty()) {
                        entries.push((index, Entry::new(at, if kind == "text" { "text" } else { "thinking" }, text.to_owned())));
                    },
                    Some("tool") => {
                        let tool_id = part["id"].as_str().map(str::to_owned);
                        let mut call = call(part["name"].as_str().unwrap_or_default(), &state["input"]);
                        call.at = millis(&part["time"]["created"]).or(at);
                        call.tool_id = tool_id.clone();
                        entries.push((index, call));
                        if let Some((text, failed)) = result(state) {
                            let ended = millis(&part["time"]["completed"]);
                            let mut result = Entry::new(ended.or(at), "result", text);
                            result.tool_id = tool_id;
                            result.error = failed;
                            result.clipped = cut(&part["name"], state, &result.text);
                            results.push((ended.is_none(), ended, result));
                        }
                    }
                    _ => {}
                }
            }
            // A result that ends later always comes after the results before it.
            results.sort_by_key(|(unknown, ended, _)| (*unknown, *ended));
            if open {
                until = until.min(if written { RESULTS + results.len() } else { parts.len() });
            }
            entries.extend(results.into_iter().enumerate().map(|(rank, (_, _, result))| (RESULTS + rank, result)));
        }
        // A command that a person ran in the session. The agent goes on while it runs, and it
        // can run for hours. So the log goes on too, and a reader who follows gets no result.
        Some("shell") => {
            let mut call = call("shell", message);
            call.at = at;
            call.tool_id = message["shellID"].as_str().map(str::to_owned);
            let tool_id = call.tool_id.clone();
            entries.push((0, call));
            let (output, ended) = (&message["output"], millis(&time["completed"]));
            if !open && let Some(text) = output["output"].as_str() {
                let mut result = Entry::new(ended, "result", text.to_owned());
                result.tool_id = tool_id;
                result.error = message["exit"].as_i64().is_some_and(|code| code != 0) || matches!(message["status"].as_str(), Some("timeout" | "killed"));
                result.clipped = output["size"].as_u64().is_some_and(|size| size > text.len() as u64) || ended.is_none();
                entries.push((RESULTS, result));
            }
        }
        _ => {}
    }
    let copied = message["id"].as_str().is_some_and(copied);
    for (block, entry) in &mut entries {
        entry.copied = copied;
        entry.id = Position { message: message["id"].as_str().unwrap_or_default().into(), block: *block }.encode();
    }
    Shown { entries, until }
}

fn call(tool: &str, input: &Value) -> Entry {
    let command = input["command"].as_str().filter(|_| matches!(tool, "shell" | "bash")).map(str::to_owned);
    let text = command.clone().unwrap_or_else(|| input.as_str().map_or_else(|| input.to_string(), str::to_owned));
    let others = matches!(tool, "subagent" | "task") || command.as_deref().is_some_and(reads_lalia);
    Entry { tool: Some(tool.to_owned()), command, others, ..Entry::new(None, "call", text) }
}

fn result(state: &Value) -> Option<(String, bool)> {
    let failed = match state["status"].as_str()? {
        "completed" => false,
        "error" => true,
        _ => return None,
    };
    let mut text = state["content"].as_array().into_iter().flatten().filter_map(|part| part["text"].as_str()).collect::<Vec<_>>().join("\n");
    if text.is_empty() && failed {
        text = state["error"]["message"].as_str().unwrap_or("The tool failed.").to_owned();
    }
    Some((text, failed))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::Args;
    use crate::transcripts::{self, Outline, Repeats};
    use std::sync::{Arc, Mutex};

    /// A service with one session: whether it works, and its messages.
    fn log(world: &Arc<Mutex<(bool, Vec<Value>)>>) -> Messages {
        let world = world.clone();
        let get = move |path: &str| {
            let world = world.lock().unwrap();
            let path = path.strip_prefix("/api/session/ses_demo").unwrap();
            if path.is_empty() {
                return Ok(json!({ "data": { "time": { "idle": 1, "busy": if world.0 { 2 } else { 0 } } } }));
            }
            let position = |id: &str| world.1.iter().position(|message| message["id"] == id);
            if let Some(id) = path.strip_prefix("/message/") {
                return position(id).map(|index| json!({ "data": world.1[index] })).ok_or(Some(404));
            }
            let from = path.strip_prefix("/message?limit=40&").unwrap();
            let (order, id) = match from.strip_prefix("cursor=") {
                Some(cursor) => {
                    let cursor: Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(cursor).unwrap()).unwrap();
                    (cursor["order"].as_str().unwrap().to_owned(), cursor["id"].as_str().map(str::to_owned))
                }
                None => (from.strip_prefix("order=").unwrap().to_owned(), None),
            };
            let mut data = world.1.clone();
            if order == "desc" { data.reverse(); }
            // After a message that is gone, the service has nothing.
            let skip = id.map_or(0, |id| data.iter().position(|message| message["id"] == *id).map_or(data.len(), |index| index + 1));
            Ok(json!({ "data": data.into_iter().skip(skip).take(PAGE).collect::<Vec<_>>() }))
        };
        Messages { get: Box::new(get), session: "ses_demo".into(), started: DateTime::default() }
    }

    fn user(number: usize) -> Value {
        json!({ "id": format!("msg_{number}"), "type": "user", "text": format!("prompt {number}"), "time": { "created": number } })
    }

    fn read(log: &mut Messages, from: Option<&str>, direction: Direction, limit: usize) -> (Vec<String>, Walked) {
        let mut texts = Vec::new();
        let walked = log.walk(from, direction, &mut |entry| {
            texts.push(entry.text);
            if texts.len() == limit { ControlFlow::Break(()) } else { ControlFlow::Continue(()) }
        }).unwrap();
        (texts, walked)
    }

    #[test]
    fn a_reader_who_follows_gets_each_entry_once_when_it_is_finished() {
        let world = Arc::new(Mutex::new((true, vec![user(1)])));
        let mut log = log(&world);
        let tool = |id: &str, status: &str, completed: Value| json!({ "type": "tool", "id": id, "name": "shell",
            "state": { "status": status, "input": { "command": format!("run {id}") }, "content": [{ "type": "text", "text": format!("did {id}") }] },
            "time": { "created": 5, "completed": completed } });
        let step = |time: Value, content: &[Value]| json!({ "id": "msg_2", "type": "assistant", "time": time, "content": content });
        let text = |text: &str| json!({ "type": "text", "text": text });
        let thought = |text: &str, completed: Value| json!({ "type": "reasoning", "text": text, "time": { "created": 4, "completed": completed } });
        let (texts, walked) = read(&mut log, None, Direction::Older, 9);
        assert_eq!((texts, walked.end), (vec!["prompt 1".to_owned()], true));
        let mut cursor = walked.from;
        let mut follow = |working: bool, step: Value| {
            let mut state = world.lock().unwrap();
            state.0 = working;
            state.1.truncate(1);
            state.1.push(step);
            drop(state);
            let (texts, walked) = read(&mut log, Some(&cursor), Direction::Newer, 9);
            // The tail of the log is the same place.
            assert_eq!(read(&mut log, None, Direction::Older, 1).1.from, walked.to);
            cursor = walked.to;
            texts
        };
        let none = Value::Null;
        assert!(follow(true, step(json!({ "created": 3 }), &[thought("Th", none.clone())])).is_empty(), "the model still writes it");
        assert!(follow(true, step(json!({ "created": 3 }), &[thought("Thi", none.clone()), text("Hel")])).is_empty(), "it writes both");
        assert_eq!(follow(true, step(json!({ "created": 3 }), &[thought("Think", json!(5)), text("Hell"), tool("a", "running", none.clone())])), ["Think"]);
        let two = |a, a_at, b, b_at| step(json!({ "created": 3, "streamed": 6 }), &[thought("Think", json!(5)), text("Hello"), tool("a", a, a_at), tool("b", b, b_at)]);
        assert_eq!(follow(true, two("running", none.clone(), "running", none.clone())), ["Hello", "run a", "run b"], "a running call is visible");
        assert_eq!(follow(true, two("running", none.clone(), "completed", json!(7))), ["did b"]);
        assert!(follow(true, two("running", none.clone(), "completed", json!(7))).is_empty());
        assert_eq!(follow(true, two("error", json!(8), "completed", json!(7))), ["did a"], "the first call ended last");
        assert!(follow(false, two("error", json!(8), "completed", json!(7))).is_empty(), "the turn ended without an end of the message");
    }

    #[test]
    fn nothing_after_an_open_message_is_shown_and_no_id_gives_unfinished_text() {
        let step = |content: Value, time: Value| json!({ "id": "msg_2", "type": "assistant", "time": time, "content": [{ "type": "text", "text": "Done before" }, content] });
        let shell = |completed: Value| json!({ "id": "msg_3", "type": "shell", "shellID": "one", "command": "ls", "time": { "created": 6, "completed": completed }, "output": { "output": "a file", "size": 6 } });
        let running = json!({ "type": "tool", "id": "a", "name": "shell", "state": { "status": "running", "input": { "command": "make" } }, "time": { "created": 5 } });
        let ended = json!({ "type": "tool", "id": "a", "name": "shell", "state": { "status": "completed", "input": { "command": "make" }, "content": [{ "type": "text", "text": "made" }] }, "time": { "created": 5, "completed": 8 } });
        let world = Arc::new(Mutex::new((true, vec![user(1), step(running, json!({ "created": 3, "streamed": 5 })), shell(json!(7))])));
        let mut log = log(&world);
        let (texts, walked) = read(&mut log, Some("msg_1:200000"), Direction::Newer, 9);
        assert_eq!((texts, walked.end), (vec!["Done before".to_owned(), "make".to_owned()], true));
        let (texts, tail) = read(&mut log, None, Direction::Older, 9);
        assert_eq!((texts, &tail.from), (vec!["make".to_owned(), "Done before".to_owned(), "prompt 1".to_owned()], &walked.to));
        world.lock().unwrap().1[1] = step(ended, json!({ "created": 3, "streamed": 5, "completed": 9 }));
        assert_eq!(read(&mut log, Some(&walked.to), Direction::Newer, 9).0, ["made", "ls", "a file"]);

        world.lock().unwrap().1[1] = step(json!({ "type": "text", "text": "the code is lp_abc" }), json!({ "created": 3 }));
        assert!(read(&mut log, Some("msg_2:5"), Direction::Older, 9).0.iter().all(|text| text == "prompt 1"));
        assert_eq!(log.entry("msg_2:1").err().unwrap().code, "CONFLICT");
        assert_eq!(read(&mut log, Some("msg_1:200000"), Direction::Newer, 9).0, Vec::<String>::new());
        log.started = DateTime::from_timestamp_millis(4).unwrap();
        assert_eq!(log.entry("msg_2:1").unwrap().text, "the code is lp_abc", "the service stopped, so nothing continues it");
        world.lock().unwrap().1.push(shell(Value::Null));
        world.lock().unwrap().1[3]["id"] = "msg_4".into();
        assert_eq!(read(&mut log, Some("msg_3:1"), Direction::Newer, 9).0, ["a file", "ls"], "the last command still runs");
        assert_eq!(log.entry("msg_4:100000").err().unwrap().code, "NOT_FOUND", "its output can end in the middle of a secret");
        let mut later = user(5);
        later["id"] = "msg_5".into();
        world.lock().unwrap().1.push(later);
        assert_eq!(read(&mut log, Some("msg_4:0"), Direction::Newer, 9).0, ["ls", "prompt 5"], "the agent goes on during a command of a person");
        assert_eq!(read(&mut log, None, Direction::Older, 2).0, ["prompt 5", "ls"]);
    }

    #[test]
    fn each_finished_answer_has_its_tokens() {
        let answer = |id: &str, at: i64, completed: Value, output: i64| json!({ "id": id, "type": "assistant", "time": { "created": at, "completed": completed }, "content": [],
            "tokens": if completed.is_null() { Value::Null } else { json!({ "input": 1, "output": output, "reasoning": 10, "cache": { "read": 1000, "write": 100 } }) } });
        let world = Arc::new(Mutex::new((true, vec![user(1), answer("msg_a", 2, Value::Null, 0)])));
        let log = log(&world);
        let mut counted = Counted::default();
        let mut count = || {
            log.count(&mut counted).unwrap();
            let mut sum = Tokens::default();
            counted.answers.values().for_each(|(_, tokens)| sum += *tokens);
            (counted.has_numbers, sum.input, sum.output, sum.cached, counted.after.clone().unwrap())
        };
        assert_eq!(count(), (true, 0, 0, 0, "msg_1".into()), "the first answer is still open");
        // A person can run a command while the answer is open.
        world.lock().unwrap().1.push(json!({ "id": "msg_c", "type": "shell", "time": { "created": 3 } }));
        assert_eq!(count(), (true, 0, 0, 0, "msg_1".into()));
        world.lock().unwrap().1[1] = answer("msg_a", 2, json!(4), 5);
        assert_eq!(count(), (true, 101, 15, 1000, "msg_c".into()));
        assert_eq!(count(), (true, 101, 15, 1000, "msg_c".into()));

        // More than a page, an answer that the program never finished, a summary and a copy of a fork.
        let mut more = (10..60).map(user).collect::<Vec<_>>();
        more.push(answer("msg_open", 61, Value::Null, 0));
        more.push(json!({ "id": "msg_s", "type": "compaction", "status": "completed", "time": { "created": 62 }, "tokens": { "input": 0, "output": 1, "reasoning": 0, "cache": { "read": 0, "write": 0 } } }));
        more.push(answer("msg_f_7", 1, json!(2), 900));
        world.lock().unwrap().1.extend(more);
        assert_eq!(count(), (true, 101, 16, 1000, "msg_f_7".into()));

        // The program removes the last messages, and the agent goes on. What it spent stays.
        world.lock().unwrap().1.truncate(2);
        world.lock().unwrap().1.push(answer("msg_b", 70, json!(71), 2));
        assert_eq!(count(), (true, 202, 28, 2000, "msg_b".into()));
    }

    #[test]
    fn only_the_report_of_a_subagent_is_of_another_agent() {
        let of = |message: Value| show(&message, false).entries.iter().map(|(_, entry)| entry.others).collect::<Vec<_>>();
        let synthetic = |source: &str| json!({ "id": "msg_1", "type": "synthetic", "text": "Done", "time": { "created": 1 }, "metadata": { "source": source } });
        assert_eq!((of(synthetic("subagent")), of(synthetic("shell"))), (vec![true], vec![false]));
        let tool = |name: &str, command: &str| json!({ "id": "msg_1", "type": "assistant", "time": { "created": 1, "completed": 2 }, "content": [
            { "type": "tool", "id": "a", "name": name, "time": { "created": 1 }, "state": { "status": "running", "input": { "command": command } } }] });
        assert_eq!((of(tool("shell", "lalia inbox list")), of(tool("shell", "cat a")), of(tool("subagent", ""))), (vec![true], vec![false], vec![true]));
    }

    #[test]
    fn background_results_are_single_notices_with_details() {
        let command = "printf 'seed -> \"bud\" > leaf'; cat <<'END'\n\">\nEND";
        let shell = |state: &str, extra: Value| {
            let mut metadata = json!({ "source": "shell", "state": state });
            metadata.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            json!({ "id": "msg_seed", "type": "synthetic", "description": command, "metadata": metadata, "time": { "created": 1 },
                "text": format!("<background-result kind=\"shell\" id=\"sh_seed\" state=\"{state}\" command=\"{command}\">\nA seed\n</background-result>\nA leaf\n</background-result>") })
        };
        for (state, extra, title) in [
            ("completed", json!({ "exit": 0 }), "finished"),
            ("completed", json!({ "exit": 1 }), "failed"),
            ("completed", json!({ "timeout": true }), "timed out"),
            ("error", json!({}), "failed"),
            ("cancelled", json!({}), "was cancelled"),
        ] {
            let entries = show(&shell(state, extra), false).entries;
            assert_eq!(entries.len(), 1);
            let entry = &entries[0].1;
            assert_eq!((entry.id.as_str(), entry.kind), ("msg_seed:0", "notice"));
            assert_eq!(entry.text, format!("Background command {title}\n{command}\n\nA seed\n</background-result>\nA leaf"));
        }
        let subagent = json!({ "id": "msg_leaf", "type": "synthetic", "description": "Check the \"leaves\"",
            "metadata": { "source": "subagent", "state": "completed" },
            "text": "<background-result kind=\"subagent\" sessionID=\"ses_leaf\" state=\"running\" description=\"Check the \"leaves\"\">\nThe leaves look fine.\n</background-result>" });
        let entries = show(&subagent, false).entries;
        assert_eq!(entries[0].1.kind, "notice");
        assert!(entries[0].1.others);
        assert_eq!(entries[0].1.text, "Background subagent is still running\nThe leaves look fine.");
        let script = json!({ "type": "synthetic", "metadata": { "source": "codemode", "state": "completed" },
            "text": "<background-result kind=\"codemode\" id=\"cm_seed\" state=\"completed\">\nPlanted.\n</background-result>" });
        assert_eq!(show(&script, false).entries[0].1.text, "Background script finished\nPlanted.");

        let mut quote = shell("completed", json!({}));
        let text = quote["text"].as_str().unwrap().to_owned();
        quote["type"] = json!("user");
        assert_eq!(show(&quote, false).entries[0].1.kind, "prompt");
        quote["type"] = json!("synthetic");
        quote["metadata"]["source"] = json!("subagent");
        let entries = show(&quote, false).entries;
        assert_eq!((entries[0].1.kind, entries[0].1.text.as_str()), ("prompt", text.as_str()));
    }

    #[test]
    fn a_secret_at_a_cut_is_hidden() {
        let tool = |name: &str, truncated: bool, output: &str| json!({ "type": "tool", "id": "a", "name": name, "time": { "created": 5, "completed": 6 },
            "state": { "status": "completed", "input": { "command": "ls" }, "metadata": { "truncated": truncated }, "content": [{ "type": "text", "text": output }] } });
        let world = Arc::new(Mutex::new((false, vec![json!({ "id": "msg_1", "type": "assistant", "time": { "created": 1, "completed": 9 }, "content": [
            tool("shell", true, "first lp_abcdefgh23456\n\n[part of line 1 of 1 cut (10 KB); full output saved to /tmp/x]\n\ngh23456789jkmn then more\nExit code: 1"),
            tool("grep", false, "notes.md:3: my lp_abcde...\nnotes.md:4: other"),
            tool("shell", false, "Installing packages...\nAll tests passed"),
        ] })])));
        let page = transcripts::read(&mut log(&world), &Outline { args: &Args::default(), username: "atlas-1", link_id: "link", hidden: None }).unwrap();
        let results = page["data"].as_array().unwrap().iter().filter(|entry| entry["kind"] == "result").collect::<Vec<_>>();
        assert!(results[..2].iter().all(|entry| entry["source_clipped"] == true));
        assert_eq!((&results[2]["source_clipped"], results[2]["text"].as_str().unwrap()), (&json!(false), "Installing packages...\nAll tests passed"));
        assert!(results[0]["text"].as_str().unwrap().starts_with("first [redacted]\n\n[part of line 1 of 1 cut (10 KB); full output saved to /tmp/x]\n\n[redacted] then more"), "{results:?}");
        assert!(results[1]["text"].as_str().unwrap().starts_with("notes.md:3: my [redacted]\nnotes.md:4:"), "{results:?}");
    }

    #[test]
    fn pages_go_in_both_directions_and_other_cursors_fail() {
        let world = Arc::new(Mutex::new((false, (1..=100).map(user).collect())));
        let mut log = log(&world);
        let (last, walked) = read(&mut log, None, Direction::Older, 45);
        assert_eq!((last.len(), last[0].as_str(), last[44].as_str(), walked.end), (45, "prompt 100", "prompt 56", false));
        let (rest, walked) = read(&mut log, Some(&walked.to), Direction::Older, 100);
        assert_eq!((rest.len(), rest[0].as_str(), walked.end), (55, "prompt 55", true));
        let (all, walked) = read(&mut log, Some(&walked.to), Direction::Newer, 1000);
        assert_eq!((all.len(), all[99].as_str(), walked.end), (100, "prompt 100", true));
        assert_eq!(read(&mut log, None, Direction::Newer, 1000).0.len(), 100);
        assert_eq!(log.entry("msg_7:0").unwrap().text, "prompt 7");
        for wrong in ["0:1", "msg_7", "msg_7/x:0", "start:1"] {
            assert_eq!(log.entry(wrong).err().unwrap().code, "INVALID_INPUT", "{wrong}");
        }
        let gone = log.walk(Some("msg_999:0"), Direction::Newer, &mut |_| ControlFlow::Continue(())).err().unwrap();
        assert_eq!(gone.code, "CONFLICT");
        world.lock().unwrap().1.clear();
        assert!(read(&mut log, None, Direction::Older, 9).1.end);
    }

    #[test]
    fn a_write_is_proved_only_by_the_command_that_made_it() {
        use crate::store::activity::{Moment, Source};
        let write = Moment { user: 1, username: "atlas-1".into(), at: millis(&json!(500_000)).unwrap(), source: Some(Source::Message(7)) };
        let answer = r#"{"id":7,"url":"http://127.0.0.1:1/m/7","channel":"demo","author":"atlas-1","created_at":"1970-01-01T00:08:20.000Z","notified":[]}"#;
        // What the log explains and what it proves.
        let look = |message: &str, command: &str, output: &str, created: i64| {
            let step = json!({ "id": message, "type": "assistant", "time": { "created": created - 1, "completed": created + 9 }, "content": [
                { "type": "tool", "id": "a", "name": "shell", "state": { "status": "completed", "input": { "command": command }, "content": [{ "type": "text", "text": output }] },
                    "time": { "created": created, "completed": created + 5 } }] });
            let log = &mut log(&Arc::new(Mutex::new((false, vec![user(1), step]))));
            let recent = transcripts::recent(log, millis(&json!(400_000)).unwrap()).unwrap().unwrap();
            (recent.explains(&write), recent.proves(&write))
        };
        let script = "cd /tmp/shared && ./l message send demo Ready";
        assert_eq!(look("msg_2", script, &format!("Working\n{answer}\n"), 499_999), (true, true));
        assert_eq!(look("msg_2", script, &answer.replace("\"url\"", "\"body\":\"Ready\",\"url\""), 499_999), (true, false), "the complete record");
        assert_eq!(look("msg_2", script, answer, 500_001), (true, false), "a later command");
        assert_eq!(look("msg_2", script, &answer.replace("atlas-1", "hermes-1"), 499_999), (true, false), "a post of its own");
        assert_eq!(look("msg_2", "./l session read atlas-1", answer, 499_999), (true, false), "a command that reads");
        assert_eq!(look("msg_new_2", script, answer, 499_999), (false, false), "a copy in a fork");
    }

    #[test]
    fn agents_do_not_see_feedback_or_secrets() {
        let tool = |id: &str, command: &str, output: &str| json!({ "type": "tool", "id": id, "name": "shell",
            "state": { "status": "completed", "input": { "command": command }, "content": [{ "type": "text", "text": output }] }, "time": { "created": 5, "completed": 6 } });
        let world = Arc::new(Mutex::new((false, vec![json!({ "id": "msg_1", "type": "assistant", "time": { "created": 1, "completed": 9 }, "content": [
            tool("a", "cat /tmp/about-hermes-1.md", "Finds zeppelin errors early"),
            tool("b", "lalia feedback send hermes-1 --body-file note", "{\"feedback\":\"stored\"}"),
            tool("c", "echo ghp_madeupKeyForTestingRedactionOnly012345", "README.md"),
        ] })])));
        let mut repeats = Repeats::default();
        repeats.add(&Repeats::fingerprint("Finds zeppelin errors early"));
        let shown = |hidden| {
            let page = transcripts::read(&mut log(&world), &Outline { args: &Args::default(), username: "atlas-1", link_id: "link", hidden }).unwrap();
            page["data"].as_array().unwrap().iter().map(|entry| entry["text"].as_str().unwrap().to_owned()).collect::<Vec<_>>()
        };
        let hidden = "This entry is hidden.";
        assert_eq!(shown(Some(repeats)), [hidden, hidden, "echo [redacted]", hidden, hidden, "README.md"]);
        assert_eq!(shown(None)[..2], ["cat /tmp/about-hermes-1.md", "lalia feedback send hermes-1 --body-file note"]);
    }
}
