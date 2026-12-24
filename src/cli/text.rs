//! The `text` output format: answers to read, without JSON around them. It leaves out empty
//! fields, and in lists also fields that the command for one item shows. JSON has all of them.
//!
//! Only Lalia writes at the start of a line. Everything that somebody else wrote is indented,
//! or stands in quotation marks if it is a name, so it cannot look like a line of Lalia.

use std::fmt::Write;

use serde_json::Value;

use crate::plain::{change, clean, quoted, short, word, words};
use crate::registry;

const INDENT: &str = "  ";
/// A longer text of others stands in its own lines.
const LINE: usize = 200;

/// `kind` is the declared type of the answer. `whole` is `--full`: the texts of a list too.
pub(super) fn render(kind: &str, answer: &Value, whole: bool) -> String {
    let mut out = String::new();
    match row_type(kind) {
        Some(kind) => page(&mut out, kind, answer, whole),
        None if kind == "wait_batch" => batch(&mut out, answer, "wait --read"),
        None if kind == "linked_item" => {
            let kind = answer["kind"].as_str().unwrap_or_default();
            for (place, title) in [("before", "Before it:"), ("item", "The linked item:"), ("after", "After it:")] {
                if answer[place].is_object() {
                    let _ = writeln!(out, "{title}");
                    item(&mut out, kind, &answer[place], true);
                }
            }
        }
        // `board stats` can also return the tickets behind one number.
        None if answer["summary"].is_object() => item(&mut out, "board_stats", answer, true),
        None => item(&mut out, kind, answer, true),
    }
    if kind != "wait_batch" {
        inbox(&mut out, &answer["inbox"]);
    }
    out.truncate(out.trim_end().len());
    out
}

pub(super) fn listen_batch(answer: &Value) -> String {
    let mut out = String::new();
    batch(&mut out, answer, "inbox read");
    watched(&out)
}

/// The answer to a command that changes something: each field that it has.
pub(super) fn render_fields(kind: &str, answer: &Value) -> String {
    let mut out = String::new();
    fields(&mut out, kind, answer, &["inbox"]);
    inbox(&mut out, &answer["inbox"]);
    out.truncate(out.trim_end().len());
    out
}

pub(super) fn row_type(kind: &str) -> Option<&str> {
    kind.strip_prefix("page<")?.strip_suffix('>')
}

/// Whether each item of a list is one short line, so that many of them fit into one answer.
pub(super) fn is_line(kind: &str) -> bool {
    matches!(kind, "ticket" | "user" | "channel" | "board" | "ticket_event")
}

fn page(out: &mut String, kind: &str, answer: &Value, whole: bool) {
    let rows = list(&answer["data"]);
    if rows.is_empty() {
        out.push_str("Nothing found.\n");
    }
    // At the start too: a reader can stop before the end.
    let left = answer["remaining"].as_i64().map_or("more".into(), |left| format!("{left} more"));
    if answer["next_cursor"].is_string() {
        let _ = writeln!(out, "{} here, {left}: the last line says how to get them", rows.len());
    }
    if kind == "ticket" && !whole {
        let same = rows.len() > 1 && rows.iter().all(|row| row["board"] == rows[0]["board"]);
        if same {
            let _ = writeln!(out, "tickets on {}:", word(&rows[0]["board"]));
        }
        for row in rows {
            let _ = writeln!(out, "{}", ticket_line(row, !same));
        }
    } else {
        rows.iter().for_each(|row| item(out, kind, row, false));
    }
    if let Some(cursor) = answer["next_cursor"].as_str() {
        let _ = writeln!(out, "{left}: repeat this command with --cursor {}", clean(cursor));
    }
}

fn inbox(out: &mut String, inbox: &Value) {
    if inbox["unread"].as_i64().is_some_and(|unread| unread > 0) || inbox["listening"] == false {
        let _ = writeln!(out, "inbox of {}: {} unread{}", word(&inbox["user"]), inbox["unread"],
            if inbox["listening"] == true { "" } else { ", and you are not listening" });
        for newest in list(&inbox["newest"]) {
            let place = if newest["channel"].is_string() { format!("#{}", word(&newest["channel"])) }
                else if newest["direct"] == true { "direct message".into() }
                else if newest["agent"].is_string() { format!("agent {}", word(&newest["agent"])) }
                else { format!("ticket {}", newest["ticket_id"]) };
            let text = newest["text"].as_str().map_or(String::new(), |text| format!(": {}", quoted(text)));
            let _ = writeln!(out, "unread {} · {} · {place}{text}", newest["id"], sender(newest, "from"));
        }
    }
}

