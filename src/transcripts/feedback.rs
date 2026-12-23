//! Keep feedback out of the logs that agents read.
use std::collections::{BTreeMap, HashMap};
use std::sync::LazyLock;

use chrono::{DateTime, Utc};
use regex::Regex;

use super::Entry;

/// A command, a script or an HTTP path that sends feedback, also with options in between.
static SEND: LazyLock<Regex> = LazyLock::new(|| {
    let value = r#"(?:\\*"[^"]*"|'[^']*'|[^ \t\r\n"'])+"#;
    Regex::new(&format!(r#"(?-u:\b)feedback["'\\,. \t\r\n]+(?:-{value}[ \t\r\n]+(?:{value}[ \t\r\n]+)?){{0,4}}["']?send(?-u:\b)"#)).unwrap()
});
static STORED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#""feedback\\*"[ \t\r\n]*:[ \t\r\n]*\\*"stored"#).unwrap());
static ESCAPED_CHAR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\\+u([0-9a-fA-F]{4})").unwrap());
static ESCAPED_LINE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\\+n").unwrap());
static ESCAPED_SPACE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\\+[rt]").unwrap());

const RUN: usize = 8;
/// Fewer words say nothing on their own, and hiding them would hide ordinary work.
const SHORTEST_TEXT: usize = 3;
const SHORTEST_LINE: usize = 4;

/// FNV-1a. The database keeps these hashes, so they must not change between versions.
const SEED: u64 = 0xcbf2_9ce4_8422_2325;
fn mix(hash: u64, value: u64) -> u64 {
    (hash ^ value).wrapping_mul(0x100_0000_01b3)
}

/// The hash of each word, by line. A path or a link is one word. Numbers and marks at the
/// start of a line do not count: a tool can add them, and a list or a heading has them.
fn lines(text: &str) -> Vec<Vec<u64>> {
    let text = ESCAPED_CHAR.replace_all(text, |code: &regex::Captures<'_>| {
        u32::from_str_radix(&code[1], 16).ok().and_then(char::from_u32).unwrap_or(' ').to_string()
    });
    let text = ESCAPED_LINE.replace_all(&text, "\n");
    let text = ESCAPED_SPACE.replace_all(&text, " ").replace("%20", " ").replace("://", "/");
    text.lines().map(|line| {
        line.trim_start_matches(|c: char| !c.is_alphabetic())
            .split(|c: char| !c.is_alphanumeric() && !"/._-@~%#".contains(c))
            .map(|word| word.trim_matches(|c: char| !c.is_alphanumeric())).filter(|word| !word.is_empty())
            .map(|word| word.chars().flat_map(char::to_lowercase).fold(SEED, |hash, c| mix(hash, c.into()))).collect()
    }).collect()
}

fn runs(words: &[u64], run: usize) -> impl Iterator<Item = u64> + '_ {
    words.windows(run).map(|words| words.iter().fold(SEED, |hash, word| mix(hash.rotate_left(23), *word)))
}

/// Until when an entry can be a draft or a copy of the text, and no guess.
#[derive(Clone, Copy)]
struct Until {
    written: DateTime<Utc>,
    /// The same for an entry that the program copied from another session.
    copied: DateTime<Utc>,
}

/// Hashes of the word runs in feedback, by the number of words in a run.
#[derive(Clone, Default)]
pub(crate) struct Repeats(BTreeMap<usize, HashMap<u64, Until>>);

