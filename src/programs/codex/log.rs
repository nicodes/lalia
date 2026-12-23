//! The entries of a Codex log.

use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

use super::super::Entry;
use super::super::jsonl::timestamp;
use super::super::shell::reads_lalia;

/// The texts of a list of parts, or a plain text.
fn text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Array(parts) => parts.iter().filter_map(|part| match part["type"].as_str() {
            Some("encrypted_content") => Some("(Codex keeps this text encrypted.)"),
            Some("input_image" | "image" | "local_image") => Some("(An image)"),
            _ => part["text"].as_str(),
        }).collect::<Vec<_>>().join("\n"),
        _ => String::new(),
    }
}

/// The first shell command in a script that calls other tools.
fn command(script: &str) -> Option<String> {
    static COMMAND: LazyLock<Regex> = LazyLock::new(|| Regex::new(
        r#"(?s)exec_command[ \t\r\n]*\([ \t\r\n]*\{[ \t\r\n]*["']?cmd["']?[ \t\r\n]*:[ \t\r\n]*(?:`((?:[^`\\]|\\.)*)`|"((?:[^"\\]|\\.)*)"|'((?:[^'\\]|\\.)*)')"#,
    ).expect("a valid pattern"));
    static ESCAPE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)\\(.)").expect("a valid pattern"));
    let found = COMMAND.captures(script)?.iter().skip(1).flatten().next()?;
    Some(ESCAPE.replace_all(found.as_str(), |escape: &regex::Captures| if &escape[1] == "n" { "\n".to_owned() } else { escape[1].to_owned() }).into_owned())
}

/// The output of a command that ended, without the lines that the shell tool puts before it.
fn output(text: String) -> String {
    match text.split_once("\nOutput:\n") {
        Some((head, output)) if head.starts_with("Chunk ID: ") && head.contains("\nProcess exited with code ") => output.to_owned(),
        _ => text,
    }
}

/// Whether the output of a shell tool says that the command failed.
fn failed(output: &str) -> bool {
    output.lines().take(6).filter_map(|line| line.strip_prefix("Process exited with code ")).any(|code| code != "0")
}

fn event(payload: &Value) -> Option<(&'static str, String)> {
    let item = &payload["item"];
    match (payload["type"].as_str()?, item["type"].as_str()) {
        ("item_completed", Some("UserMessage")) => Some(("prompt", text(&item["content"]))),
        ("item_completed", Some("SubAgentActivity")) if item["kind"] == "completed" =>
            Some(("notice", format!("Subagent {} finished its work", item["agent_path"].as_str().unwrap_or_default()))),
        ("item_completed", Some("ContextCompaction")) | ("context_compacted", _) =>
            Some(("notice", "The earlier part of the session was summarized".into())),
        // Threads of an older form have this in the place of the item.
        ("user_message", _) => Some(("prompt", text(&payload["message"]))),
        ("turn_aborted", _) => Some(("notice", "The turn was stopped".into())),
        _ => None,
    }
}