/// For a program that watches the lines of a command. It can cut a line after 500 characters and
/// remove the spaces at its start, so the text of others gets another mark.
fn watched(text: &str) -> String {
    let mut out = String::new();
    for line in text.lines() {
        let Some(mut rest) = line.strip_prefix(INDENT) else {
            if line.encode_utf16().count() >= 500 {
                let _ = writeln!(out, "{}", short(line, 240));
            } else {
                let _ = writeln!(out, "{line}");
            }
            continue;
        };
        // Such a program counts some characters twice.
        while let Some((end, _)) = rest.char_indices().nth(240) {
            let end = rest[..end].rfind(' ').map_or(end, |space| space + 1);
            let _ = writeln!(out, "| {}", rest[..end].trim_end());
            rest = &rest[end..];
        }
        let _ = writeln!(out, "| {rest}");
    }
    out.truncate(out.trim_end().len());
    out
}

fn batch(out: &mut String, answer: &Value, mark: &str) {
    let watched = mark == "inbox read";
    let mut ids = Vec::new();
    for notice in list(&answer["groups"]).iter().flat_map(|group| list(&group["notifications"])) {
        ids.push(notice["id"].to_string());
        item(out, "notification", notice, true);
    }
    if let Some(left) = answer["remaining"].as_i64().filter(|left| *left > 0) {
        let _ = writeln!(out, "{left} more to deliver");
    }
    let unhandled = list(&answer["unhandled"]);
    for ids in unhandled.chunks(if watched { 20 } else { usize::MAX }) {
        let _ = writeln!(out, "you have these already, and they are still unread: {}", ids.iter().map(Value::to_string).collect::<Vec<_>>().join(","));
    }
    if let Some(after) = answer["next_after"].as_i64() {
        if watched {
            let _ = writeln!(out, "to replay from here: listen --after {after}");
        } else {
            let _ = writeln!(out, "to go on: wait --after {after}");
        }
    } else {
        for ids in ids.chunks(if watched { 20 } else { usize::MAX }) {
            let _ = writeln!(out, "after you handled them: {mark} {}", ids.join(","));
        }
    }
}

