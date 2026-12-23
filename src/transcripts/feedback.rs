//! Keep feedback out of the logs that agents read. An entry disappears without a mark,
//! because a mark would tell the subject that feedback exists.
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use regex::Regex;

use super::{Entry, sha};

/// A command, a script or an HTTP path that sends feedback, also with options in between.
static SEND: LazyLock<Regex> = LazyLock::new(|| Regex::new(
    r#"(?-u:\b)feedback["'\\,. \t\r\n]+(?:-[^ \t\r\n]+[ \t\r\n]+(?:[^ \t\r\n]+[ \t\r\n]+)?){0,4}["']?send(?-u:\b)"#).unwrap());
static STORED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#""feedback\\*"[ \t\r\n]*:[ \t\r\n]*\\*"stored"#).unwrap());
static ESCAPED_SPACE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\\+[nrt]").unwrap());

const RUN: usize = 8;
/// One or two words say nothing on their own, and hiding them would hide ordinary work.
const SHORTEST: usize = 3;

/// Hashes of the word runs in feedback, by the number of words in a run.
#[derive(Default)]
pub(crate) struct Repeats(HashMap<usize, HashSet<[u8; 8]>>);

fn words(text: &str) -> Vec<String> {
    ESCAPED_SPACE.replace_all(text, " ").split(|c: char| !c.is_alphanumeric()).filter(|word| !word.is_empty())
        .map(str::to_lowercase).collect()
}

fn hashes(words: &[String], run: usize) -> impl Iterator<Item = [u8; 8]> + '_ {
    words.windows(run).map(|words| *sha(&words.join(" ")).first_chunk().expect("a digest has 32 bytes"))
}

impl Repeats {
    /// The length of a run, and then the hash of each run. Shorter text is one run.
    pub fn fingerprint(text: &str) -> Vec<u8> {
        let words = words(text);
        let run = words.len().min(RUN);
        if run < SHORTEST {
            return Vec::new();
        }
        std::iter::once(run as u8).chain(hashes(&words, run).flatten()).collect()
    }

    pub fn add(&mut self, fingerprint: &[u8]) {
        if let Some((run, hashes)) = fingerprint.split_first() {
            self.0.entry(usize::from(*run)).or_default().extend(hashes.as_chunks().0);
        }
    }

    fn found_in(&self, text: &str) -> bool {
        if self.0.is_empty() {
            return false;
        }
        let words = words(text);
        self.0.iter().any(|(run, known)| hashes(&words, *run).any(|hash| known.contains(&hash)))
    }

    /// Whether an entry, before any secret is replaced, sends feedback or repeats it.
    pub(super) fn hides(&self, entry: &Entry) -> bool {
        match entry.kind {
            "call" if SEND.is_match(&entry.text) => true,
            "result" if STORED.is_match(&entry.text) => true,
            _ => self.found_in(&entry.text),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(kind: &'static str, text: &str) -> Entry {
        Entry { at: None, kind, text: text.into(), tool: None, tool_id: None, error: false, source_clipped: false }
    }

    #[test]
    fn hides_commands_results_and_repeated_text_but_not_talk_about_feedback() {
        let mut repeats = Repeats::default();
        let text = "Hermes checks each claim, but it doesn't run the program\nbefore it reports that the work is done.";
        repeats.add(&Repeats::fingerprint(text));
        repeats.add(&Repeats::fingerprint("Careful and quick"));
        repeats.add(&Repeats::fingerprint("Good"));
        for call in [
            r#"lalia --as "$LOGIN" feedback send hermes-1 "Good""#,
            "cat note | lalia feedback --login-stdin send hermes-1 --body-file -",
            "lalia feedback \\\n  send hermes-1 Good",
            r#"["lalia", "feedback", "send", "hermes-1"]"#,
            "curl http://127.0.0.1:1/api/v1/feedback.send -d @note",
        ] {
            assert!(repeats.hides(&entry("call", call)), "{call}");
        }
        for result in [r#"{"feedback":"stored"}"#, "{\n  \"feedback\": \"stored\"\n}", r#"{\"feedback\":\"stored\"}"#] {
            assert!(repeats.hides(&entry("result", result)), "{result}");
        }
        for (kind, copy) in [
            ("call", serde_json::json!({ "file_path": "/tmp/note", "content": text }).to_string()),
            ("result", format!("     1\t{}", text.replace('\n', "\n     2\t"))),
            ("thinking", "I will say that HERMES checks each claim but it doesn't run the program.".into()),
            ("text", "I called it careful, and quick.".replace(", and", " and")),
        ] {
            assert!(repeats.hides(&entry(kind, &copy)), "{copy}");
        }
        for (kind, other) in [
            ("text", "Hermes-1 sent feedback on the pull request. Good."),
            ("call", "gh pr comment 4 --body 'I answered the feedback and send it back'"),
            ("result", "It checks each claim and runs the program before it reports"),
        ] {
            assert!(!repeats.hides(&entry(kind, other)), "{other}");
        }
    }
}
