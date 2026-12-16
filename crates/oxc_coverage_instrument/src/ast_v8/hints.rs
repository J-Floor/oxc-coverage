//! Coverage ignore hints (`/* istanbul ignore next */`, `/* v8 ignore start */`, ...)
//! with `ast-v8-to-istanbul` semantics.

use rustc_hash::FxHashSet;

use super::estree::Comment;

/// What an `ignore` comment applies to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HintKind {
    If,
    Else,
    Next,
    File,
}

/// A hint and the offset of the first token after it (the node it applies to
/// starts there).
#[derive(Debug, Clone, Copy)]
pub struct Hint {
    pub kind: HintKind,
    pub applies_at: u32,
}

const TOOLS: [&str; 4] = ["istanbul", "c8", "v8", "node:coverage"];

/// `getIgnoreHints`: the if/else/next hints of `code`, or a single `File`
/// hint when any comment says `ignore file`.
pub fn ignore_hints(code: &str, comments: &[Comment]) -> Vec<Hint> {
    let mut hints = Vec::new();
    for comment in comments {
        let text = &code[comment.byte_start as usize..comment.byte_end as usize];
        let Some(kind) = comment_hint(text) else { continue };
        if kind == HintKind::File {
            return vec![Hint { kind, applies_at: 0 }];
        }
        let after = skip_whitespace(code, comment.byte_end as usize);
        hints.push(Hint { kind, applies_at: comment.end + after });
    }
    hints
}

/// The hint at `offset`, as `getIgnoreHint` finds it (the first match).
pub fn hint_at(hints: &[Hint], offset: u32) -> Option<HintKind> {
    hints.iter().find(|hint| hint.applies_at == offset).map(|hint| hint.kind)
}

fn comment_hint(text: &str) -> Option<HintKind> {
    let mut body = text;
    body = body.strip_prefix("/**").unwrap_or(body);
    body = body.strip_prefix("/*").unwrap_or(body);
    body = body.strip_suffix("**/").unwrap_or(body);
    body = body.strip_suffix("*/").unwrap_or(body);
    body = body.strip_prefix("//").unwrap_or(body);
    let word = match_tool_ignore(body.trim_start_matches(is_js_space))?;
    match word {
        "if" => Some(HintKind::If),
        "else" => Some(HintKind::Else),
        "next" => Some(HintKind::Next),
        "file" => Some(HintKind::File),
        _ => None,
    }
}

/// Matches `(istanbul|c8|v8|node:coverage)\s+ignore\s+(\w+)(?=\W|$)` at the
/// start of `text` and returns the last word.
fn match_tool_ignore(text: &str) -> Option<&str> {
    let rest = TOOLS.iter().find_map(|tool| text.strip_prefix(tool))?;
    let rest = strip_spaces(rest)?;
    let rest = rest.strip_prefix("ignore")?;
    let rest = strip_spaces(rest)?;
    let end = rest.find(|c: char| !is_word(c)).unwrap_or(rest.len());
    Some(&rest[..end])
}

fn strip_spaces(text: &str) -> Option<&str> {
    let trimmed = text.trim_start_matches(is_js_space);
    (trimmed.len() < text.len()).then_some(trimmed)
}

const fn is_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// JavaScript's `\s`.
fn is_js_space(c: char) -> bool {
    c.is_whitespace() || c == '\u{feff}'
}

/// UTF-16 length of the js-tokens `WhiteSpace` / `LineTerminatorSequence`
/// tokens starting at `byte`.
fn skip_whitespace(code: &str, byte: usize) -> u32 {
    let mut units = 0u32;
    for c in code[byte..].chars() {
        let space = matches!(
            c,
            '\t' | '\u{b}' | '\u{c}' | '\u{feff}' | '\r' | '\n' | '\u{2028}' | '\u{2029}'
        ) || is_space_separator(c);
        if !space {
            break;
        }
        units += u32::try_from(c.len_utf16()).unwrap_or(2);
    }
    units
}

/// Unicode `Zs`.
fn is_space_separator(c: char) -> bool {
    matches!(
        c,
        ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}' | '\u{202f}' | '\u{205f}' | '\u{3000}'
    )
}

/// `getIgnoredLines`: the 1-based lines inside `ignore start` / `ignore stop`
/// comments of an original source.
pub fn ignored_lines(text: Option<&str>) -> FxHashSet<u32> {
    let mut ranges: Vec<(u32, Option<u32>)> = Vec::new();
    let mut line_count = 0u32;
    let Some(text) = text else { return FxHashSet::default() };
    for line in text.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        line_count += 1;
        match start_stop(line) {
            Some("stop") => {
                if let Some(last) = ranges.last_mut()
                    && last.1.is_none()
                {
                    last.1 = Some(line_count);
                }
            }
            Some(_) => ranges.push((line_count, None)),
            None => {}
        }
    }
    let mut lines = FxHashSet::default();
    for (start, stop) in ranges {
        let mut line = start;
        loop {
            if stop.is_some_and(|stop| line > stop) {
                break;
            }
            lines.insert(line);
            if line >= line_count {
                break;
            }
            line += 1;
        }
    }
    lines
}

/// Unanchored `(istanbul|c8|v8|node:coverage)\s+ignore\s+(start|stop)(?=\W|$)`.
fn start_stop(line: &str) -> Option<&'static str> {
    for (index, _) in line.char_indices() {
        let Some(word) = match_tool_ignore(&line[index..]) else { continue };
        if word == "start" {
            return Some("start");
        }
        if word == "stop" {
            return Some("stop");
        }
    }
    None
}
