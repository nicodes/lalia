//! Show the logs of agents. No text leaves here before its secrets are hidden.

mod secrets;
mod context;
mod feedback;

pub(crate) use context::{Anchor, Recent, locate, recent};
pub(crate) use feedback::Repeats;

use std::collections::HashSet;
use std::ops::ControlFlow;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::error::{Res, invalid};
use crate::programs::{Direction, Entry, Log, Walked};
use crate::registry::Args;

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

/// An entry without its secrets. Only this can become a result.
struct Clean(Entry);

impl Clean {
    fn new(mut entry: Entry) -> Self {
        entry.text = secrets::scrub(&entry.text, entry.clipped);
        entry.tool = entry.tool.map(|s| secrets::scrub(&s, false));
        entry.tool_id = entry.tool_id.map(|s| secrets::scrub(&s, false));
        Self(entry)
    }

    fn json(&self, text: &str, next: Option<usize>, command: Option<String>) -> Value {
        let Self(entry) = self;
        json!({ "id": entry.id, "at": entry.at.map(crate::store::stamp), "kind": entry.kind, "text": text,
            "truncated": next.is_some(), "size": entry.text.len(), "next_offset": next, "command": command,
            "source_clipped": entry.clipped,
            "tool": entry.tool.as_deref().map(|s| &s[..s.floor_char_boundary(s.len().min(128))]),
            "tool_id": entry.tool_id.as_deref().map(|s| &s[..s.floor_char_boundary(s.len().min(128))]), "error": entry.error })
    }
}

pub(crate) struct Outline<'a> {
    pub args: &'a Args,
    pub username: &'a str,
    pub link_id: &'a str,
    /// The feedback to hide from an agent. A human administrator sees the whole log.
    pub hidden: Option<Repeats>,
}

/// What is known about calls and their results, by tool ID.
#[derive(Default)]
struct Pairs {
    /// The call sends or repeats feedback, or the result says that it was sent.
    hidden: HashSet<String>,
    /// The result repeats feedback.
    repeats: HashSet<String>,
    /// Another agent wrote the result.
    others: HashSet<String>,
}

impl Pairs {
    fn hides(&self, id: &String) -> bool {
        self.hidden.contains(id) || self.repeats.contains(id) && !self.others.contains(id)
    }

    /// Add what was found. False means that nothing is new.
    fn extend(&mut self, found: Self) -> bool {
        [(&mut self.hidden, found.hidden), (&mut self.repeats, found.repeats), (&mut self.others, found.others)].into_iter()
            .fold(false, |new, (known, found)| {
                let before = known.len();
                known.extend(found);
                new || known.len() > before
            })
    }
}

impl Outline<'_> {
    /// Hide an entry that sends or repeats feedback, or that belongs to a hidden call.
    fn visible(&self, mut entry: Entry, tools: &Pairs) -> Entry {
        if entry.kind == "result" && entry.tool_id.as_ref().is_some_and(|id| tools.others.contains(id)) {
            entry.others = true;
        }
        match &self.hidden {
            Some(feedback) if feedback.hides(&entry) || entry.tool_id.as_ref().is_some_and(|id| tools.hides(id)) =>
                Entry { id: entry.id, ..Entry::new(entry.at, "hidden", "This entry is hidden.".into()) },
            _ => entry,
        }
    }

    /// The tool IDs of hidden entries, from a cursor over a number of entries and some more
    /// on each side. A call and its result are hidden together, because one of them can name
    /// the subject of the other, for example in the path of a draft.
    fn hidden_tools(&self, log: &mut dyn Log, from: &str, count: usize, more: usize) -> Res<Pairs> {
        let mut tools = Pairs::default();
        let Some(feedback) = &self.hidden else { return Ok(tools) };
        for (direction, mut left) in [(Direction::Newer, count + more), (Direction::Older, more)] {
            let mut at = from.to_owned();
            while left > 0 {
                let walked = log.walk(Some(&at), direction, &mut |entry| {
                    if let Some(id) = entry.tool_id.clone() {
                        if entry.kind == "call" && entry.others {
                            tools.others.insert(id.clone());
                        }
                        if entry.kind != "result" && feedback.hides(&entry) || feedback.sends(&entry) {
                            tools.hidden.insert(id);
                        } else if feedback.hides(&entry) {
                            tools.repeats.insert(id);
                        }
                    }
                    left -= 1;
                    if left == 0 { ControlFlow::Break(()) } else { ControlFlow::Continue(()) }
                })?;
                if walked.end || walked.to == at {
                    break;
                }
                at = walked.to;
            }
        }
        Ok(tools)
    }

    /// `prompts` is how many bytes the prompts of this page can still have.
    fn preview(&self, entry: Entry, tools: &Pairs, prompts: &mut usize) -> Option<Value> {
        let entry = self.visible(entry, tools);
        if self.args.opt("kind").is_some_and(|kind| kind != entry.kind) {
            return None;
        }
        let clean = Clean::new(entry);
        let entry = &clean.0;
        if self.args.opt("text").is_some_and(|query| !entry.text.contains(query)) {
            return None;
        }
        let budget = match entry.kind {
            "call" => 240,
            "result" => 180,
            // The task of the agent. Its most important line can be anywhere.
            "prompt" => (*prompts).clamp(400, 8000),
            "thinking" | "command" | "notice" => 400,
            _ => 1600,
        };
        let mut end = entry.text.floor_char_boundary(entry.text.len().min(budget));
        if entry.kind == "call" {
            end = entry.text[..end].find(['\r', '\n']).unwrap_or(end);
        }
        if entry.kind == "prompt" {
            *prompts = prompts.saturating_sub(end);
        }
        let cut = (end < entry.text.len()).then_some(end);
        Some(clean.json(&entry.text[..end], cut, cut.map(|_| self.command(&entry.id, None))))
    }

    fn command(&self, id: &str, offset: Option<usize>) -> String {
        let mut command = format!("lalia session entry {} --link-id {} --id {id}", self.username, self.link_id);
        if let Some(offset) = offset {
            command.push_str(&format!(" --offset {offset}"));
        }
        command
    }
}

