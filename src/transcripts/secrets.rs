//! Scrub the entire decoded field before filtering, taking previews or paging it.
use std::sync::LazyLock;

use regex::Regex;

const HIDDEN: &str = "[redacted]";

static ESCAPED_ASCII: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\\+u00([0-7][0-9a-fA-F])").unwrap());
static PRIVATE_KEY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)-----BEGIN [A-Z0-9 ]*PRIVATE KEY(?: BLOCK)?-----.*?(?:-----END [A-Z0-9 ]*PRIVATE KEY(?: BLOCK)?-----|$)").unwrap());
// Lalia issues passcodes, tokens, and link codes in the same format. Match even
// when adjacent to other letters: this format is specific enough on its own.
static LALIA_CREDENTIAL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[0-9a-hjkmnp-tv-z]{8}(?:-[0-9a-hjkmnp-tv-z]{8}){3}").unwrap());
const AGENT_PASSCODE_FORM: &str = "lp_[0-9a-hjkmnp-tv-z]{20}";
static AGENT_PASSCODE: LazyLock<Regex> = LazyLock::new(|| Regex::new(AGENT_PASSCODE_FORM).unwrap());
static AGENT_PASSCODE_BYTES: LazyLock<regex::bytes::Regex> =
    LazyLock::new(|| regex::bytes::Regex::new(AGENT_PASSCODE_FORM).unwrap());

pub(super) fn contains_agent_passcode(text: &[u8]) -> bool {
    AGENT_PASSCODE_BYTES.is_match(text)
}

pub(super) fn hide_agent_passcodes(text: &str) -> String {
    AGENT_PASSCODE.replace_all(text, HIDDEN).into_owned()
}

static KEY: LazyLock<Regex> = LazyLock::new(|| Regex::new(concat!(
    // Match the separator inside the regex so a false prefix cannot consume a
    // later key in the same word. Capture the separator to keep it in the text.
    r"(^|[^\p{L}\p{N}])(?:",
    r"(?:gh[pousr]_|github_pat_|glpat-|sk-(?:proj-|ant-)?|sk_(?:live|test)_|xox[baprs]-|AIza|npm_)[A-Za-z0-9_-]{5,}",
    r"|eyJ[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+",
    r"|(?:AKIA|ASIA)[A-Z0-9]{16}",
    r"|(?i-u:Bearer[ \t]+)[A-Za-z0-9_./+=-]+)",
)).unwrap());
// Keep names and separators visible. Names can have prefixes, such as
// refreshToken, and quoted fields may be JSON escaped inside a tool result.
static FIELD: LazyLock<Regex> = LazyLock::new(|| Regex::new(
    r#"(?i-u:passcode|link[_-]?code|lalia[_-]?session|api[_-]?key|token|secret|password)[\\"' \t]*[:=][ \t]*"#,
).unwrap());
/// The words on both sides of a cut in the middle of a text, and the last word of a cut line.
static CUT_MIDDLE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[^ \t\r\n\\]*((?:\\+n|[ \t\r\n])*\[[^\[\]\n]{0,80}(?-u:\b)cut \([^\]\n]*\](?:\\+n|[ \t\r\n])*)[^ \t\r\n\\]*").unwrap());
static CUT_LINE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)[^ \t\r\n]+?(?:…|\.{3})(\r?)$").unwrap());
static CLIPPED_WORD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[A-Za-z0-9_./+=-]+(?:\\+u[0-9a-fA-F]{0,3})?[\\ \t\r\n]*(?:…|\.{3})?$").unwrap());

fn value_range(text: &str) -> (usize, usize) {
    let bytes = text.as_bytes();
    let escapes = bytes.iter().take_while(|&&byte| byte == b'\\').count();
    if let Some(&quote @ (b'\'' | b'"')) = bytes.get(escapes) {
        let start = escapes + 1;
        let end = bytes.iter().enumerate().skip(start).find_map(|(i, &byte)| {
            if byte != quote {
                return None;
            }
            let preceding = bytes[start..i].iter().rev().take_while(|&&b| b == b'\\').count();
            // Escaping a JSON string adds a backslash before every existing
            // backslash and quote. A closing quote has the same escape layer
            // as the opening quote.
            (preceding % (2 * (escapes + 1)) == escapes).then(|| i - escapes)
        }).unwrap_or(text.len());
        (start, end)
    } else {
        let start = if text.starts_with(HIDDEN) { HIDDEN.len() } else { 0 };
        let end = text[start..].find(|c: char| c.is_whitespace() || matches!(c, ',' | '}' | ']'))
            .map_or(text.len(), |end| start + end);
        (0, end)
    }
}

