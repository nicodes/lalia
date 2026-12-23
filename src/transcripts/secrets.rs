//! Scrub the entire decoded field before filtering, taking previews or paging it.
use std::sync::LazyLock;

use regex::Regex;

const HIDDEN: &str = "[redacted]";

static ESCAPED_ASCII: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\\+u00([0-7][0-9a-fA-F])").unwrap());
static PRIVATE_KEY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)-----BEGIN [A-Z0-9 ]*PRIVATE KEY(?: BLOCK)?-----.*?(?:-----END [A-Z0-9 ]*PRIVATE KEY(?: BLOCK)?-----|$)").unwrap());
static CREDENTIAL: LazyLock<Regex> = LazyLock::new(|| Regex::new(concat!(
    // Lalia issues passcodes, tokens, and link codes in the same format.
    r"[0-9a-hjkmnp-tv-z]{8}(?:-[0-9a-hjkmnp-tv-z]{8}){3}",
    r"|(?:gh[pousr]_|github_pat_|glpat-|sk-(?:proj-|ant-)?|sk_(?:live|test)_|xox[baprs]-|AIza|npm_)[A-Za-z0-9_-]{5,}",
    r"|eyJ[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+",
    r"|(?:AKIA|ASIA)[A-Z0-9]{16}",
    // Quoted fields can themselves be JSON escaped inside a tool result.
    r#"|(?i-u:(?:passcode|link_code|lalia_session|access_token|api[_-]?key|token)[\\"' ]*[:=][\\"' ]*|Bearer[ ]+)[A-Za-z0-9_./+=-]+"#,
)).unwrap());
static CLIPPED_WORD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[A-Za-z0-9_./+=-]+(?:\\+u[0-9a-fA-F]{0,3})?[\\ \t\r\n]*(?:…|\.{3})?$").unwrap());

pub(super) fn scrub(text: &str, may_be_clipped: bool) -> String {
    // The outer JSON decoder already decodes one layer. Decode embedded ASCII
    // escapes as well, so even an escaped dash or character cannot split a code.
    let decoded = ESCAPED_ASCII.replace_all(text, |c: &regex::Captures<'_>| {
        let byte = u8::from_str_radix(&c[1], 16).expect("two hex digits");
        if byte.is_ascii_graphic() || byte == b' ' {
            char::from(byte).to_string()
        } else {
            c[0].to_owned()
        }
    });
    // The projection can cut a secret before its format is recognizable. Hide
    // the final word of a clipped result, including a dangling JSON escape.
    let clipped = if may_be_clipped {
        CLIPPED_WORD.replace(&decoded, HIDDEN)
    } else {
        decoded
    };
    let without_keys = PRIVATE_KEY.replace_all(&clipped, HIDDEN);
    CREDENTIAL.replace_all(&without_keys, HIDDEN).into_owned()
}
