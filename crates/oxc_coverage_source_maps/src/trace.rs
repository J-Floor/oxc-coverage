//! Source map lookups with `@jridgewell/trace-mapping` 0.3 semantics.
//!
//! `ast-v8-to-istanbul` (the converter behind `@vitest/coverage-v8`) maps
//! every AST node through `originalPositionFor` and widens node ends with
//! `allGeneratedPositionsFor`. Reproducing its output needs the exact search
//! rules of those two functions: segments sorted stably by generated column,
//! greatest-lower-bound lookups that land on the first segment of a column,
//! least-upper-bound lookups that land on the last one, sourceless segments
//! that resolve to nothing, and reverse lookups that return every generated
//! segment of the matched original column in insertion order.
//!
//! Lines are 1-based and columns 0-based UTF-16 code units, as in
//! trace-mapping. A malformed map is an error, never an empty map.

use std::fmt;

/// Search bias for a lookup that does not hit a segment exactly.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TraceBias {
    /// The closest segment at or before the column (trace-mapping's default).
    GreatestLowerBound,
    /// The closest segment at or after the column.
    LeastUpperBound,
}

/// A column needle. `Infinity` sorts after every real column, as trace-mapping's
/// `column: Infinity` lookups do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Column {
    /// A 0-based UTF-16 column.
    At(u32),
    /// Past every column of the line.
    Infinity,
}

/// The original position of a generated position.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TracedPosition {
    /// Index into [`TraceMap::sources`].
    pub source: u32,
    /// 1-based original line.
    pub line: u32,
    /// 0-based original column.
    pub column: u32,
}

/// A generated position (1-based line, 0-based column).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GeneratedPosition {
    /// 1-based generated line.
    pub line: u32,
    /// 0-based generated column.
    pub column: u32,
}

/// Why a source map could not be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraceMapError(pub String);

impl fmt::Display for TraceMapError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid source map: {}", self.0)
    }
}

impl std::error::Error for TraceMapError {}

#[derive(Debug, Clone, Copy)]
struct Segment {
    column: u32,
    /// `None` for a one-field (sourceless) segment.
    source: Option<(u32, u32, u32)>,
}

#[derive(Debug, Clone, Copy)]
struct ReverseSegment {
    original_column: u32,
    generated_line: u32,
    generated_column: u32,
}

/// A decoded source map with trace-mapping lookup semantics.
#[derive(Debug, Clone)]
pub struct TraceMap {
    sources: Vec<Option<String>>,
    resolved_sources: Vec<String>,
    sources_content: Option<Vec<Option<String>>>,
    lines: Vec<Vec<Segment>>,
    /// `by_source[source][original_line - 1]`, sorted stably by original column.
    by_source: Vec<Vec<Vec<ReverseSegment>>>,
}

impl TraceMap {
    /// Parse a version 3 source map from JSON. `sources` resolve against
    /// `sourceRoot` the way trace-mapping does when no map URL is given.
    ///
    /// # Errors
    ///
    /// Returns [`TraceMapError`] when the JSON is not a source map, when
    /// `mappings` is not a string, when a segment does not have 1, 4 or 5
    /// fields, when a VLQ is malformed, or when a segment points at a source
    /// index or position that does not exist.
    pub fn from_json(json: &str) -> Result<Self, TraceMapError> {
        let value: serde_json::Value =
            serde_json::from_str(json).map_err(|error| TraceMapError(error.to_string()))?;
        Self::from_value(&value)
    }

