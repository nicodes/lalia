//! Select by record time, then page in file order. Harnesses can append records late.
use std::collections::HashSet;
use std::path::Path;

use super::*;
use crate::store::activity::{Moment, Source};

#[derive(Clone, Copy)]
pub(crate) struct Anchor {
    pub(super) position: Position,
    pub end: u64,
    pub confirmed: bool,
}

pub(crate) fn locate(file: &mut File, moment: &Moment) -> Res<Option<Anchor>> {
    let end = complete_end(file).map_err(read_failed)?;
    file.seek(SeekFrom::Start(0)).map_err(read_failed)?;
    let mut input = BufReader::with_capacity(64 * 1024, file.take(end));
    let mut bytes = Vec::new();
    let mut offset = 0;
    let mut nearest = None;
    let (mut before, mut after) = (false, false);
    let mut calls = HashSet::new();
    let mut results = Vec::new();
    while offset < end {
        let start = offset;
        bytes.clear();
        offset += input.by_ref().take(MAX_LINE + 1).read_until(b'\n', &mut bytes).map_err(read_failed)? as u64;
        if bytes.last() != Some(&b'\n') {
            offset += input.skip_until(b'\n').map_err(read_failed)? as u64;
            if offset == start {
                return Err(read_failed(io::Error::from(io::ErrorKind::UnexpectedEof)));
            }
            continue;
        }
        if bytes.len() as u64 > MAX_LINE {
            continue;
        }
        let Ok(line) = serde_json::from_slice::<Value>(&bytes) else { continue };
        let Some(at) = timestamp(&line) else { continue };
        let content = &line["message"]["content"];
        let assistant = line["type"] == "assistant";
        let user = line["type"] == "user";
        let Some((block, _, _)) = blocks(&line).next() else { continue };
        before |= at <= moment.at;
        after |= at >= moment.at;
        let distance = (at - moment.at).abs();
        if nearest.is_none_or(|(best, _)| distance < best) {
            nearest = Some((distance, Position { offset: start, block }));
        }
        if let Some(source) = &moment.source && distance <= chrono::TimeDelta::minutes(2) {
            // Both sets are bounded. Excess evidence is ambiguous, not a match.
            if assistant && at <= moment.at && calls.len() <= 128 {
                for block in content.as_array().into_iter().flatten() {
                    if let Some(id) = matching_call(block, &moment.username, source).filter(|id| id.len() <= 128) {
                        calls.insert(id.to_owned());
                    }
                    if calls.len() > 128 { break; }
                }
            }
            if user && at >= moment.at && results.len() <= 128 {
                for (block, result) in tool_results(&line) {
                    if result["is_error"] != true && let Some(id) = result["tool_use_id"].as_str().filter(|id| id.len() <= 128)
                        && text(&result["content"]).lines().any(|line| matching_result(line, moment, source))
                    {
                        results.push((id.to_owned(), Position { offset: start, block }));
                    }
                    if results.len() > 128 { break; }
                }
            }
        }
    }
    if calls.len() <= 128 && results.len() <= 128
        && let Some((_, position)) = results.into_iter().find(|(id, _)| calls.contains(id))
    {
        return Ok(Some(Anchor { position, end, confirmed: true }));
    }
    Ok(nearest.filter(|_| before && after).map(|(_, position)| Anchor { position, end, confirmed: false }))
}

