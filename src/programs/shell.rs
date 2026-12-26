//! What the shell commands of an agent say about its work.

use std::sync::LazyLock;

use chrono::{DateTime, Utc};
use regex::Regex;

use crate::registry::{Auth, COMMANDS, Effect};

/// What an open tool call does to the turn that made it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Call {
    Work,
    /// It only waits for something else to end.
    Wait,
    /// A subagent does the work; its caller only waits for it.
    Agent,
    /// The command started at this time, and can listen for notifications at some point.
    Listener(DateTime<Utc>),
}

/// What an open turn waits for.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Blocked {
    pub agents: usize,
    /// It waits only while a listener is connected that started after this time.
    pub listener_after: Option<DateTime<Utc>>,
}

impl Call {
    /// The text only says that the command can listen. The connection of the listener
    /// says when it does, so the form of the command does not matter.
    pub fn shell(command: &str, at: DateTime<Utc>) -> Self {
        let listens = command.contains("lalia") && ["wait", "listen"].iter().any(|word| command.contains(word));
        if listens { Self::Listener(at) } else { Self::Work }
    }

    /// None if any of the open calls does work, or if there is none.
    pub fn blocked_on(calls: impl Iterator<Item = Self>) -> Option<Blocked> {
        let mut blocked = None::<Blocked>;
        for call in calls {
            let blocked = blocked.get_or_insert_default();
            match call {
                Self::Work => return None,
                Self::Wait => {}
                Self::Agent => blocked.agents += 1,
                Self::Listener(at) => blocked.listener_after = blocked.listener_after.max(Some(at)),
            }
        }
        blocked
    }
}

/// A word of a shell command, also with quotes or a command substitution in it.
const VALUE: &str = r#"(?:"(?:\$\([^)]*\)|[^"])*"|'[^']*'|\$\([^)]*\)|[^[:space:];&|"'])+"#;

pub(super) fn lalia_listener(command: &str) -> bool {
    static LISTENER: LazyLock<Regex> = LazyLock::new(|| Regex::new(&format!(
        r#"^[[:blank:]]*(?:(?:exec|command|nohup)[[:blank:]]+)*(?:[A-Za-z_][A-Za-z_0-9]*={VALUE}[[:blank:]]+)*(?:[^[:space:];&|]+/)?lalia(?:[[:blank:]]+--[a-z-]+(?:(?:=|[[:blank:]]+){VALUE})?)*[[:blank:]]+(?:wait|listen)(?:[[:blank:]]|$)"#,
    )).expect("listener pattern"));
    let command = command.trim();
    let mut bytes = command.bytes().enumerate().peekable();
    let mut quote = None;
    let mut substitutions = Vec::new();
    let mut start = 0;
    let mut last = "";
    while let Some((index, byte)) = bytes.next() {
        match (quote, byte) {
            (Some(b'\''), b'\'') => quote = None,
            (Some(b'\''), _) => {}
            (_, b'\\') => { bytes.next(); }
            (_, b'$') if bytes.peek().is_some_and(|(_, next)| *next == b'(') => {
                bytes.next();
                substitutions.push(quote.take());
            }
            (Some(open), close) if open == close => quote = None,
            (None, b'\'' | b'"' | b'`') => quote = Some(byte),
            (None, b'(') if !substitutions.is_empty() => substitutions.push(None),
            (None, b')') if !substitutions.is_empty() => quote = substitutions.pop().flatten(),
            (None, b'&') if command.as_bytes().get(index.wrapping_sub(1)).is_some_and(|b| matches!(b, b'<' | b'>'))
                || bytes.peek().is_some_and(|(_, next)| *next == b'>') => {}
            (None, b';' | b'&' | b'|' | b'\n') if substitutions.is_empty() => {
                let part = command[start..index].trim();
                if !part.is_empty() {
                    last = part;
                }
                start = index + 1;
            }
            _ => {}
        }
    }
    let part = command[start..].trim();
    if !part.is_empty() {
        last = part;
    }
    quote.is_none() && substitutions.is_empty() && LISTENER.is_match(last)
}