    /// Like [`TraceMap::from_json`], from an already parsed JSON value.
    ///
    /// # Errors
    ///
    /// See [`TraceMap::from_json`].
    pub fn from_value(value: &serde_json::Value) -> Result<Self, TraceMapError> {
        let object = value.as_object().ok_or_else(|| TraceMapError("not an object".into()))?;
        if object.contains_key("sections") {
            return Err(TraceMapError("sectioned source maps are not supported".into()));
        }
        let sources = string_list(object.get("sources"), "sources")?;
        let source_root = object.get("sourceRoot").and_then(serde_json::Value::as_str);
        let prefix = match source_root {
            Some(root) if !root.is_empty() => format!("{root}/"),
            _ => String::new(),
        };
        let resolved_sources = sources
            .iter()
            .map(|source| resolve_uri(&format!("{prefix}{}", source.as_deref().unwrap_or(""))))
            .collect();
        let sources_content = match object.get("sourcesContent") {
            None | Some(serde_json::Value::Null) => None,
            Some(list) => Some(string_list(Some(list), "sourcesContent")?),
        };
        let mappings = object
            .get("mappings")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| TraceMapError("`mappings` is not a string".into()))?;
        let lines = decode_mappings(mappings, sources.len())?;
        let by_source = build_by_source(&lines, sources.len());
        Ok(Self { sources, resolved_sources, sources_content, lines, by_source })
    }

    /// `createEmptySourceMap` of `ast-v8-to-istanbul`: `code` mapped onto
    /// itself, one segment per word, per whitespace code unit and per other
    /// code unit.
    pub fn identity(filename: &str, code: &str) -> Self {
        let lines: Vec<Vec<Segment>> = code
            .split('\n')
            .enumerate()
            .map(|(line, text)| {
                let line = u32::try_from(line).unwrap_or(u32::MAX);
                let mut segments = Vec::new();
                let mut column = 0u32;
                let mut in_word = false;
                for unit in text.encode_utf16() {
                    let word = unit < 0x80 && {
                        let byte = u8::try_from(unit).unwrap_or_default();
                        byte.is_ascii_alphanumeric() || byte == b'_'
                    };
                    if !(word && in_word) {
                        segments.push(Segment { column, source: Some((0, line, column)) });
                    }
                    in_word = word;
                    column += 1;
                }
                segments
            })
            .collect();
        let by_source = build_by_source(&lines, 1);
        Self {
            sources: vec![Some(filename.to_owned())],
            resolved_sources: vec![resolve_uri(filename)],
            sources_content: Some(vec![Some(code.to_owned())]),
            lines,
            by_source,
        }
    }

    /// The raw `sources` entries.
    pub fn sources(&self) -> &[Option<String>] {
        &self.sources
    }

    /// `sources` resolved against `sourceRoot`.
    pub fn resolved_sources(&self) -> &[String] {
        &self.resolved_sources
    }

    /// trace-mapping's `sourceIndex`: a raw source first, then a resolved one.
    pub fn source_index(&self, source: &str) -> Option<usize> {
        self.sources
            .iter()
            .position(|raw| raw.as_deref() == Some(source))
            .or_else(|| self.resolved_sources.iter().position(|resolved| resolved == source))
    }

    /// trace-mapping's `sourceContentFor`.
    pub fn source_content_for(&self, source: &str) -> Option<&str> {
        let contents = self.sources_content.as_ref()?;
        contents.get(self.source_index(source)?)?.as_deref()
    }

    /// trace-mapping's `originalPositionFor`. `line` is 1-based.
    pub fn original_position_for(
        &self,
        line: u32,
        column: Column,
        bias: TraceBias,
    ) -> Option<TracedPosition> {
        let segments = self.lines.get(line.checked_sub(1)? as usize)?;
        let index = trace_segment(segments, column, bias)?;
        let (source, original_line, original_column) = segments[index].source?;
        Some(TracedPosition { source, line: original_line + 1, column: original_column })
    }

    /// trace-mapping's `allGeneratedPositionsFor` with its default
    /// least-upper-bound bias. `source` is a raw or resolved source, `line` is
    /// 1-based.
    pub fn all_generated_positions_for(
        &self,
        source: &str,
        line: u32,
        column: u32,
    ) -> Vec<GeneratedPosition> {
        let Some(index) = self.source_index(source) else { return Vec::new() };
        let Some(segments) =
            line.checked_sub(1).and_then(|line| self.by_source[index].get(line as usize))
        else {
            return Vec::new();
        };
        let (mut min, found) = binary_search(segments, column, |s| s.original_column);
        if !found {
            min += 1;
        }
        let Ok(min) = usize::try_from(min) else { return Vec::new() };
        if min >= segments.len() {
            return Vec::new();
        }
        let matched = if found { column } else { segments[min].original_column };
        let min = lower_bound(segments, matched, min, |s| s.original_column);
        let max = upper_bound(segments, matched, min, |s| s.original_column);
        segments[min..=max]
            .iter()
            .map(|s| GeneratedPosition { line: s.generated_line + 1, column: s.generated_column })
            .collect()
    }
}