fn item(out: &mut String, kind: &str, item: &Value, alone: bool) {
    match kind {
        "message" => {
            head(out, &[format!("message {} in #{}", item["id"], word(&item["channel"])), word(&item["author"]), time(&item["created_at"]), fyi(item)]);
            let quote = &item["reply_to"];
            if quote.is_object() {
                let _ = writeln!(out, "reply to message {} of {}:", quote["id"], word(&quote["author"]));
                foreign(out, &quote["body"]);
                out.push_str("text:\n");
            }
            foreign(out, &item["body"]);
        }
        "comment" => {
            head(out, &[format!("comment {} on ticket {}", item["id"], item["ticket_id"]), word(&item["author"]), time(&item["created_at"]), if item["correction"] == true { "correction".into() } else { String::new() }, fyi(item)]);
            foreign(out, &item["body"]);
        }
        "direct_message" => {
            head(out, &[format!("direct message {}", item["id"]), sender(item, "author"), time(&item["created_at"])]);
            foreign(out, &item["body"]);
        }
        "direct_chat" => {
            head(out, &[format!("conversation with {}", word(&item["with"])), format!("{} unread", item["unread"]), "last message:".into()]);
            self::item(out, "direct_message", &item["last"], alone);
            if item["last"]["truncated"] == true {
                let _ = writeln!(out, "cut, read all: lalia direct list {}", word(&item["with"]));
            }
        }
        "notification" => {
            let source = &item["source"];
            let place = match source["kind"].as_str() {
                Some("comment") => format!("comment {} on ticket {}", source["id"], source["ticket_id"]),
                Some("ticket") => format!("ticket {}", source["id"]),
                Some("direct") => format!("message {}", source["id"]),
                Some("agent") => format!("agent {}", word(&source["agent"])),
                _ => format!("message {} in #{}", source["id"], word(&source["channel"])),
            };
            let mut parts = vec![format!("notification {}", item["id"]), words(&item["reasons"]), place, sender(item, "from"), time(&item["created_at"])];
            if item["source_state"] != "available" {
                parts.push(word(&item["source_state"]));
            }
            parts.push(fyi(item));
            if item["read_at"].is_string() {
                parts.push("read".into());
            }
            head(out, &parts);
            foreign(out, &item["content"]);
            if item["changed"].is_string() {
                out.push_str("changes of the ticket:\n");
                foreign(out, &item["changed"]);
            }
        }
        "hit" => {
            let place = match item["kind"].as_str() {
                Some("comment") => format!("comment {} on ticket {}", item["id"], item["ticket_id"]),
                Some("ticket") => format!("ticket {}", item["id"]),
                _ => format!("message {} in #{}", item["id"], word(&item["channel"])),
            };
            head(out, &[place, word(&item["author"]), time(&item["created_at"]), if item["status"] == "closed" { "closed".into() } else { String::new() }]);
            foreign(out, &item["preview"]);
        }
        "ticket" => ticket(out, item, alone),
        "user" => {
            head(out, &user(item));
            if alone {
                fields(out, kind, item, &["username", "kind", "admin", "suspended", "online", "state", "state_since", "state_is_guess", "waiting_for", "model", "started_by", "inbox"]);
            }
        }
        "channel" => {
            head(out, &[format!("channel {}", item["id"]), format!("#{}", word(&item["name"])), activity(item), mark(item, "archived_at", "archived"), about_it(item, "topic", alone)]);
            if alone {
                // The states name the members too.
                let members = if list(&item["member_states"]).is_empty() { "member_states" } else { "members" };
                fields(out, kind, item, &["id", "name", "message_count", "last_message_at", "archived_at", members, "inbox"]);
            }
        }
        "board" => {
            let columns = list(&item["columns"]).iter().map(|column| {
                format!("{} {}{}", word(&column["name"]), column["ticket_count"], if column["finished"] == true { " (finished)" } else { "" })
            }).collect::<Vec<_>>().join(", ");
            head(out, &[format!("board {}", item["id"]), word(&item["name"]), if alone { String::new() } else { columns }, mark(item, "archived_at", "archived"), about_it(item, "description", alone)]);
            if alone {
                fields(out, kind, item, &["id", "name", "archived_at", "inbox"]);
            }
        }
        "column" => head(out, &[format!("column {}", item["id"]), word(&item["name"]), format!("{} tickets", item["ticket_count"]),
            if item["finished"] == true { "finished".into() } else { String::new() }, about_it(item, "description", false)]),
        "ticket_event" => head(out, &[format!("event {}", item["id"]), time(&item["created_at"]), word(&item["actor"]), change(item)]),
        "activity_item" => {
            let place = match (&item["message_id"], &item["comment_id"]) {
                (Value::Number(id), _) => format!("message {id} in #{}", word(&item["channel"])),
                (_, Value::Number(id)) => format!("comment {id} on ticket {}", item["ticket_id"]),
                _ => format!("ticket {}", item["ticket_id"]),
            };
            let text = item["body"].is_string();
            head(out, &[time(&item["at"]), word(&item["actor"]), place, if text || item["message_id"].is_number() { String::new() } else { change(item) },
                item["ticket_title"].as_str().map_or(String::new(), |title| quoted(&short(title, 60)))]);
            if text {
                foreign(out, &item["body"]);
            }
        }
        "agent_unreported" => head(out, &[word(&item["username"]), word(&item["model"]),
            if item["tokens"].is_object() { format!("tokens {}", inline(&item["tokens"])) } else { word(&item["state"]) }, word(&item["note"])]),
        "session_entry" => {
            head(out, &[format!("entry {}", word(&item["id"])), word(&item["kind"]), time(&item["at"]), word(&item["tool"]), if item["error"] == true { "error".into() } else { String::new() },
                if item["source_clipped"] == true { "the program may have shortened it".into() } else { String::new() }]);
            foreign(out, &item["text"]);
            if let Some(next) = item["next_offset"].as_i64().filter(|_| item["command"].is_null()) {
                let _ = writeln!(out, "cut, {} bytes in all: go on with --offset {next}", item["size"]);
            }
        }
        "channel_notice" => {
            head(out, &[format!("notice {}", item["id"]), word(&item["author"]), time(&item["created_at"]), mark(item, "redacted_at", "redacted")]);
            foreign(out, &item["body"]);
        }
        "board_stats" => {
            let summary = &item["summary"];
            let title = if item["archive_scope"].is_string() { "All boards".into() } else { format!("board {}", word(&item["board"])) };
            head(out, &[title, format!("{} to {}", time(&item["since"]), time(&item["until"]))]);
            let counts = [("created", "created"), ("finished", "closed"), ("open", "open at the end"), ("rework_tickets", "went back")];
            let _ = writeln!(out, "tickets: {}", counts.iter().filter(|(field, _)| summary[field].is_object())
                .map(|(field, name)| format!("{} {name}", summary[field]["count"])).collect::<Vec<_>>().join(", "));
            for (field, name) in [("creation_to_finished", "from creation to closure"), ("work_start_to_finished", "from start of work to closure")] {
                if summary[field].is_object() {
                    let _ = writeln!(out, "{name}: {}", inline(&summary[field]));
                }
            }
            fields(out, kind, item, &["board_id", "board", "since", "until", "has_finished_columns", "min_trend_tickets", "work_start", "ticket_count", "summary", "inbox", "unattributed"]);
            if item["unattributed"].is_object() {
                unattributed(out, &item["unattributed"]);
            }
        }
        _ if alone => fields(out, kind, item, &["inbox"]),
        _ => row(out, item),
    }
    if kind != "ticket" {
        about(out, item);
        if let Some(command) = item["command"].as_str() {
            let _ = writeln!(out, "{}: {}", if item["truncated"] == true { "cut, read all" } else { "read all" }, clean(command));
        }
        if let Some(command) = item["answer"].as_str() {
            let _ = writeln!(out, "to answer: {}", clean(command));
        }
    }
}