fn matching_call<'a>(block: &'a Value, username: &str, source: &Source) -> Option<&'a str> {
    if block["type"] != "tool_use" {
        return None;
    }
    let command = match block["name"].as_str()? {
        "shell" | "Bash" | "bash" => block["input"]["command"].as_str()?,
        "mcp__opencode__action" => block["input"]["action"].as_str()?
            .strip_prefix("shell ").or_else(|| block["input"]["action"].as_str()?.strip_prefix("bash "))?,
        _ => return None,
    };
    let mut words = command.split_whitespace().peekable();
    if Path::new(words.next()?).file_name()?.to_str()? != "lalia" {
        return None;
    }
    if words.next_if_eq(&"--as").is_some() {
        let identity = words.next()?.trim_matches(['\'', '"']);
        if identity.split(':').next()? != username {
            return None;
        }
    }
    if words.next_if(|word| word.starts_with("--login-file=") || *word == "--login-stdin").is_none()
        && words.next_if_eq(&"--login-file").is_some()
    {
        words.next()?;
    }
    let group = words.next()?;
    let verb = words.next()?;
    let matches = match source {
        Source::Message(_) => group == "message" && matches!(verb, "send" | "reply"),
        Source::Comment(_) => group == "ticket" && matches!(verb, "comment" | "move" | "assign" | "review"),
        Source::Ticket { event, .. } => match (group, event.as_str(), verb) {
            ("ticket", "created", "create") | ("ticket", "updated", "update") | ("ticket", "moved", "move") |
            ("ticket", "claimed", "claim") | ("ticket", "assigned", "assign") | ("ticket", "released", "release") |
            ("ticket", "tagged", "tag") | ("ticket", "prs_changed", "pr" | "create") | ("ticket", "archived", "archive") | ("ticket", "restored", "restore") |
            ("ticket", "work_set" | "work_cleared", "work") |
            ("ticket", "assignees_changed", "claim" | "join" | "assign" | "release") |
            ("ticket", "reviewers_changed", "review") | ("admin", "force_released" | "assignees_changed", "release") => true,
            _ => false,
        },
    };
    matches.then(|| block["id"].as_str()).flatten()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn matches_membership_history_and_review_notes() {
        let call = |command| json!({"type":"tool_use","id":"tool","name":"Bash","input":{"command":command}});
        let event = |name: &str| Source::Ticket { id: 42, event: name.to_owned() };
        assert_eq!(matching_call(&call("lalia --as atlas ticket review 42 --add hermes"), "atlas", &event("reviewers_changed")), Some("tool"));
        assert_eq!(matching_call(&call("lalia --as atlas ticket review 42 --add hermes --note Ready"), "atlas", &Source::Comment(1)), Some("tool"));
        assert_eq!(matching_call(&call("lalia --as atlas ticket join 42"), "atlas", &event("assignees_changed")), Some("tool"));
        assert_eq!(matching_call(&call("lalia --as atlas admin release 42 --username hermes"), "atlas", &event("assignees_changed")), Some("tool"));
        assert_eq!(matching_call(&call("lalia --as atlas ticket claim 42"), "atlas", &event("claimed")), Some("tool"));
        assert_eq!(matching_call(&call("lalia --as atlas ticket pr 42 --add https://example.org/pull/1"), "atlas", &event("prs_changed")), Some("tool"));
        assert_eq!(matching_call(&call("lalia --as atlas ticket create Tasks --title T --pr https://example.org/pull/1"), "atlas", &event("prs_changed")), Some("tool"));
        assert_eq!(matching_call(&call("lalia --login-file ~/.atlas/login ticket claim 42"), "atlas", &event("claimed")), Some("tool"));
        assert_eq!(matching_call(&call("lalia --as atlas ticket assign 42 hermes"), "atlas", &event("reviewers_changed")), None);
    }
}

fn matching_result(line: &str, moment: &Moment, source: &Source) -> bool {
    let Ok(result) = serde_json::from_str::<Value>(line) else { return false };
    let (field, id, author, time) = match source {
        Source::Message(id) | Source::Comment(id) => {
            if matches!(source, Source::Comment(_)) && result["comment_id"].as_i64() == Some(*id) {
                // A move with a note returns the ticket and its new comment ID.
                return same_time(&result["updated_at"], moment.at);
            }
            ("id", *id, Some("author"), "created_at")
        }
        Source::Ticket { id, event } => ("id", *id, None, if event == "created" { "created_at" } else { "updated_at" }),
    };
    result[field].as_i64() == Some(id)
        && author.is_none_or(|field| result[field] == moment.username)
        && same_time(&result[time], moment.at)
}

fn same_time(value: &Value, expected: DateTime<Utc>) -> bool {
    value.as_str().and_then(|at| DateTime::parse_from_rfc3339(at).ok()).is_some_and(|at| at == expected)
}
