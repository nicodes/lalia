//! What the shell commands of an agent say about its work.

use std::sync::LazyLock;

use chrono::{DateTime, Utc};
use regex::Regex;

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

#[cfg(test)]
mod tests {
    use super::{Blocked, Call, lalia_listener};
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