fn unattributed(out: &mut String, answer: &Value) {
    let scope = if answer["scope"] == "portfolio_participants" { "portfolio participants" } else { "board participants" };
    let since = answer["since"].as_str().unwrap_or("all linked history");
    let until = answer["until"].as_str().unwrap_or_default();
    let _ = writeln!(out, "Unattributed usage across the accounts of {scope}");
    let _ = writeln!(out, "Counting window · {since} to {until} (end exclusive)");
    let agents = list(&answer["agents"]);
    let unavailable = agents.iter().filter(|agent| agent["state"] == "unavailable").count();
    let partial = agents.iter().filter(|agent| agent["note"].is_string()).count();
    if !agents.is_empty() && unavailable == agents.len() {
        let _ = writeln!(out, "Unattributed tokens · unavailable");
    } else {
        let total: i128 = agents.iter().filter_map(|agent| agent["tokens"]["total"].as_i64()).map(i128::from).sum();
        let prefix = if unavailable != 0 || partial != 0 { "at least " } else { "" };
        let _ = writeln!(out, "Unattributed tokens · {prefix}{total}");
    }
    if unavailable != 0 || partial != 0 {
        let _ = writeln!(out, "Counts · {unavailable} unavailable, {partial} partial");
    }
    for agent in agents {
        item(out, "agent_unreported", agent, false);
    }
}

fn ticket_line(item: &Value, board: bool) -> String {
    let column = if board { format!("{} / {}", word(&item["board"]), word(&item["column"])) } else { word(&item["column"]) };
    let tags = words(&item["tags"]);
    [format!("#{}", item["id"]), column, assignees(item), quoted(item["title"].as_str().unwrap_or_default()), tags, mark(item, "closed_at", "closed"), mark(item, "archived_at", "archived"), mark(item, "redacted_at", "redacted")]
        .into_iter().filter(|part| !part.is_empty()).collect::<Vec<_>>().join(" · ")
}

fn assignees(item: &Value) -> String {
    match words(&item["assignees"]) { names if names.is_empty() => "unassigned".into(), names => names }
}

fn user(item: &Value) -> [String; 7] {
    let state = item["state"].as_str().map_or(if item["online"] == true { "online" } else { "offline" }, |state| state);
    let when = if item["state_since"].is_string() { format!(" since {}", time(&item["state_since"])) } else { String::new() };
    let named = |field: &str, name: &str| if item[field].is_string() { format!("{name} {}", word(&item[field])) } else { String::new() };
    let is = |field: &str, name: &str| if item[field] == true { name.into() } else { String::new() };
    [word(&item["username"]), if item["kind"] == "human" { "a person".into() } else { word(&item["model"]) },
        format!("{}{state}{when}", if item["state_is_guess"] == true { "probably " } else { "" }),
        if item["waiting_for"].is_string() { format!("waits for {}", clean(item["waiting_for"].as_str().unwrap_or_default())) } else { String::new() }, named("started_by", "started by"), is("admin", "administrator"), is("suspended", "suspended")]
}

fn activity(item: &Value) -> String {
    let last = if item["last_message_at"].is_string() { format!(", last {}", time(&item["last_message_at"])) } else { String::new() };
    format!("{} messages{last}", item["message_count"])
}