/// Whether a command does nothing but read with Lalia, so that every agent can read its output
/// there. Only a plain form counts, because the output of another command can stand in it too.
pub(super) fn reads_lalia(command: &str) -> bool {
    static PART: LazyLock<Regex> = LazyLock::new(|| Regex::new(&format!(
        r#"^(?:command[[:blank:]]+)?(?:[A-Za-z_][A-Za-z_0-9]*={VALUE}[[:blank:]]+)*(?:[^[:space:];&|"'$`]+/)?lalia((?:[[:blank:]]+(?:{VALUE}))+)(?:[[:blank:]]*<[[:blank:]]*[^[:space:];&|<>()]+)?(?:[[:blank:]]+2>&1)?(?:[[:blank:]]*\|[[:blank:]]*(?:head|tail)(?:[[:blank:]]+-[a-z0-9]+)*(?:[[:blank:]]+[0-9]+)?)?$"#,
    )).expect("a valid pattern"));
    static SEPARATOR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"&&|;|\n").expect("a valid pattern"));
    static WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(VALUE).expect("a valid pattern"));
    // A separator in quotes splits a word, and then the parts do not have this form.
    let parts = SEPARATOR.split(command).map(str::trim).filter(|part| !part.is_empty()).collect::<Vec<_>>();
    !parts.is_empty() && parts.iter().all(|part| {
        if part.contains("$(") || part.contains('`') {
            return false;
        }
        // It wakes its own session and prints only an ID.
        if part.starts_with("codex queue ") && !part.contains(['|', '<', '>']) {
            return true;
        }
        let Some(words) = PART.captures(part).and_then(|found| found.get(1)) else { return false };
        let mut words = WORD.find_iter(words.as_str()).map(|word| word.as_str());
        let mut path = Vec::new();
        while let Some(word) = words.next() {
            if !word.starts_with("--") {
                path.push(word);
                if word == "inbox" {
                    // An option before a verb can lead to a write such as `inbox read`.
                    let mut rest = words.by_ref().peekable();
                    while let Some(takes_value) = rest.peek().and_then(|word| crate::cli::prefix_option(word.as_bytes())) {
                        let option = rest.next().unwrap_or_default();
                        let value = if takes_value { rest.next().unwrap_or_default() } else { option };
                        if value.contains(['$', '*', '?', '[']) {
                            return false;
                        }
                    }
                    path.extend(rest.take(2));
                    break;
                }
                path.extend(words.by_ref().take(2));
                break;
            } else if matches!(word, "--as" | "--login-file" | "--format" | "--fields" | "--timeout") {
                words.next();
            } else if word != "--login-stdin" {
                return false;
            }
        }
        crate::cli::canonical(&mut path);
        (1..=path.len()).any(|length| {
            let path = path[..length].join(" ");
            COMMANDS.iter().any(|command| command.path == path && command.auth != Auth::Admin
                && (command.effect == Effect::Read || matches!(command.path, "wait" | "listen" | "open" | "inbox next")))
        })
    })
}

#[cfg(test)]
mod tests {
    use super::{Blocked, Call, lalia_listener, reads_lalia};
    use chrono::Utc;

    #[test]
    fn a_turn_waits_only_if_no_open_call_does_work() {
        let at = Utc::now();
        let blocked = |calls: &[Call]| Call::blocked_on(calls.iter().copied());
        let listening = Call::shell("cd demo && timeout 60 lalia --as atlas wait | tail -5", at);
        assert_eq!(blocked(&[]), None, "the model writes");
        assert_eq!(blocked(&[Call::Agent, Call::Wait, Call::Agent]), Some(Blocked { agents: 2, listener_after: None }));
        assert_eq!(blocked(&[listening, Call::Agent]), Some(Blocked { agents: 1, listener_after: Some(at) }));
        assert_eq!(blocked(&[Call::Agent, listening, Call::shell("make build", at)]), None);
    }

    #[test]
    fn only_a_plain_command_that_reads_with_lalia_counts() {
        for command in ["lalia --login-stdin inbox view 7 < login", "lalia --as atlas-1:x wait --read 1,2", "LALIA_HOME=/tmp/a /usr/bin/lalia message view 3 2>&1 | head -c 400",
            "lalia ticket view 4 --full; lalia search 'two words'", "lalia wait; codex queue --thread 1 --message \"Read your Lalia inbox\"", "lalia --as atlas-1:x inbox", "lalia inbox --unread | head -5", "lalia ticket show 4 --full",
            "lalia inbox --format text", "lalia inbox --format=text count"] {
            assert!(reads_lalia(command), "{command}");
        }
        for command in ["cat draft.md", "lalia inbox view 7; cat draft.md", "lalia inbox view 7 | head draft.md", "lalia inbox view 7 | cat - draft.md", "lalia inbox view $(cat draft.md)",
            "lalia message send general hi", "lalia feedback list atlas-1", "lalia feedback send atlas-1 'inbox view'", "lalia --body-file inbox view", "lalia inbox; cat draft.md", "lalia show", "echo lalia wait", "lalia", "",
            "lalia inbox --format json read 1", "lalia inbox --login-file '/some path' read 1",
            "lalia message send general 'x; lalia wait'"] {
            assert!(!reads_lalia(command), "{command}");
        }
    }

    #[test]
    fn counts_only_the_last_simple_command_when_excluding_a_listener() {
        assert!(lalia_listener(r#"lalia --as atlas ticket comment 42 'ready; still here'; lalia --as atlas wait --read "$(ids; more)" 2>&1"#));
        assert!(lalia_listener(r#"lalia --as "$(cat "$HOME/my login")" wait"#));
        assert!(lalia_listener("command lalia --login-stdin wait --timeout 60 < login"));
        assert!(!lalia_listener("lalia --login-stdin message send demo wait"));
        assert!(lalia_listener("prepare &&\n lalia --as atlas listen;"));
        assert!(!lalia_listener("lalia wait; do-work"));
        assert!(!lalia_listener(r#"printf "ready; lalia wait""#));
        assert!(!lalia_listener(r#"lalia wait ';' && printf '%s' 'done'"#));
    }
}