impl Repeats {
    /// For each run its length and its hash: runs of eight words, shorter lines, and at the
    /// end a shorter text.
    pub fn fingerprint(text: &str) -> Vec<u8> {
        let lines = lines(text);
        let words = lines.concat();
        let mut found: Vec<(usize, u64)> = runs(&words, RUN).map(|hash| (RUN, hash)).collect();
        let short = lines.iter().filter(|line| line.len() >= SHORTEST_LINE).chain((words.len() >= SHORTEST_TEXT).then_some(&words));
        found.extend(short.filter(|words| words.len() < RUN).flat_map(|words| runs(words, words.len()).map(|hash| (words.len(), hash))));
        found.into_iter().flat_map(|(run, hash)| std::iter::once(run as u8).chain(hash.to_le_bytes())).collect()
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    fn insert(&mut self, [run, hash @ ..]: &[u8; 9], until: Until) {
        let known = self.0.entry(usize::from(*run)).or_default().entry(u64::from_le_bytes(*hash)).or_insert(until);
        *known = Until { written: known.written.max(until.written), copied: known.copied.max(until.copied) };
    }

    /// The feedback of an agent that wrote this log.
    pub fn add(&mut self, fingerprint: &[u8]) {
        for run in fingerprint.as_chunks().0 {
            self.insert(run, Until { written: DateTime::<Utc>::MAX_UTC, copied: DateTime::<Utc>::MAX_UTC });
        }
    }

    /// The feedback of an agent that wrote the session from which this one was copied. It
    /// wrote the copied entries, so none of them is a guess.
    pub fn add_copied(&mut self, fingerprint: &[u8]) {
        for run in fingerprint.as_chunks().0 {
            self.insert(run, Until { written: DateTime::<Utc>::MIN_UTC, copied: DateTime::<Utc>::MAX_UTC });
        }
    }

    /// The feedback of an agent that wrote another log. The writer of this log could see by a
    /// hidden entry that a guess is right. So only older entries count, and only eight words
    /// in a row or a complete shorter text. The two flags say which entries can count: those
    /// that the agent wrote here, and those that the program copied.
    pub fn add_related(&mut self, fingerprint: &[u8], at: DateTime<Utc>, written: bool, copied: bool) {
        let all = fingerprint.as_chunks::<9>().0;
        let long = all.iter().filter(|run| usize::from(run[0]) == RUN);
        let complete = all.last().filter(|run| usize::from(run[0]) < RUN && long.clone().next().is_none());
        let until = |counts| if counts { at } else { DateTime::<Utc>::MIN_UTC };
        for run in long.chain(complete) {
            self.insert(run, Until { written: until(written), copied: until(copied) });
        }
    }

    /// Whether an entry sends feedback, or says that it was sent.
    pub(super) fn sends(&self, entry: &Entry) -> bool {
        entry.kind == "call" && SEND.is_match(&entry.text) || entry.kind == "result" && STORED.is_match(&entry.text)
    }

    /// Whether an entry, before any secret is replaced, sends feedback or repeats it. A text of
    /// another agent is not compared: it can be a guess, and a hidden entry would confirm it.
    pub(super) fn hides(&self, entry: &Entry) -> bool {
        if self.sends(entry) {
            return true;
        }
        if self.0.is_empty() || entry.others && entry.kind != "call" {
            return false;
        }
        // Without a time, an entry counts as new.
        let at = entry.at.unwrap_or(DateTime::<Utc>::MAX_UTC);
        let hides = |until: &Until| {
            let until = if entry.copied { until.copied } else { until.written };
            until == DateTime::<Utc>::MAX_UTC || at < until
        };
        let words = lines(&entry.text).concat();
        self.0.iter().any(|(run, known)| runs(&words, *run).any(|hash| known.get(&hash).is_some_and(hides)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(kind: &'static str, text: &str) -> Entry {
        Entry::new(None, kind, text.into())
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
            r#"lalia feedback --timeout=5 --idempotency-key "my key" send hermes-1 ok"#,
            r#"{"script":"lalia feedback --idempotency-key \"my key\" send hermes-1 ok"}"#,
            "lalia feedback --idempotency-key='my key' send hermes-1 ok",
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

    #[test]
    fn the_feedback_of_a_related_agent_hides_only_what_cannot_be_a_guess() {
        let at = |second| DateTime::from_timestamp(second, 0);
        let entry = |second, copied, text: &str| Entry { copied, ..Entry::new(at(second), "text", text.into()) };
        let long = "It never runs the program before\nit reports that the work is done.\nBad";
        let (part, line) = ("the program before it reports that the work", "it never runs the program before");
        let mut repeats = Repeats::default();
        repeats.add_related(&Repeats::fingerprint(long), at(10).unwrap(), true, true);
        repeats.add_related(&Repeats::fingerprint("Careful and quick"), at(10).unwrap(), true, true);
        for (second, text, hidden) in [(9, long, true), (9, part, true), (9, "careful and quick", true), (9, line, false),
            (10, long, false), (11, long, false), (11, "careful and quick", false)]
        {
            assert_eq!(repeats.hides(&entry(second, false, text)), hidden, "{second} {text}");
        }
        assert!(!repeats.hides(&Entry::new(None, "text", long.into())), "an entry without a time counts as new");

        let mut about_writer = Repeats::default();
        about_writer.add_related(&Repeats::fingerprint(long), at(10).unwrap(), false, true);
        assert!(!about_writer.hides(&entry(9, false, long)), "the subject can write guesses early");
        assert!(about_writer.hides(&entry(9, true, long)), "it did not write a copied entry");
        assert!(!about_writer.hides(&entry(11, true, long)));
        about_writer.add_copied(&Repeats::fingerprint(long));
        assert!(about_writer.hides(&entry(11, true, line)), "the author wrote it, and a fork copied it");
        assert!(!about_writer.hides(&entry(9, false, long)));
        about_writer.add(&Repeats::fingerprint(long));
        assert!(about_writer.hides(&entry(11, false, line)), "an author of this log knows the text");
    }

    #[test]
    fn finds_a_copy_of_short_lines_and_counts_a_path_as_one_word() {
        let mut repeats = Repeats::default();
        repeats.add(&Repeats::fingerprint("# Hermes\n- never runs the program\n- finds zeppelin errors early\n1. good\n"));
        for copy in [
            "     1\t# Hermes\n     2\t- never runs the program\n     3\t- finds zeppelin errors early",
            "1→# Hermes\n2→- never runs the program",
            "note.md:3:- finds zeppelin errors early",
            "* Finds zeppelin errors early",
            r##"{"content":"# Hermes\n- never runs the program\n"}"##,
        ] {
            assert!(repeats.hides(&entry("result", copy)), "{copy}");
        }
        assert!(!repeats.hides(&entry("result", "# Hermes\n- good")));

        repeats.add(&Repeats::fingerprint("Hermes doesn’t answer – and he won’t say why"));
        for copy in [r"Hermes doesn\u2019t answer \u2013 and he won\u2019t say why", "?text=never%20runs%20the%20program"] {
            assert!(repeats.hides(&entry("result", copy)), "{copy}");
        }

        let path = "/srv/work/demo/worktrees/lalia-engineer-7/src/store/mod.rs";
        let link = "https://example.org/demo/lalia/pull/50/files/src/store/mod.rs";
        repeats.add(&Repeats::fingerprint(&format!("Sloppy change in `{path}`, see {link}.")));
        for work in [format!("grep -n fn {path}"), format!("{path}:12: fn open()"), format!("I read {link} now.")] {
            assert!(!repeats.hides(&entry("call", &work)), "{work}");
        }
        assert!(repeats.hides(&entry("text", &format!("sloppy change in {path} see {link}"))));
    }
}