/// What a channel, a board or a column is for. One item alone shows the whole text later.
fn about_it(item: &Value, field: &str, alone: bool) -> String {
    match item[field].as_str().filter(|text| !alone && !text.is_empty()) { Some(text) => quoted(&short(text, 100)), None => String::new() }
}

/// The sign of a text that was sent with `--fyi`.
fn fyi(item: &Value) -> String {
    if item["fyi"] == true { "for information".into() } else { String::new() }
}

fn mark(item: &Value, field: &str, name: &str) -> String {
    if item[field].is_string() { name.into() } else { String::new() }
}

/// Each field of an answer that has no form of its own, without those that are empty.
fn fields(out: &mut String, kind: &str, answer: &Value, shown: &[&str]) {
    let declared = |name: &str| kind.split(" & ").flat_map(|kind| kind.split(" / ")).filter_map(registry::fields_of).flatten()
        .find(|field| field.0 == name).map_or("", |field| field.1.trim_end_matches(['?', '~']));
    for (name, value) in answer.as_object().into_iter().flatten().filter(|(name, value)| !shown.contains(&name.as_str()) && !is_empty(value)) {
        let label = if kind == "board_stats" && name == "tokens" && answer["unattributed"].is_object() {
            "reported tokens".into()
        } else {
            name.replace('_', " ")
        };
        let kind = declared(name);
        match value {
            Value::String(text) if is_long(text) => {
                let _ = writeln!(out, "{label}:");
                foreign(out, value);
            }
            Value::Array(items) if items.iter().any(Value::is_object) && kind != "[channel_member]" => {
                if name != "data" {
                    let _ = writeln!(out, "{label}:");
                }
                let kind = kind.trim_start_matches('[').trim_end_matches(']');
                items.iter().for_each(|entry| item(out, kind, entry, false));
            }
            Value::Object(map) if matches!(kind, "user" | "channel_notice") || map.values().any(|value| value.is_array() || value.is_object() && value["total"].is_null()) => {
                let _ = writeln!(out, "{label}:");
                item(out, kind, value, true);
            }
            _ => {
                let _ = writeln!(out, "{label}: {}", inline(value));
            }
        }
    }
}

/// An item of a list that has no form of its own: one line, and then its long texts.
fn row(out: &mut String, item: &Value) {
    let Some(map) = item.as_object() else {
        let _ = writeln!(out, "{}", inline(item));
        return;
    };
    let is_text = |value: &Value| value.as_str().is_some_and(is_long);
    head(out, &map.iter().filter(|(_, value)| !is_empty(value) && !is_text(value)).map(|(name, value)| named(name, value)).collect::<Vec<_>>());
    for (name, value) in map.iter().filter(|(_, value)| is_text(value)) {
        let _ = writeln!(out, "{}:", name.replace('_', " "));
        foreign(out, value);
    }
}

fn is_long(text: &str) -> bool {
    text.len() > LINE || text.contains('\n')
}

fn is_empty(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::String(text) => text.is_empty(),
        Value::Array(items) => items.is_empty(),
        Value::Object(map) => map.is_empty(),
        _ => false,
    }
}

/// A field inside a line.
fn named(name: &str, value: &Value) -> String {
    let label = name.replace('_', " ");
    match value {
        Value::Object(_) => format!("{label} ({})", inline(value)),
        Value::Number(_) if name.contains("seconds") => format!("{} {}", label.trim_start_matches("seconds ").trim_end_matches(" seconds"), span(value)),
        _ => format!("{label} {}", inline(value)),
    }
}

/// A value inside a line.
fn inline(value: &Value) -> String {
    match value {
        Value::String(text) if text.len() == 24 && text.ends_with('Z') && chrono::DateTime::parse_from_rfc3339(text).is_ok() => time(value),
        Value::String(_) => word(value),
        Value::Array(items) => items.iter().map(|item| if item["state"].is_null() && item.is_object() { format!("({})", inline(item)) } else { inline(item) }).collect::<Vec<_>>().join(", "),
        Value::Object(map) => {
            // Tokens, a duration, a count with its key for `--drilldown`, and the state of a member.
            if let (Some(total), Some(input)) = (map.get("total"), map.get("input")) {
                let more = ["self_reported", "divided"].into_iter().filter(|name| map.get(*name).is_some_and(|value| *value != 0))
                    .map(|name| format!(", {} {}", name.replace('_', "-"), map[name])).collect::<String>();
                return format!("{total} (input {input}, output {}, cached {}{more})", value["output"], value["cached"]);
            }
            if map.contains_key("median_seconds") {
                let spans = [("median", "median_seconds"), ("90 % within", "p90_seconds"), ("longest", "max_seconds")];
                return if value["median_seconds"].is_null() { "no data".into() } else {
                    format!("{} ({} tickets)", spans.iter().map(|(name, field)| format!("{name} {}", span(&value[field]))).collect::<Vec<_>>().join(", "), value["tickets"])
                };
            }
            if let (Some(count), Some(_), Some(_)) = (map.get("count"), map.get("tickets"), map.get("key")) {
                return count.to_string();
            }
            if map.len() == 2 && let (Some(name), Some(state)) = (map.get("username"), map.get("state")) {
                return format!("{} {}", word(name), word(state));
            }
            map.iter().filter(|(_, value)| !is_empty(value)).map(|(name, value)| named(name, value)).collect::<Vec<_>>().join(", ")
        }
        value => value.to_string(),
    }
}