struct Page {
    data: Vec<Value>,
    older: Option<String>,
    newer: String,
}

impl Page {
    fn json(self) -> Value {
        json!({ "data": self.data, "older": self.older, "newer": self.newer })
    }
}

/// How far apart a call and its result can be.
const PAIR_ENTRIES: usize = 500;
/// How much text the prompts of one page can have together.
const PROMPT_BYTES: usize = 16_000;
/// How long a filtered read goes on through parts of a log without a match.
const LOOK_FOR: Duration = Duration::from_secs(2);

fn page(log: &mut dyn Log, from: Option<&str>, direction: Direction, limit: usize, outline: &Outline<'_>) -> Res<Page> {
    if limit == 0 && let Some(from) = from {
        return Ok(Page { data: vec![], older: Some(from.into()), newer: from.into() });
    }
    let mut tools = Pairs::default();
    let mut more = PAIR_ENTRIES;
    loop {
        let mut data: Vec<Value> = Vec::new();
        let (mut count, mut prompts) = (0, PROMPT_BYTES);
        let Walked { from: start, to, end } = log.walk(from, direction, &mut |entry| {
            count += 1;
            data.extend(outline.preview(entry, &tools, &mut prompts));
            if data.len() == limit { ControlFlow::Break(()) } else { ControlFlow::Continue(()) }
        })?;
        // Only now it is known which part of the log to search for hidden calls. Hiding more
        // can make the page longer, so go on until nothing new is found.
        let found = outline.hidden_tools(log, if direction == Direction::Older { &to } else { &start }, count, more)?;
        if tools.extend(found) {
            more *= 2;
            continue;
        }
        if direction == Direction::Older {
            data.reverse();
            return Ok(Page { data, older: (!end).then_some(to), newer: start });
        }
        let older = data.first().and_then(|entry| entry["id"].as_str()).map_or(start, str::to_owned);
        return Ok(Page { data, older: Some(older), newer: to });
    }
}

pub(crate) fn read(log: &mut dyn Log, outline: &Outline<'_>) -> Res<Value> {
    let limit = outline.args.opt_int("limit").unwrap_or(12) as usize;
    let page = match (outline.args.opt("before"), outline.args.opt("after")) {
        (Some(_), Some(_)) => return Err(invalid("Use either before or after, not both.")),
        (before, None) => {
            let started = Instant::now();
            let mut found = page(log, before, Direction::Older, limit, outline)?;
            let newer = found.newer.clone();
            while found.data.is_empty() && let Some(older) = found.older.clone() && started.elapsed() < LOOK_FOR {
                found = page(log, Some(&older), Direction::Older, limit, outline)?;
            }
            Page { newer, ..found }
        }
        (None, after) => page(log, after, Direction::Newer, limit, outline)?,
    };
    let unfinished = page.data.is_empty() && page.older.is_some() && outline.args.opt("after").is_none();
    let mut answer = page.json();
    if unfinished {
        answer["note"] = format!("Nothing matches in the part of the log that Lalia read, but there are older entries. To go on, add --link-id {} --before {}.",
            outline.link_id, answer["older"].as_str().unwrap_or_default()).into();
    }
    Ok(answer)
}

