//! Select by the time of the entries, then page in the order of the log. Programs can append entries late.
use std::collections::HashSet;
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
    Some(match source {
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
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_membership_history_and_review_notes() {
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