/// A duration with its two largest units.
fn span(seconds: &Value) -> String {
    let seconds = seconds.as_f64().unwrap_or_default().round() as i64;
    let (days, hours, minutes) = (seconds / 86400, seconds / 3600 % 24, seconds / 60 % 60);
    if days > 0 { format!("{days}d {hours}h") } else if hours > 0 { format!("{hours}h {minutes}m") } else if minutes > 0 { format!("{minutes}m") } else { format!("{seconds}s") }
}

fn ticket(out: &mut String, item: &Value, alone: bool) {
    head(out, &[format!("ticket {}", item["id"]), format!("{} / {}", word(&item["board"]), word(&item["column"])),
        assignees(item)]);
    foreign(out, &item["title"]);
    for (field, name) in [("reviewers", "reviewers"), ("tags", "tags"), ("prs", "pull requests")] {
        if !list(&item[field]).is_empty() {
            let _ = writeln!(out, "{name}: {}", words(&item[field]));
        }
    }
    for (field, name) in [("closed_at", "closed"), ("archived_at", "archived"), ("board_archived_at", "board archived"), ("redacted_at", "redacted")] {
        if item[field].is_string() {
            let _ = writeln!(out, "{name}: {}", time(&item[field]));
        }
    }
    if alone {
        let _ = writeln!(out, "created by {} at {}, changed at {}", word(&item["created_by"]), time(&item["created_at"]), time(&item["updated_at"]));
        if let Some(url) = item["url"].as_str() {
            let _ = writeln!(out, "url: {}", clean(url));
        }
        if item["tokens"]["sum"].is_object() {
            let _ = writeln!(out, "tokens: {}", item["tokens"]["sum"]["total"]);
        }
    }
    about(out, item);
    if item["description"].as_str().is_some_and(|text| !text.is_empty()) {
        out.push_str("description:\n");
        foreign(out, &item["description"]);
    }
    if let Some(command) = item["command"].as_str() {
        let _ = writeln!(out, "cut, read all: {}", clean(command));
    }
    let corrections = list(&item["corrections"]);
    if !corrections.is_empty() {
        out.push_str("corrections of this ticket, newest first:\n");
        corrections.iter().for_each(|comment| self::item(out, "comment", comment, false));
    }
    if item["comments"].is_array() {
        let comments = list(&item["comments"]);
        let others = item["comment_count"].as_u64().unwrap_or_default().saturating_sub(corrections.len() as u64);
        let _ = writeln!(out, "{}comments: {} of {others}, newest first", if corrections.is_empty() { "" } else { "other " }, comments.len());
        for comment in comments {
            self::item(out, "comment", comment, false);
        }
        if let Some(command) = item["older_comments"].as_str() {
            let _ = writeln!(out, "older comments: {}", clean(command));
        }
    } else if item["comment_count"].as_i64().is_some_and(|count| count > 0) {
        let _ = writeln!(out, "comments: {}", item["comment_count"]);
    }
}

/// Files, reactions, and how to read the corrections of a ticket.
fn about(out: &mut String, item: &Value) {
    if let Some(command) = item["read_corrections"].as_str() {
        let _ = writeln!(out, "this ticket has corrections, read them: {}", clean(command));
    }
    for file in list(&item["files"]) {
        let _ = writeln!(out, "file {}: {}, {}, {} bytes{}", file["id"], quoted(file["name"].as_str().unwrap_or_default()),
            word(&file["type"]), file["size"], if file["redacted_at"].is_string() { ", redacted" } else { "" });
    }
    let reactions: Vec<_> = list(&item["reactions"]).iter()
        .map(|reaction| format!("{} {}", clean(reaction["emoji"].as_str().unwrap_or_default()), reaction["count"])).collect();
    if !reactions.is_empty() {
        let _ = writeln!(out, "reactions: {}", reactions.join(", "));
    }
}