fn string_list(
    value: Option<&serde_json::Value>,
    field: &str,
) -> Result<Vec<Option<String>>, TraceMapError> {
    let Some(serde_json::Value::Array(items)) = value else {
        return Err(TraceMapError(format!("`{field}` is not an array")));
    };
    items
        .iter()
        .map(|item| match item {
            serde_json::Value::Null => Ok(None),
            serde_json::Value::String(text) => Ok(Some(text.clone())),
            _ => Err(TraceMapError(format!("`{field}` holds a non-string entry"))),
        })
        .collect()
}

fn trace_segment(segments: &[Segment], column: Column, bias: TraceBias) -> Option<usize> {
    let needle = match column {
        Column::At(column) => u64::from(column),
        Column::Infinity => u64::MAX,
    };
    let (mut index, found) = binary_search(segments, needle, |s| u64::from(s.column));
    if found {
        index = match bias {
            TraceBias::GreatestLowerBound => {
                lower_bound_index(segments, needle, index, |s| u64::from(s.column))
            }
            TraceBias::LeastUpperBound => {
                upper_bound_index(segments, needle, index, |s| u64::from(s.column))
            }
        };
    } else if bias == TraceBias::LeastUpperBound {
        index += 1;
    }
    let index = usize::try_from(index).ok()?;
    (index < segments.len()).then_some(index)
}

/// trace-mapping's `binarySearch`: the matching index and `true`, or the
/// index of the last smaller element (`-1` when none) and `false`.
fn binary_search<T, K: Ord + Copy>(items: &[T], needle: K, key: impl Fn(&T) -> K) -> (i64, bool) {
    let mut low: i64 = 0;
    let mut high: i64 = i64::try_from(items.len()).unwrap_or(i64::MAX) - 1;
    while low <= high {
        let mid = low + ((high - low) >> 1);
        let probe = key(&items[usize::try_from(mid).unwrap_or_default()]);
        match probe.cmp(&needle) {
            std::cmp::Ordering::Equal => return (mid, true),
            std::cmp::Ordering::Less => low = mid + 1,
            std::cmp::Ordering::Greater => high = mid - 1,
        }
    }
    (low - 1, false)
}

fn lower_bound_index<T, K: Eq>(items: &[T], needle: K, index: i64, key: impl Fn(&T) -> K) -> i64 {
    let mut index = usize::try_from(index).unwrap_or_default();
    while index > 0 && key(&items[index - 1]) == needle {
        index -= 1;
    }
    i64::try_from(index).unwrap_or_default()
}

fn upper_bound_index<T, K: Eq>(items: &[T], needle: K, index: i64, key: impl Fn(&T) -> K) -> i64 {
    let mut index = usize::try_from(index).unwrap_or_default();
    while index + 1 < items.len() && key(&items[index + 1]) == needle {
        index += 1;
    }
    i64::try_from(index).unwrap_or_default()
}

fn lower_bound<T>(items: &[T], needle: u32, index: usize, key: impl Fn(&T) -> u32) -> usize {
    let mut index = index;
    while index > 0 && key(&items[index - 1]) == needle {
        index -= 1;
    }
    index
}

fn upper_bound<T>(items: &[T], needle: u32, index: usize, key: impl Fn(&T) -> u32) -> usize {
    let mut index = index;
    while index + 1 < items.len() && key(&items[index + 1]) == needle {
        index += 1;
    }
    index
}

fn build_by_source(lines: &[Vec<Segment>], source_count: usize) -> Vec<Vec<Vec<ReverseSegment>>> {
    let mut by_source: Vec<Vec<Vec<ReverseSegment>>> = vec![Vec::new(); source_count];
    for (generated_line, segments) in lines.iter().enumerate() {
        for segment in segments {
            let Some((source, line, column)) = segment.source else { continue };
            let per_line = &mut by_source[source as usize];
            let line = line as usize;
            if per_line.len() <= line {
                per_line.resize_with(line + 1, Vec::new);
            }
            per_line[line].push(ReverseSegment {
                original_column: column,
                generated_line: u32::try_from(generated_line).unwrap_or(u32::MAX),
                generated_column: segment.column,
            });
        }
    }
    for per_line in &mut by_source {
        for segments in per_line {
            segments.sort_by_key(|s| s.original_column);
        }
    }
    by_source
}