pub(crate) fn around(log: &mut dyn Log, anchor: &Anchor, outline: &Outline<'_>) -> Res<Value> {
    let limit = outline.args.opt_int("limit").unwrap_or(8) as usize;
    let at = Some(anchor.id.as_str());
    let mut earlier = page(log, at, Direction::Older, limit / 2, outline)?;
    let mut later = page(log, at, Direction::Newer, limit - earlier.data.len(), outline)?;
    let remaining = limit - later.data.len();
    if remaining > earlier.data.len() {
        earlier = page(log, at, Direction::Older, remaining, outline)?;
    }
    earlier.data.append(&mut later.data);
    earlier.newer = later.newer;
    let mut answer = earlier.json();
    answer["anchor"] = json!(anchor.id);
    answer["confirmed"] = json!(anchor.confirmed);
    Ok(answer)
}

pub(crate) fn entry(log: &mut dyn Log, outline: &Outline<'_>) -> Res<Value> {
    let id = outline.args.str("id");
    let entry = log.entry(id)?;
    let tools = if entry.tool_id.is_some() { outline.hidden_tools(log, id, 1, PAIR_ENTRIES)? } else { Pairs::default() };
    let clean = Clean::new(outline.visible(entry, &tools));
    let entry = &clean.0;
    let start = outline.args.opt_int("offset").unwrap_or(0) as usize;
    if start > entry.text.len() || !entry.text.is_char_boundary(start) {
        return Err(invalid("Invalid entry offset. Use next_offset from the previous result."));
    }
    let limit = outline.args.opt_int("limit").unwrap_or(4096) as usize;
    let end = entry.text.floor_char_boundary(entry.text.len().min(start.saturating_add(limit)));
    let next = (end < entry.text.len()).then_some(end);
    Ok(clean.json(&entry.text[start..end], next, next.map(|end| outline.command(&entry.id, Some(end)))))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::{self, File};
    use std::io::{Seek, SeekFrom, Write};

    use chrono::Utc;

    use crate::programs::claude_log;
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
        let mut log = claude_log(File::open(&path).unwrap());
        let outline = |args| Outline { args, username: "atlas-1", link_id: "test-link", hidden: None };
        let defaults = Args::default();
        let answer = read(log.as_mut(), &outline(&defaults)).unwrap();
        assert_eq!(answer["data"][0]["text"], r#"opening {\"passcode\":\"[redacted]\",\"token\":\"[redacted]\"} closing"#);
        assert_eq!(answer["data"][2]["text"], "[redacted]");
        assert!(!answer.to_string().contains("ghp_"));
        let detail_args = Args([("id".into(), json!("0:1")), ("offset".into(), json!(0))].into());
        let detail = entry(log.as_mut(), &outline(&detail_args)).unwrap();
        assert!(!detail.to_string().contains(partial));
        assert_eq!(detail["source_clipped"], true);
        assert!(detail["text"].as_str().unwrap().ends_with("[redacted]"));
        let detail_args = Args([("id".into(), json!("0:3")), ("offset".into(), json!(180))].into());
        assert!(!entry(log.as_mut(), &outline(&detail_args)).unwrap().to_string().contains("KeyForTesting"));
        let filter = Args([("text".into(), json!(partial))].into());
        assert_eq!(read(log.as_mut(), &outline(&filter)).unwrap()["data"], json!([]));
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
        let mut log_file = claude_log(File::open(&path).unwrap());
        let outline = |args| Outline { args, username: "atlas-1", link_id: "test-link", hidden: Some(repeats.clone()) };
        let first = Args([("after".into(), json!("0:0")), ("limit".into(), json!(6))].into());
        let page = read(log_file.as_mut(), &outline(&first)).unwrap();
        let shown: Vec<_> = page["data"].as_array().unwrap().iter().map(|entry| entry["text"].as_str().unwrap()).collect();
        assert_eq!(shown, [&["This entry is hidden."; 4][..], &["ls", "README.md"]].concat());
        for entry in &page["data"].as_array().unwrap()[..4] {
            let expected = json!({ "id": entry["id"], "at": entry["at"], "kind": "hidden", "text": "This entry is hidden.", "size": 21,
                "truncated": false, "next_offset": null, "command": null, "source_clipped": false, "tool": null, "tool_id": null, "error": false });
            assert_eq!(entry, &expected);
        }
        let search = Args([("text".into(), json!("nothing-matches"))].into());
        let started = std::time::Instant::now();
        assert_eq!(read(log_file.as_mut(), &outline(&search)).unwrap()["data"], json!([]));
        let took = started.elapsed();
        println!("searched {} bytes in {took:?}", log.len());
        assert!(took < std::time::Duration::from_secs(10), "{took:?}");
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn a_guess_of_another_agent_is_not_hidden_in_the_log_of_the_author() {
        let path = std::env::temp_dir().join(format!("lalia-guess-{}", secret()));
        let text = "Finds zeppelin errors early";
        let mut repeats = Repeats::default();
        repeats.add(&Repeats::fingerprint(text));
        let record = |role: &str, block: Value| json!({ "type": role, "timestamp": stamp(Utc::now()), "message": { "content": [block] } }).to_string() + "\n";
        let from = |origin: Value, text: &str| json!({ "type": "user", "timestamp": stamp(Utc::now()), "origin": origin, "message": { "content": text } }).to_string() + "\n";
        let pair = |id: &str, name: &str, command: &str, result: &str| record("assistant", json!({ "type": "tool_use", "id": id, "name": name, "input": { "command": command } }))
            + &record("user", json!({ "type": "tool_result", "tool_use_id": id, "content": result }));
        // Each case: the records, and which of their entries are hidden.
        let cases = [
            ("a message of another agent", from(json!({ "kind": "peer", "body": text }), text), &[false][..]),
            ("a message of the main agent", from(json!({ "kind": "coordinator" }), text), &[false]),
            ("the report of a subagent in a notice", from(json!({ "kind": "task-notification" }), &format!("<task-notification><summary>Done</summary><result>{text}</result></task-notification>")), &[false]),
            ("the notice about a command of the author", from(json!({ "kind": "task-notification" }), &format!("<task-notification><summary>{text}</summary></task-notification>")), &[true]),
            ("the report of a subagent", pair("a", "Agent", "look", text), &[false, false]),
            ("a message that the author reads", pair("b", "Bash", "lalia --login-stdin inbox view 7 < login", text), &[false, false]),
            ("a file that the author reads", pair("c", "Bash", "cat draft.md", text), &[true, true]),
            ("a call of the author with the text", pair("d", "Bash", &format!("lalia search '{text}'"), "nothing"), &[true, true]),
            ("sending it", pair("e", "Bash", "lalia feedback send hermes-1 --body-file draft.md", r#"{"feedback":"stored"}"#), &[true, true]),
            ("the author says it", record("assistant", json!({ "type": "text", "text": text })), &[true]),
        ];
        for (case, records, hidden) in cases {
            fs::write(&path, records).unwrap();
            let mut log = claude_log(File::open(&path).unwrap());
            let outline = |args| Outline { args, username: "atlas-1", link_id: "test-link", hidden: Some(repeats.clone()) };
            let kinds = |answer: &Value| answer["data"].as_array().unwrap().iter().map(|entry| entry["kind"] == "hidden").collect::<Vec<_>>();
            let (all, one) = (Args::default(), Args([("limit".into(), json!(1))].into()));
            let whole = read(log.as_mut(), &outline(&all)).unwrap();
            assert_eq!(kinds(&whole), hidden, "{case}");
            // The call can be outside the page, and an entry can be read alone.
            let last = read(log.as_mut(), &outline(&one)).unwrap();
            assert_eq!(kinds(&last), hidden[hidden.len() - 1..], "{case}");
            let id = Args([("id".into(), last["data"][0]["id"].clone())].into());
            let outline = Outline { args: &id, username: "atlas-1", link_id: "test-link", hidden: Some(repeats.clone()) };
            let alone = entry(log.as_mut(), &outline).unwrap();
            assert_eq!(alone["kind"] == "hidden", hidden[hidden.len() - 1], "{case}");
        }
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
        let mut log = claude_log(file);
        let moment = Moment { user: 1, username: "atlas-1".into(), at: now, source: None };
        let anchor = locate(log.as_mut(), &moment).unwrap().unwrap();
        assert_eq!(anchor.id, format!("{offset}:0"));
        let after_unpublished = Moment { at: now + chrono::TimeDelta::minutes(1), ..moment };
        assert!(locate(log.as_mut(), &after_unpublished).unwrap().is_none());
        fs::remove_file(path).unwrap();
    }

    /// A log without an end in reach, in which nothing matches.
    struct Endless;

    impl Log for Endless {
        fn walk(&mut self, from: Option<&str>, _: Direction, _: &mut dyn FnMut(Entry) -> ControlFlow<()>) -> Res<Walked> {
            std::thread::sleep(Duration::from_millis(50));
            let from = from.unwrap_or("9000").to_owned();
            Ok(Walked { to: (from.parse::<u32>().unwrap() - 1).to_string(), from, end: false })
        }
        fn entry(&mut self, _: &str) -> Res<Entry> {
            unreachable!()
        }
    }

    #[test]
    fn an_empty_page_says_that_older_entries_exist() {
        let args = Args::default();
        let outline = Outline { args: &args, username: "atlas", link_id: "demo", hidden: None };
        let answer = read(&mut Endless, &outline).unwrap();
        let older = answer["older"].as_str().unwrap();
        assert!(older.parse::<u32>().unwrap() < 8990, "it looks further before it gives up");
        assert_eq!((&answer["newer"], &answer["data"]), (&json!("9000"), &json!([])));
        assert!(answer["note"].as_str().unwrap().ends_with(&format!("--link-id demo --before {older}.")));
    }
}