fn hide_values(text: &str) -> String {
    let mut scrubbed = String::new();
    let (mut cursor, mut kept_from) = (0, 0);
    while let Some(field) = FIELD.find_at(text, cursor) {
        let value = &text[field.end()..];
        let (start, end) = value_range(value);
        cursor = field.end() + end;
        if start != end {
            scrubbed.push_str(&text[kept_from..field.end() + start]);
            scrubbed.push_str(HIDDEN);
            kept_from = cursor;
        }
    }
    scrubbed.push_str(&text[kept_from..]);
    scrubbed
}

pub(super) fn scrub(text: &str, may_be_clipped: bool) -> String {
    // The outer JSON decoder already decodes one layer. Decode embedded ASCII
    // escapes as well, so even an escaped dash or character cannot split a code.
    let decoded = ESCAPED_ASCII.replace_all(text, |c: &regex::Captures<'_>| {
        let byte = u8::from_str_radix(&c[1], 16).expect("two hex digits");
        if (byte.is_ascii_graphic() && !matches!(byte, b'\\' | b'\'' | b'"')) || byte == b' ' {
            char::from(byte).to_string()
        } else {
            c[0].to_owned()
        }
    });
    // The projection can cut a secret before its format is recognizable. Hide
    // the final word of a clipped result, including a dangling JSON escape.
    let clipped = if may_be_clipped {
        let middle = CUT_MIDDLE.replace_all(&decoded, format!("{HIDDEN}${{1}}{HIDDEN}"));
        let ends = CUT_LINE.replace_all(&middle, format!("{HIDDEN}${{1}}"));
        CLIPPED_WORD.replace(&ends, HIDDEN).into_owned().into()
    } else {
        decoded
    };
    let without_keys = PRIVATE_KEY.replace_all(&clipped, HIDDEN);
    let without_values = hide_values(&without_keys);
    let without_lalia = LALIA_CREDENTIAL.replace_all(&without_values, HIDDEN);
    hide_agent_passcodes(&KEY.replace_all(&without_lalia, "${1}[redacted]"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn common_prefixes_do_not_hide_parts_of_ordinary_words() {
        let words = "task-notification risk-based disk-cleanup";
        assert_eq!(scrub(words, false), words);
        assert_eq!(scrub("(sk-madeupExample) token: fakeValue", false), "([redacted]) token: [redacted]");
        assert_eq!(scrub("task-ghp_madeupKeyForTesting0123", false), "task-[redacted]");
        assert_eq!(scrub("prefix01234567-89abcdef-ghjkmnpq-rstvwxyzsuffix", false), "prefix[redacted]suffix");
        assert_eq!(
            scrub("lalia --as maker-1:lp_0123456789abcdefghjk wait", false),
            "lalia --as maker-1:[redacted] wait",
        );
    }

    #[test]
    fn named_values_are_hidden_without_removing_names_or_delimiters() {
        for (original, expected) in [
            ("authToken=ghp_madeupKeyForTesting0123", "authToken=[redacted]"),
            (r#"{"accessToken":"sk-ant-madeupKeyForTesting"}"#, r#"{"accessToken":"[redacted]"}"#),
            ("refreshToken: madeupvalue123", "refreshToken: [redacted]"),
            ("GITHUB_TOKEN=ghp_madeupKeyForTesting0123", "GITHUB_TOKEN=[redacted]"),
            ("client_secret: madeupvalue123", "client_secret: [redacted]"),
            ("DB_PASSWORD=madeupvalue123", "DB_PASSWORD=[redacted]"),
            (r#"\"apiKey\":\"madeupvalue123\""#, r#"\"apiKey\":\"[redacted]\""#),
            (r#"DB_PASSWORD="fake with \"quotes\" and !@#""#, r#"DB_PASSWORD="[redacted]""#),
            (r#"\"password\":\"fake with \\\"quotes\\\" and spaces\""#, r#"\"password\":\"[redacted]\""#),
            (r#"{"password":"fake\u0022value"}"#, r#"{"password":"[redacted]"}"#),
            ("password=[redacted]fakeSuffix", "password=[redacted]"),
        ] {
            assert_eq!(scrub(original, false), expected);
        }
    }
}