/// `@jridgewell/sourcemap-codec` `decode`, with every line sorted stably by
/// generated column. Unlike the codec, a malformed segment is an error.
fn decode_mappings(
    mappings: &str,
    source_count: usize,
) -> Result<Vec<Vec<Segment>>, TraceMapError> {
    let mut lines = Vec::new();
    let mut state = [0i64; 4];
    for line_text in mappings.split(';') {
        let mut segments = Vec::new();
        let mut generated_column = 0i64;
        for segment_text in line_text.split(',') {
            if segment_text.is_empty() {
                continue;
            }
            let fields = decode_vlq_fields(segment_text)?;
            generated_column += fields[0];
            let column = to_u32(generated_column, "generated column")?;
            let source = match fields.len() {
                1 => None,
                4 | 5 => {
                    for (slot, delta) in state.iter_mut().zip(&fields[1..4]) {
                        *slot += delta;
                    }
                    let source = to_u32(state[0], "source index")?;
                    if source as usize >= source_count {
                        return Err(TraceMapError(format!(
                            "segment points at source {source} of {source_count}"
                        )));
                    }
                    if fields.len() == 5 {
                        state[3] += fields[4];
                    }
                    Some((
                        source,
                        to_u32(state[1], "original line")?,
                        to_u32(state[2], "original column")?,
                    ))
                }
                count => {
                    return Err(TraceMapError(format!("segment with {count} fields")));
                }
            };
            segments.push(Segment { column, source });
        }
        segments.sort_by_key(|s| s.column);
        lines.push(segments);
    }
    Ok(lines)
}

fn to_u32(value: i64, what: &str) -> Result<u32, TraceMapError> {
    u32::try_from(value).map_err(|_| TraceMapError(format!("{what} {value} is out of range")))
}

fn decode_vlq_fields(text: &str) -> Result<Vec<i64>, TraceMapError> {
    let mut fields = Vec::with_capacity(5);
    let mut value: i64 = 0;
    let mut shift = 0u32;
    let mut pending = false;
    for byte in text.bytes() {
        let digit = base64_digit(byte).ok_or_else(|| {
            TraceMapError(format!("invalid base64 VLQ character {:?}", byte as char))
        })?;
        value |= i64::from(digit & 31) << shift;
        pending = true;
        if digit & 32 == 0 {
            let magnitude = value >> 1;
            fields.push(if value & 1 == 1 { -magnitude } else { magnitude });
            value = 0;
            shift = 0;
            pending = false;
        } else {
            shift += 5;
            if shift > 60 {
                return Err(TraceMapError("VLQ value too large".into()));
            }
        }
    }
    if pending {
        return Err(TraceMapError("truncated VLQ value".into()));
    }
    Ok(fields)
}

fn base64_digit(byte: u8) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

/// `@jridgewell/resolve-uri` with an empty base: normalizes `.` and `..`
/// segments of a URL path, an absolute path or a relative path.
fn resolve_uri(input: &str) -> String {
    if let Some(scheme_end) = url_scheme_end(input) {
        let (scheme, rest) = input.split_at(scheme_end);
        let (authority, path) = match rest.strip_prefix("//") {
            Some(after) => {
                let slash = after.find('/').unwrap_or(after.len());
                (format!("//{}", &after[..slash]), &after[slash..])
            }
            None => (String::new(), rest),
        };
        let (path, suffix) = split_query(path);
        return format!("{scheme}{authority}{}{suffix}", normalize_path(path, true));
    }
    let (path, suffix) = split_query(input);
    format!("{}{suffix}", normalize_path(path, path.starts_with('/')))
}

fn split_query(path: &str) -> (&str, &str) {
    let end = path.find(['?', '#']).unwrap_or(path.len());
    path.split_at(end)
}

fn url_scheme_end(input: &str) -> Option<usize> {
    let colon = input.find(':')?;
    let scheme = &input[..colon];
    let valid = scheme.len() > 1
        && scheme.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
        && scheme.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
    valid.then_some(colon + 1)
}

fn normalize_path(path: &str, absolute: bool) -> String {
    let trailing_slash = path.ends_with('/') || path.ends_with("/.") || path.ends_with("/..");
    let mut parts: Vec<&str> = Vec::new();
    let mut leading_parents = 0usize;
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if parts.pop().is_none() && !absolute {
                    leading_parents += 1;
                }
            }
            _ => parts.push(part),
        }
    }
    let mut out = String::with_capacity(path.len());
    if absolute {
        out.push('/');
    }
    for _ in 0..leading_parents {
        out.push_str("../");
    }
    out.push_str(&parts.join("/"));
    if trailing_slash && !parts.is_empty() {
        out.push('/');
    }
    out
}
