//! Text of others inside a line of Lalia, and the changes of a ticket in such a line.

use std::fmt::Write;

use serde_json::Value;

/// About how many characters the changes in one notification have.
const CHANGES: usize = 300;

/// A name inside a line of Lalia. One that could be mistaken for more than a name gets quotation marks.
pub(crate) fn word(value: &Value) -> String {
    let text = value.as_str().unwrap_or_default();
    let plain = |c: char| c.is_alphanumeric() || " -_./:?=&%#+~@".contains(c);
    if text.chars().all(plain) { text.into() } else { quoted(text) }
}

pub(crate) fn words(value: &Value) -> String {
    value.as_array().into_iter().flatten().map(word).collect::<Vec<_>>().join(", ")
}

pub(crate) fn quoted(text: &str) -> String {
    clean(&Value::from(text).to_string())
}

/// Show characters that move the cursor, start a line or change the reading direction.
pub(crate) fn clean(text: &str) -> String {
    let moves = |c: char| c != '\t' && c.is_control()
        || matches!(c, '\u{2028}' | '\u{2029}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
    let mut safe = String::with_capacity(text.len());
    for c in text.chars() {
        if moves(c) {
            let _ = write!(safe, "\\u{{{:x}}}", c as u32);
        } else {
            safe.push(c);
        }
    }
    safe
}

/// The start of a text, with a sign if something is missing.
pub(crate) fn short(text: &str, limit: usize) -> String {
    let (start, cut) = crate::store::preview_at(text, limit);
    if cut { start + "…" } else { start }
}

/// What a ticket event did, in a few words. A redaction empties the data of an event.
pub(crate) fn change(event: &Value) -> String {
    let (data, actor) = (&event["data"], event["actor"].as_str().unwrap_or_default());
    let both = |name: &str, one: &dyn Fn(&str, &Value) -> Option<String>| {
        let parts = ["added", "removed"].into_iter().filter(|field| data[field].as_array().is_some_and(|items| !items.is_empty()))
            .filter_map(|field| one(field, &data[field])).collect::<Vec<_>>();
        if parts.is_empty() { format!("{name} changed") } else { parts.join(", ") }
    };
    let to = |text: &str| match word(&data["to"]) { name if name.is_empty() => text.to_owned(), name => format!("{text} to {name}") };
    let mut text = match event["type"].as_str().unwrap_or_default() {
        "created" => {
            let assignees = words(&data["assignees"]);
            format!("created in {}{}", word(&data["column"]), if assignees.is_empty() { String::new() } else { format!(", assigned to {assignees}") })
        }
        "moved" if data["from"] == data["to"] => format!("moved to position {} in {}", data["to_position"], word(&data["to"])),
        "moved" => format!("moved from {} to {}", word(&data["from"]), word(&data["to"])),
        "assignees_changed" => both("assignees", &|field, names| Some(match (field, words(names)) {
            ("added", names) if names == actor => format!("claimed by {names}"),
            ("added", names) => format!("assigned to {names}"),
            (_, names) if names == actor => format!("released by {names}"),
            (_, names) => format!("{names} removed from the assignees"),
        })),
        "reviewers_changed" => both("reviewers", &|field, names| Some(match field {
            "added" => format!("review requested from {}", words(names)),
            _ => format!("{} removed from the reviewers", words(names)),
        })),
        "tagged" => both("tags", &|field, tags| Some(format!("tags {field}: {}", words(tags)))),
        "prs_changed" => both("pull requests", &|field, urls| Some(format!("pull request{} {field}: {}", if urls.as_array()?.len() == 1 { "" } else { "s" }, words(urls)))),
        "commented" => format!("comment {}", data["id"]),
        "redacted" if data["kind"] == "comment" => format!("comment {} redacted", data["id"]),
        "work_set" => match word(&data["branch"]) { name if name.is_empty() => "branch set".into(), name => format!("branch set to {name}") },
        "work_cleared" => "branch removed".into(),
        "force_released" => "released by an administrator".into(),
        // Earlier versions had one assignee.
        kind @ ("claimed" | "assigned") => to(kind),
        kind => kind.replace('_', " "),
    };
    if let Some(reason) = data["reason"].as_str() {
        text += &format!(", reason: {}", quoted(reason));
    }
    text
}

/// The changes of a ticket in one line, and how many are not in it. `author` made those
/// without a name.
pub(crate) fn changes(events: &[Value], author: &str) -> (String, usize) {
    let mut line = String::new();
    for (index, event) in events.iter().enumerate() {
        let mut text = short(&change(event), CHANGES * 2 / 3);
        if let Some(actor) = event["actor"].as_str().filter(|actor| *actor != author && !text.ends_with(&format!(" by {actor}"))) {
            text += &format!(" by {actor}");
        }
        if index > 0 && line.chars().count() + text.chars().count() > CHANGES {
            let left = events.len() - index;
            return (format!("{line}; and {left} more change{}", if left == 1 { "" } else { "s" }), left);
        }
        line += if index > 0 { "; " } else { "" };
        line += &text;
    }
    (line, 0)
}
