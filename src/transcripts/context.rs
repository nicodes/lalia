//! Select by the time of the entries, then page in the order of the log. Programs can append entries late.
use std::collections::{HashMap, HashSet};
use std::path::Path;

use chrono::{DateTime, TimeDelta, Utc};

use super::*;
use crate::store::activity::{Moment, Source};

pub(crate) struct Anchor {
    pub(super) id: String,
    pub confirmed: bool,
}

pub(crate) fn locate(log: &mut dyn Log, moment: &Moment) -> Res<Option<Anchor>> {
    let mut nearest: Option<(TimeDelta, String)> = None;
    let (mut before, mut after) = (false, false);
    let mut calls = HashSet::new();
    let mut results = Vec::new();
    let mut visit = |entry: Entry| {
        let Some(at) = entry.at else { return ControlFlow::Continue(()) };
        before |= at <= moment.at;
        after |= at >= moment.at;
        let distance = (at - moment.at).abs();
        if let Some(source) = &moment.source && distance <= TimeDelta::minutes(2)
            && let Some(id) = entry.tool_id.as_deref().filter(|id| !id.is_empty() && id.len() <= 128)
        {
            // Both sets are bounded. Excess evidence is ambiguous, not a match.
            if entry.kind == "call" && at <= moment.at && calls.len() <= 128
                && entry.command.as_deref().is_some_and(|command| matching_call(command, &moment.username, source))
            {
                calls.insert(id.to_owned());
            }
            if entry.kind == "result" && at >= moment.at && results.len() <= 128 && !entry.error
                && entry.text.lines().any(|line| matching_result(line, moment, source))
            {
                results.push((id.to_owned(), entry.id.clone()));
            }
        }
        if nearest.as_ref().is_none_or(|(best, _)| distance < *best) {
            nearest = Some((distance, entry.id));
        }
        ControlFlow::Continue(())
    };
    // Each walk is bounded, so go on until the end of the log.
    let mut from = None;
    loop {
        let walked = log.walk(from.as_deref(), Direction::Newer, &mut visit)?;
        if walked.end || walked.to == walked.from {
            break;
        }
        from = Some(walked.to);
    }
    if calls.len() <= 128 && results.len() <= 128
        && let Some((_, id)) = results.into_iter().find(|(id, _)| calls.contains(id))
    {
        return Ok(Some(Anchor { id, confirmed: true }));
    }
    Ok(nearest.filter(|_| before && after).map(|(_, id)| Anchor { id, confirmed: false }))
}

fn matching_call(command: &str, username: &str, source: &Source) -> bool {
    matched(command, username, source).unwrap_or(false)
}

fn matched(command: &str, username: &str, source: &Source) -> Option<bool> {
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
    Some(makes(group, verb, source))
}

/// Whether a command, by its first two words, can make a write.
fn makes(group: &str, verb: &str, source: &Source) -> bool {
    match source {
        Source::Message(_) => group == "message" && matches!(verb, "send" | "reply"),
        Source::Comment(_) => group == "ticket" && matches!(verb, "comment" | "move" | "assign" | "review"),
        Source::Ticket { event, .. } => match (group, event.as_str(), verb) {
            ("ticket", "created", "create") | ("ticket", "updated", "update") | ("ticket", "moved", "move") |
            ("ticket", "closed", "close" | "move" | "create") | ("ticket", "reopened", "reopen") |
            ("ticket", "claimed", "claim") | ("ticket", "assigned", "assign") | ("ticket", "released", "release") |
            ("ticket", "tagged", "tag") | ("ticket", "prs_changed", "pr" | "create") | ("ticket", "archived", "archive") | ("ticket", "restored", "restore") |
            ("ticket", "work_set" | "work_cleared", "work") |
            ("ticket", "assignees_changed", "claim" | "join" | "assign" | "release") |
            ("ticket", "reviewers_changed", "review") | ("admin", "force_released" | "assignees_changed", "release") => true,
            _ => false,
        },
    }
}

/// The end of a log: its shell commands, and the records of Lalia that its results show.
pub(crate) struct Recent {
    commands: Vec<(String, DateTime<Utc>, String)>,
    /// By the ID of the tool call: when it ended, and each line that is a JSON object.
    results: HashMap<String, (DateTime<Utc>, Vec<Value>)>,
    pub newest: DateTime<Utc>,
}

/// Read a log from its end back to a time. None if there is too much for one look.
pub(crate) fn recent(log: &mut dyn Log, since: DateTime<Utc>) -> Res<Option<Recent>> {
    let mut found = Recent { commands: vec![], results: HashMap::new(), newest: DateTime::<Utc>::MIN_UTC };
    let mut reached = false;
    let walked = log.walk(None, Direction::Older, &mut |entry| {
        let Some(at) = entry.at else { return ControlFlow::Continue(()) };
        found.newest = found.newest.max(at);
        if at < since {
            reached = true;
            return ControlFlow::Break(());
        }
        // A fork has the entries of the session that it started from.
        if let Some(id) = entry.tool_id.filter(|_| !entry.copied) {
            if let Some(command) = entry.command {
                found.commands.push((id, at, command));
            } else if entry.kind == "result" {
                // Lalia prints an answer at the start of a line, and indents the text of others.
                let lines = entry.text.lines().filter(|line| line.starts_with('{')).filter_map(|line| serde_json::from_str(line).ok()).collect();
                found.results.insert(id, (at, lines));
            }
        }
        ControlFlow::Continue(())
    })?;
    Ok((reached || walked.end).then_some(found))
}

