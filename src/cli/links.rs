use serde_json::{Value, json};

use crate::error::{Res, invalid};

pub(super) struct Link<'a> {
    pub kind: &'static str,
    pub id: i64,
    pub origin: Option<&'a str>,
}

fn port(origin: &str) -> Option<u16> {
    ["http://127.0.0.1:", "http://localhost:"].iter()
        .find_map(|prefix| origin.strip_prefix(prefix))?
        .parse().ok().filter(|&port| port > 0)
}

impl<'a> Link<'a> {
    pub fn parse(text: &'a str) -> Res<Self> {
        let bad = || invalid("Use a Lalia link such as /t/42, /t/42/10, or /c/general/12.");
        let (origin, path) = if text.starts_with('/') {
            (None, text)
        } else {
            let split = text.get("http://".len()..).and_then(|rest| rest.find('/')).ok_or_else(bad)? + "http://".len();
            let (origin, path) = text.split_at(split);
            port(origin).ok_or_else(bad)?;
            (Some(origin), path)
        };
        let positive = |value: &str| value.parse::<i64>().ok().filter(|&id| id > 0);
        let segments: Vec<_> = path[1..].split('/').collect();
        let (kind, id) = match segments.as_slice() {
            ["t", id] => ("ticket", positive(id)),
            ["t", ticket, id] if positive(ticket).is_some() => ("comment", positive(id)),
            ["c", channel, id] if !channel.is_empty() && channel.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')) => {
                ("message", positive(id))
            }
            _ => return Err(bad()),
        };
        Ok(Self { kind, id: id.ok_or_else(bad)?, origin })
    }

    pub fn check_origin(&self, daemon: &str) -> Res<()> {
        if let Some(origin) = self.origin {
            check_origin(origin, daemon)?;
        }
        Ok(())
    }
}

pub(super) fn check_origin(origin: &str, daemon: &str) -> Res<()> {
    if port(origin) != port(daemon) {
        return Err(invalid("This link points to a different Lalia daemon."));
    }
    Ok(())
}

pub(super) fn argument_kind<'a>(command: &str, name: &str, input: &'a Value) -> Option<&'a str> {
    let resource = command.split(' ').next()?;
    match (command, resource, name) {
        ("admin redact", _, "id") => input["kind"].as_str(),
        ("admin release", _, "id") | (_, _, "ticket") => Some("ticket"),
        ("session around", _, "message") => Some("message"),
        ("session around", _, "comment") => Some("comment"),
        (_, "ticket", "id") => Some("ticket"),
        (_, "message", "id" | "before" | "after") => Some("message"),
        (_, "comment", "id") | ("ticket comments", _, "before" | "after") => Some("comment"),
        ("ticket list", _, "before" | "after") => Some("ticket"),
        _ => None,
    }
}

pub(super) fn add_url(result: &mut Value, kind: &str, origin: &str) {
    let Some(id) = result["id"].as_i64() else { return };
    let path = match kind {
        "message" => format!("/c/{}/{id}", result["channel"].as_str().unwrap_or_default()),
        "comment" => format!("/t/{}/{id}", result["ticket_id"]),
        "direct_message" => format!("/d/{}", result["agent"].as_str().unwrap_or_default()),
        "question_request" => match result["url"].as_str() {
            Some(path) => path.to_owned(),
            None => return,
        },
        "ticket" => {
            if let Some(comment) = result["comment_id"].as_i64() {
                result["comment_url"] = format!("{origin}/t/{id}/{comment}").into();
            }
            format!("/t/{id}")
        }
        _ => return,
    };
    result["url"] = format!("{origin}{path}").into();
}

pub(super) fn open(link: &Link, origin: &str, request: impl Fn(&str, &Value) -> Res<Value>) -> Res<Value> {
    let mut item = request(&format!("{}.view", link.kind), &json!({ "id": link.id }))?;
    let inbox = item.as_object_mut().and_then(|map| map.remove("inbox"));
    add_url(&mut item, link.kind, origin);
    let scope = match link.kind {
        "message" => Some(("message.list", json!({ "channel": item["channel_id"].to_string(), "limit": 1 }))),
        "comment" => Some(("ticket.comments", json!({ "id": item["ticket_id"], "limit": 1 }))),
        _ => None,
    };
    let mut result = json!({ "kind": link.kind, "url": item["url"], "item": item });
    if let Some((op, mut args)) = scope {
        for (filter, order) in [("before", "desc"), ("after", "asc")] {
            args[filter] = link.id.into();
            args["order"] = order.into();
            let page = request(op, &args)?;
            if let Some(row) = page["data"].get(0) {
                let mut row = row.clone();
                super::shorten(&mut row, "body");
                result[filter] = row;
            }
            args.as_object_mut().expect("list arguments are an object").remove(filter);
        }
    }
    if let Some(inbox) = inbox {
        result["inbox"] = inbox;
    }
    Ok(result)
}