pub(super) fn entries(line: &Value) -> Vec<(usize, Entry)> {
    let at = timestamp(line);
    let payload = &line["payload"];
    let owned = |value: &Value| value.as_str().map(str::to_owned);
    let entry = match (line["type"].as_str(), payload["type"].as_str()) {
        (Some("event_msg"), _) => event(payload).map(|(kind, text)| Entry::new(at, kind, text)),
        (Some("response_item"), Some(kind)) => match kind {
            // What people write also stands here, but together with texts of the program.
            "message" if payload["role"] == "assistant" => Some(Entry::new(at, "text", text(&payload["content"]))),
            // Another agent of the same tree wrote it.
            "agent_message" => Some(Entry { others: true, ..Entry::new(at, "prompt", text(&payload["content"])) }),
            "reasoning" => Some(Entry::new(at, "thinking", text(&payload["summary"]))),
            "function_call" | "custom_tool_call" => {
                let mut entry = Entry::new(at, "call", owned(&payload["arguments"]).or_else(|| owned(&payload["input"])).unwrap_or_default());
                entry.tool = owned(&payload["name"]);
                entry.tool_id = owned(&payload["call_id"]);
                let arguments = serde_json::from_str::<Value>(&entry.text).unwrap_or_default();
                match entry.tool.as_deref() {
                    Some("exec_command" | "shell_command") => {
                        entry.command = owned(&arguments["cmd"]).or_else(|| owned(&arguments["command"]));
                        entry.text = entry.command.clone().unwrap_or(entry.text);
                    }
                    Some("exec") => entry.command = command(&entry.text),
                    _ => {}
                }
                // A script can also print something else, for example a file.
                let single = entry.tool.as_deref() != Some("exec") || entry.text.matches("tools.").count() == 1 && entry.text.matches("text(").count() == 1;
                entry.others = matches!(entry.tool.as_deref(), Some("wait_agent" | "spawn_agent")) || single && entry.command.as_deref().is_some_and(reads_lalia);
                Some(entry)
            }
            "function_call_output" | "custom_tool_call_output" => {
                let text = text(&payload["output"]);
                Some(Entry { tool_id: owned(&payload["call_id"]), error: failed(&text), ..Entry::new(at, "result", output(text)) })
            }
            "web_search_call" => Some(Entry { tool: Some("web_search".into()), ..Entry::new(at, "call", payload["action"].to_string()) }),
            _ => None,
        },
        _ => None,
    };
    entry.filter(|entry| matches!(entry.kind, "call" | "result") || !entry.text.trim().is_empty()).map(|entry| (0, entry)).into_iter().collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn records_of_each_form_become_entries() {
        let entry = |kind: &str, payload: Value| entries(&json!({ "timestamp": "2026-01-01T00:00:00Z", "type": kind, "payload": payload })).pop().map(|(_, entry)| entry);
        let shown = |kind, payload| entry(kind, payload).map(|entry| (entry.kind, entry.text));
        let some = |kind, text: &str| Some((kind, text.to_owned()));
        let item = |item: Value| json!({ "type": "item_completed", "item": item });
        assert_eq!(shown("event_msg", item(json!({ "type": "UserMessage", "content": [{ "type": "text", "text": "Hi" }, { "type": "local_image" }] }))), some("prompt", "Hi\n(An image)"));
        assert_eq!(shown("event_msg", json!({ "type": "user_message", "message": "Hi" })), some("prompt", "Hi"));
        assert_eq!(shown("event_msg", item(json!({ "type": "SubAgentActivity", "kind": "completed", "agent_path": "/root/look" }))), some("notice", "Subagent /root/look finished its work"));
        assert_eq!(shown("event_msg", json!({ "type": "turn_aborted" })), some("notice", "The turn was stopped"));
        assert_eq!(shown("event_msg", item(json!({ "type": "AgentMessage", "content": [{ "type": "Text", "text": "Done" }] }))), None, "it is also a response item");
        assert_eq!(shown("response_item", json!({ "type": "message", "role": "assistant", "content": [{ "type": "output_text", "text": "Done" }] })), some("text", "Done"));
        assert_eq!(shown("response_item", json!({ "type": "message", "role": "developer", "content": [{ "type": "input_text", "text": "rules" }] })), None);
        assert_eq!(shown("response_item", json!({ "type": "agent_message", "content": [{ "type": "encrypted_content", "encrypted_content": "abc" }] })),
            some("prompt", "(Codex keeps this text encrypted.)"));
        assert_eq!(shown("response_item", json!({ "type": "reasoning", "summary": [{ "type": "summary_text", "text": "Think" }], "encrypted_content": "abc" })), some("thinking", "Think"));
        assert_eq!(shown("response_item", json!({ "type": "reasoning", "summary": [], "encrypted_content": "abc" })), None);

        let call = entry("response_item", json!({ "type": "function_call", "call_id": "a", "name": "exec_command", "arguments": "{\"cmd\":\"ls -l\"}" })).unwrap();
        assert_eq!((call.text.as_str(), call.command.as_deref(), call.tool.as_deref(), call.tool_id.as_deref()), ("ls -l", Some("ls -l"), Some("exec_command"), Some("a")));
        for (script, others) in [("const r = await tools.exec_command({cmd: 'lalia wait'}); text(r.output)", true),
            ("const r = await tools.exec_command({cmd: 'lalia wait'}); text(r.output); text(draft)", false),
            ("const r = await tools.exec_command({cmd: 'lalia wait'}); text((await tools.exec_command({cmd: 'cat a'})).output)", false)]
        {
            assert_eq!(entry("response_item", json!({ "type": "custom_tool_call", "call_id": "b", "name": "exec", "input": script })).unwrap().others, others, "{script}");
        }
        let script = r#"const r = await tools.exec_command({ cmd: "echo \"a\"", yield_time_ms: 5 }); text(r)"#;
        let call = entry("response_item", json!({ "type": "custom_tool_call", "call_id": "b", "name": "exec", "input": script })).unwrap();
        assert_eq!((call.text.as_str(), call.command.as_deref()), (script, Some("echo \"a\"")));
        let running = "Chunk ID: a1\nProcess running with session ID 7\nOutput:\nok";
        for (output, error, text) in [("Chunk ID: a1\nProcess exited with code 0\nOutput:\nok", false, "ok"), ("Chunk ID: a1\nProcess exited with code 2\nOutput:\nno", true, "no"),
            (running, false, running), ("plain", false, "plain")]
        {
            let result = entry("response_item", json!({ "type": "function_call_output", "call_id": "a", "output": output })).unwrap();
            assert_eq!((result.kind, result.error, result.text.as_str(), result.tool_id.as_deref()), ("result", error, text, Some("a")));
        }
    }
}
