//! Finds `@username` in Markdown, ignoring code and email addresses.

use pulldown_cmark::{Event, Options, Parser};

pub const MAX_NAME: usize = 32;

/// The lower-cased handles mentioned in `markdown`, each once, in order of appearance.
pub fn parse(markdown: &str) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    for handle in scan(&prose(markdown)) {
        if !found.contains(&handle) {
            found.push(handle);
        }
    }
    found
}

/// The document's visible prose. Code becomes a placeholder and blocks are kept apart, so
/// text on either side of them never joins up.
fn prose(markdown: &str) -> String {
    let options = Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH;
    let mut out = String::with_capacity(markdown.len());
    let mut in_code = false;
    for event in Parser::new_ext(markdown, options) {
        match event {
            Event::Start(pulldown_cmark::Tag::CodeBlock(_)) => in_code = true,
            Event::End(pulldown_cmark::TagEnd::CodeBlock) => in_code = false,
            Event::Text(t) | Event::Html(t) | Event::InlineHtml(t) if !in_code => out.push_str(&t),
            Event::Code(_) => out.push('\u{fffc}'),
            Event::SoftBreak | Event::HardBreak | Event::Rule => out.push('\n'),
            Event::Start(tag) if is_block(&tag) => out.push('\n'),
            _ => {}
        }
    }
    out
}

fn is_block(tag: &pulldown_cmark::Tag) -> bool {
    use pulldown_cmark::Tag::*;
    !matches!(tag, Emphasis | Strong | Strikethrough | Link { .. } | Image { .. })
}

fn scan(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let word = |c: char| c.is_alphanumeric() || c == '_';
    let mut found = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let standalone = i == 0 || !(word(chars[i - 1]) || matches!(chars[i - 1], '@' | '.' | '-' | '+' | '/'));
        if chars[i] != '@' || !standalone {
            i += 1;
            continue;
        }
        let start = i + 1;
        let mut end = start;
        while end < chars.len() && (chars[end].is_ascii_alphanumeric() || matches!(chars[end], '_' | '-')) {
            end += 1;
        }
        i = end.max(i + 1);
        // `@scope/package` is a package name and `@me@host` an address, not a person.
        let next = chars.get(end).copied();
        let after = chars.get(end + 1).copied().is_some_and(word);
        if next.is_some_and(word) || next == Some('@') || (next == Some('/') && after) {
            continue;
        }
        let name: String = chars[start..end].iter().collect();
        let name = name.trim_end_matches(['-', '_']).to_ascii_lowercase();
        if !name.is_empty() && name.len() <= MAX_NAME && name.starts_with(|c: char| c.is_ascii_alphanumeric()) {
            found.push(name);
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::parse;

    #[test]
    fn finds_standalone_handles_once_in_any_case() {
        assert_eq!(parse("@Hermes and @atlas, then @HERMES."), ["hermes", "atlas"]);
        assert_eq!(parse("(@hermes) _@atlas_ **@iris**: hi\n\n- @zeus"), ["hermes", "atlas", "iris", "zeus"]);
        assert_eq!(parse("thanks @hermes-- and @a_b-c"), ["hermes", "a_b-c"]);
        assert_eq!(parse("| who |\n|---|\n| @hermes |"), ["hermes"]);
    }

    #[test]
    fn ignores_code_and_addresses() {
        assert!(parse("`@hermes` and ``x @hermes``").is_empty());
        assert!(parse("```\n@hermes\n```\n\n~~~sh\n@atlas\n~~~\n\n    @iris").is_empty());
        assert!(parse("me@hermes.dev <me@hermes.dev> a.@hermes x_@hermes @hermes@example").is_empty());
        assert!(parse("npm i @hermes/core, @ hermes, @@hermes, @").is_empty());
    }

    #[test]
    fn keeps_working_around_code() {
        assert_eq!(parse("run `x` @hermes\n```\n@no\n```\n@atlas"), ["hermes", "atlas"]);
    }
}