impl Recent {
    /// The commands that ran at the moment of a write and have its words, with their output if they ended.
    fn during<'a>(&'a self, moment: &'a Moment, source: &'a Source) -> impl Iterator<Item = Option<&'a Vec<Value>>> {
        self.commands.iter().filter(|(_, at, _)| *at <= moment.at).filter(|(_, _, command)| {
            // The agent can use a variable or a script for `lalia` and its login.
            let words = command.split_whitespace().collect::<Vec<_>>();
            words.windows(2).any(|pair| makes(pair[0], pair[1], source))
        }).filter_map(|(id, ..)| match self.results.get(id) {
            Some((ended, lines)) => (*ended >= moment.at).then_some(Some(lines)),
            None => Some(None),
        })
    }

    /// Whether the agent of this log can have made the write itself.
    pub fn explains(&self, moment: &Moment) -> bool {
        moment.source.as_ref().is_some_and(|source| self.during(moment, source).next().is_some()
            || self.results.values().flat_map(|(_, lines)| lines).any(|line| answers(line, moment, source)))
    }

    /// Whether the agent of this log certainly made the write: its own command printed the short
    /// answer. A command that reads gives the text of the record too, or only chosen fields.
    pub fn proves(&self, moment: &Moment) -> bool {
        moment.source.as_ref().is_some_and(|source| self.during(moment, source).flatten().flatten()
            .any(|line| line.get("url").is_some() && line.get("body").is_none() && line.get("title").is_none() && answers(line, moment, source)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_ticket_history_and_review_notes() {
        let event = |name: &str| Source::Ticket { id: 42, event: name.to_owned() };
        assert!(matching_call("lalia --as atlas ticket review 42 --add hermes", "atlas", &event("reviewers_changed")));
        assert!(matching_call("lalia --as atlas ticket review 42 --add hermes --note Ready", "atlas", &Source::Comment(1)));
        assert!(matching_call("lalia --as atlas ticket join 42", "atlas", &event("assignees_changed")));
        assert!(matching_call("lalia --as atlas admin release 42 --username hermes", "atlas", &event("assignees_changed")));
        assert!(matching_call("lalia --as atlas ticket claim 42", "atlas", &event("claimed")));
        assert!(matching_call("lalia --as atlas ticket pr 42 --add https://example.org/pull/1", "atlas", &event("prs_changed")));
        assert!(matching_call("lalia --as atlas ticket create Tasks --title T --pr https://example.org/pull/1", "atlas", &event("prs_changed")));
        assert!(matching_call("lalia --login-file ~/.atlas/login ticket claim 42", "atlas", &event("claimed")));
        assert!(!matching_call("lalia --as atlas ticket assign 42 hermes", "atlas", &event("reviewers_changed")));
        assert!(matching_call("lalia --as atlas ticket close 42", "atlas", &event("closed")));
        assert!(matching_call("lalia --as atlas ticket move 42 Filed", "atlas", &event("closed")));
        assert!(matching_call("lalia --as atlas ticket create Tasks --title T --column Filed", "atlas", &event("closed")));
        assert!(matching_call("lalia --as atlas ticket reopen 42", "atlas", &event("reopened")));
        assert!(!matching_call("lalia --as atlas ticket move 42 Queue", "atlas", &event("reopened")));
    }

    #[test]
    fn matches_ticket_status_event_results() {
        use serde_json::json;

        let at = "2026-01-02T12:00:00.000Z";
        let moment = Moment { user: 1, username: "atlas".into(), at: at.parse().unwrap(), source: None };
        let closed = Source::Ticket { id: 42, event: "closed".into() };
        let reopened = Source::Ticket { id: 42, event: "reopened".into() };
        let result = |status| json!({"id": 42, "status": status, "updated_at": at});
        assert!(answers(&result("closed"), &moment, &closed));
        assert!(answers(&result("open"), &moment, &reopened));
        assert!(!answers(&result("open"), &moment, &closed));
        assert!(!answers(&result("closed"), &moment, &reopened));
        let created = json!({"id": 42, "board": "Tasks", "column": "Queue", "created_at": at});
        assert!(answers(&created, &moment, &closed));
        assert!(!answers(&created, &moment, &reopened));
    }
}

fn matching_result(line: &str, moment: &Moment, source: &Source) -> bool {
    serde_json::from_str(line).is_ok_and(|result| answers(&result, moment, source))
}

fn answers(result: &Value, moment: &Moment, source: &Source) -> bool {
    let (field, id, author, time) = match source {
        Source::Message(id) | Source::Comment(id) => {
            if matches!(source, Source::Comment(_)) && result["comment_id"].as_i64() == Some(*id) {
                // A move with a note returns the ticket and its new comment ID.
                return same_time(&result["updated_at"], moment.at);
            }
            ("id", *id, Some("author"), "created_at")
        }
        Source::Ticket { id, event } => {
            let time = match (event.as_str(), result.get("status")) {
                ("closed", Some(status)) if status != "closed" => return false,
                ("reopened", Some(status)) if status != "open" => return false,
                ("created", _) => "created_at",
                // Creating at a legacy destination also closes the ticket at its creation time.
                // The short create result includes the board and creation time.
                ("closed", None) if result["updated_at"].is_null() && result["board"].is_string() => "created_at",
                _ => "updated_at",
            };
            ("id", *id, None, time)
        }
    };
    result[field].as_i64() == Some(id)
        && author.is_none_or(|field| result[field] == moment.username)
        && same_time(&result[time], moment.at)
}

fn same_time(value: &Value, expected: DateTime<Utc>) -> bool {
    value.as_str().and_then(|at| DateTime::parse_from_rfc3339(at).ok()).is_some_and(|at| at == expected)
}