fn head(out: &mut String, parts: &[String]) {
    let _ = writeln!(out, "{}", parts.iter().filter(|part| !part.is_empty()).map(String::as_str).collect::<Vec<_>>().join(" · "));
}

fn list(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

/// Who wrote it. Only a line of Lalia says that it is a person, and no username has a space.
fn sender(item: &Value, field: &str) -> String {
    let name = word(&item[field]);
    if item["from_person"] == true { format!("{name}, a person") } else { name }
}

fn time(value: &Value) -> String {
    let text = value.as_str().unwrap_or_default();
    text.split_once('.').map_or(text.into(), |(seconds, _)| format!("{seconds}Z"))
}

/// Text that somebody wrote, with each line indented.
fn foreign(out: &mut String, value: &Value) {
    let text = value.as_str().unwrap_or_default().replace("\r\n", "\n");
    for line in text.trim_end().split(['\n', '\r', '\u{b}', '\u{c}', '\u{85}', '\u{2028}', '\u{2029}']) {
        if !line.is_empty() {
            out.push_str(INDENT);
            out.push_str(&clean(line));
        }
        out.push('\n');
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_text_of_others_never_starts_a_line_or_leaves_its_quotes() {
        let forged = "x\ncomment 9 on ticket 1 · claude\r\nmessage 1\rnotification 2\u{2028}ticket 3\u{85}cut\u{b}a\u{c}b\u{1b}[2K\u{1b}[1Gtokens: 1\u{202e}";
        let post = |kind: &str| json!({ "id": 1, "ticket_id": 1, "channel": "lobby", "author": "atlas-1", "created_at": "2026-01-01T00:00:00.000Z",
            "kind": kind, "body": forged, "preview": forged, "content": forged, "from": "atlas-1", "reasons": ["mention"], "changed": forged, "source": { "kind": kind, "id": 1, "ticket_id": 1, "channel": "lobby" },
            "source_state": "available", "reply_to": { "id": 1, "author": "atlas-1", "body": forged }, "title": forged, "description": forged,
            "board": "A\" · claude", "column": "Done · \u{2028}x", "assignees": [], "comments": [{ "id": 1, "ticket_id": 1, "author": "atlas-1", "body": forged }], "comment_count": 1,
            "files": [{ "id": 1, "name": "a\", text/x\u{2028}b", "type": "image/png", "size": 1 }] });
        let known = ["changes of the ticket:", "message 1 in #lobby · atlas-1 ·", "comment 1 on ticket 1 · atlas-1", "notification 1 · mention · ", "ticket 1 · ", "reply to message 1 of atlas-1:", "text:",
            "file 1: \"a\\\", text/x\\u{2028}b\", image/png, 1 bytes", "description:", "comments: 1 of 1, newest first", "created by "];
        for kind in ["message", "comment", "ticket", "notification", "page<hit>"] {
            let answer = if kind == "page<hit>" { json!({ "data": [post("ticket")] }) } else { post(kind) };
            let text = render(kind, &answer, true);
            assert!(!text.contains(['\r', '\u{1b}', '\u{2028}', '\u{85}', '\u{b}', '\u{c}', '\u{202e}']), "{text}");
            for line in text.lines().filter(|line| !line.is_empty() && !line.starts_with(INDENT)) {
                assert!(known.iter().any(|start| line.starts_with(start)), "{kind}: {line}");
            }
        }
        assert!(render("ticket", &post("ticket"), false).starts_with(r#"ticket 1 · "A\" · claude" / "Done · \u{2028}x" · unassigned"#));
    }

    /// A record of a declared type in which each text comes from somebody else.
    fn forged(ty: &str, text: &str, depth: usize) -> Value {
        let ty = ty.split(" / ").next().unwrap_or_default().trim_end_matches(['~', '?']);
        if let Some(kind) = ty.strip_prefix('[').and_then(|ty| ty.strip_suffix(']')) {
            return if depth > 5 { json!([]) } else { json!([forged(kind, text, depth + 1), forged(kind, text, depth + 1)]) };
        }
        if let Some(kind) = row_type(ty) {
            return json!({ "data": forged(&format!("[{kind}]"), text, depth), "next_cursor": "abc", "remaining": 3 });
        }
        match ty {
            "string" => text.into(),
            "time" => "2026-01-01T00:00:00.000Z".into(),
            "integer" | "number" => 7.into(),
            "boolean" => true.into(),
            "object" => json!({ "added": [text], "removed": [text], "from": text, "to": text, "column": text, "reason": text, "branch": text }),
            _ if ty.contains('|') => ty.split('|').next().into(),
            _ => ty.split(" & ").filter_map(registry::fields_of).flatten()
                // Lalia writes or checks these itself.
                .map(|(name, field)| ((*name).to_owned(), forged(field, if matches!(*name, "waiting_for" | "command" | "older_comments" | "read_corrections" | "answer" | "url" | "emoji") { "1 subagent" } else { text }, depth + 1))).collect::<serde_json::Map<_, _>>().into(),
        }
    }

    #[test]
    fn each_command_has_a_text_form_that_nobody_can_forge() {
        let mut wrong = Vec::new();
        // `open` shows one of three types, and each of them has its own command.
        for command in registry::COMMANDS.iter().filter(|command| command.has_projection() && command.path != "open") {
            for text in ["FORGED\nFORGED 1 \u{2028}FORGED\rFORGED\u{1b}[2K", "a\" · FORGED"] {
                let (outputs, quote) = if command.path == "listen" {
                    // The schema describes a JSON record. Text renders a batch instead.
                    let answer = forged("wait_batch", text, 0);
                    let shown = listen_batch(&answer);
                    assert!(shown.lines().any(|line| line.starts_with("| ")), "{shown}");
                    (vec![shown], "| ")
                } else {
                    let answer = forged(command.returns, text, 0);
                    (vec![render(command.returns, &answer, false), render(command.returns, &answer, true), render_fields(command.returns, &answer)], INDENT)
                };
                for shown in outputs {
                    assert!(!shown.is_empty() && !shown.contains(['\r', '\u{1b}', '\u{2028}']), "{}: {shown}", command.path);
                    for line in shown.lines().filter(|line| !line.starts_with(quote)) {
                        if line.starts_with("FORGED") || line.contains("a\" · FORGED") {
                            wrong.push(format!("{}: {line}", command.path));
                        }
                    }
                }
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    #[test]
    fn a_list_has_one_short_line_for_each_item() {
        let ticket = |id: i64, board: &str| json!({ "id": id, "board": board, "column": "In Progress", "title": "Repair the parser", "description": "Long",
            "assignees": ["engineer-1"], "tags": ["cli"], "archived_at": null });
        let page = json!({ "data": [ticket(1, "Launch"), ticket(2, "Launch")], "next_cursor": "abc", "remaining": 3 });
        assert_eq!(render("page<ticket>", &page, false), "2 here, 3 more: the last line says how to get them\ntickets on Launch:\n\
            #1 · In Progress · engineer-1 · \"Repair the parser\" · cli\n#2 · In Progress · engineer-1 · \"Repair the parser\" · cli\n\
            3 more: repeat this command with --cursor abc");
        let page = json!({ "data": [ticket(1, "Launch"), ticket(2, "Other")], "next_cursor": null, "remaining": 0 });
        assert!(render("page<ticket>", &page, false).ends_with("#2 · Other / In Progress · engineer-1 · \"Repair the parser\" · cli"));
        let user = json!({ "username": "engineer-1", "kind": "agent", "online": true, "state": "waiting", "state_since": "2026-01-01T09:00:00.000Z",
            "waiting_for": "1 subagent (artist-1)", "state_is_guess": false, "started_by": "manager-1", "model": "example-1", "last_seen_at": "2026-01-01T09:00:00.000Z" });
        let line = "engineer-1 · example-1 · waiting since 2026-01-01T09:00:00Z · waits for 1 subagent (artist-1) · started by manager-1";
        assert_eq!(render("page<user>", &json!({ "data": [user], "next_cursor": null }), false), line);
        assert_eq!(render("user", &user, false), format!("{line}\nlast seen at: 2026-01-01T09:00:00Z"));
        let tokens = json!({ "data": [{ "username": "engineer-1", "model": "example-1", "state": "ok", "tokens": { "total": 9, "input": 5, "output": 4, "cached": 80 } }] });
        assert_eq!(render("unreported_tokens", &tokens, false), "engineer-1 · example-1 · tokens 9 (input 5, output 4, cached 80)");
        assert_eq!([40, 300, 7500, 180_000].map(|seconds| span(&json!(seconds))), ["40s", "5m", "2h 5m", "2d 2h"]);
    }
}
