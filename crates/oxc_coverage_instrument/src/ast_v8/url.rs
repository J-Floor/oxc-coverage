//! `file://` URL and POSIX path helpers with Node.js semantics.

use std::fmt::Write as _;

/// Node's `fileURLToPath` for POSIX.
///
/// # Errors
///
/// A non-`file:` URL, a host other than `localhost`, an encoded `/`, or a
/// path that is not UTF-8 once decoded.
pub fn file_url_to_path(url: &str) -> Result<String, String> {
    let rest = url.strip_prefix("file://").ok_or_else(|| format!("not a file URL: {url}"))?;
    let (host, path) = match rest.find('/') {
        Some(slash) => rest.split_at(slash),
        None => return Err(format!("file URL without a path: {url}")),
    };
    if !host.is_empty() && host != "localhost" {
        return Err(format!("file URL host must be \"localhost\" or empty: {url}"));
    }
    let path = path.split(['?', '#']).next().unwrap_or(path);
    if path.contains("%2f") || path.contains("%2F") {
        return Err(format!("file URL path must not include encoded / characters: {url}"));
    }
    percent_decode(path).ok_or_else(|| format!("file URL path is not valid UTF-8: {url}"))
}

fn percent_decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && index + 2 < bytes.len()
            && let (Some(high), Some(low)) = (hex(bytes[index + 1]), hex(bytes[index + 2]))
        {
            out.push(high * 16 + low);
            index += 3;
            continue;
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8(out).ok()
}

const fn hex(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Node's `path.dirname` for an absolute POSIX path.
pub fn dirname(path: &str) -> &str {
    let trimmed = path.trim_end_matches('/');
    match trimmed.rfind('/') {
        Some(0) => "/",
        Some(index) => &trimmed[..index],
        None => ".",
    }
}

/// Node's `path.resolve(directory, path)` for an absolute `directory`.
pub fn resolve(directory: &str, path: &str) -> String {
    let joined =
        if path.starts_with('/') { path.to_owned() } else { format!("{directory}/{path}") };
    let mut parts: Vec<&str> = Vec::new();
    for part in joined.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            _ => parts.push(part),
        }
    }
    format!("/{}", parts.join("/"))
}

/// `new URL(source, base).href` for the sources of a module served from the
/// `file:` URL `base`, as `@vitest/coverage-v8` rewrites `map.sources`.
pub fn resolve_source_url(source: &str, base: &str) -> String {
    if has_scheme(source) {
        return source.to_owned();
    }
    let base_path = base.strip_prefix("file://").unwrap_or(base);
    let base_path = base_path.split(['?', '#']).next().unwrap_or(base_path);
    let (path, suffix) = match source.find(['?', '#']) {
        Some(index) => source.split_at(index),
        None => (source, ""),
    };
    let absolute = if path.starts_with('/') {
        path.to_owned()
    } else {
        let directory = &base_path[..base_path.rfind('/').map_or(0, |index| index + 1)];
        format!("{directory}{path}")
    };
    let trailing = absolute.ends_with('/');
    let mut normalized = resolve("/", &absolute);
    if trailing && normalized != "/" {
        normalized.push('/');
    }
    format!("file://{}{suffix}", percent_encode_path(&normalized))
}

fn has_scheme(text: &str) -> bool {
    let Some(colon) = text.find(':') else { return false };
    let scheme = &text[..colon];
    !scheme.is_empty()
        && scheme.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
        && scheme.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
}

/// The WHATWG URL path percent-encode set.
fn percent_encode_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for byte in path.bytes() {
        let encode = byte <= 0x20
            || byte >= 0x7f
            || matches!(byte, b'"' | b'#' | b'<' | b'>' | b'?' | b'`' | b'{' | b'}');
        if encode {
            let _ = write!(out, "%{byte:02X}");
        } else {
            out.push(byte as char);
        }
    }
    out
}
