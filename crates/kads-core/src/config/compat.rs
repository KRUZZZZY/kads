//! Config version gate and lenient reading (D-117).
//!
//! Every config file may say, at its top before any `[table]`, `kads_min_version = "X.Y.Z"`: a binary
//! older than that refuses the file with one clear line instead of a list of unknown-field errors.
//! The key is taken out of the text before the file is parsed, so the file structs (which deny
//! unknown fields) never see it, and line numbers stay as they are.
//!
//! Read-only readers (`kads status`, `why`, `agents`, the GUI) load leniently: a key this binary does
//! not know is dropped with a warning instead of failing the whole config, so a newer config on disk
//! never blinds the tools the owner looks through. The supervisor and `kads config check` stay strict.

use std::ops::Range;

use toml_edit::{ImDocument, InlineTable, Item, Table, Value};

use super::ConfigError;

/// This binary's version, compared with each file's `kads_min_version`.
pub const KADS_VERSION: &str = env!("CARGO_PKG_VERSION");

/// The top-level key a config file names its minimum binary version with.
pub const MIN_VERSION_KEY: &str = "kads_min_version";

/// How strictly a config set is read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Strictness {
    /// Unknown keys are errors (the supervisor, `kads config check`, every writing command).
    #[default]
    Strict,
    /// Unknown keys are dropped with a warning (read-only readers).
    Lenient,
}

/// `a.b.c` as numbers; missing parts are 0. None when a part is not a number.
pub fn parse_version(text: &str) -> Option<(u64, u64, u64)> {
    let core = text.trim().split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.trim().parse().ok()?;
    let minor = parts.next().map_or(Some(0), |p| p.trim().parse().ok())?;
    let patch = parts.next().map_or(Some(0), |p| p.trim().parse().ok())?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

/// Takes `kads_min_version` out of `text` (its line is blanked, so later line numbers hold) and
/// checks it against `binary`. Returns the text to parse. A file that needs a newer binary is an
/// error naming both versions; a value that is not a version is an error at its line.
pub fn take_min_version(file: &str, text: &str, binary: &str) -> Result<String, ConfigError> {
    let mut out = String::with_capacity(text.len());
    let mut in_table = false;
    let mut found: Option<(usize, String)> = None;
    for (i, line) in text.split_inclusive('\n').enumerate() {
        let trimmed = line.trim_start();
        if trimmed.starts_with('[') {
            in_table = true;
        }
        if !in_table && found.is_none() {
            if let Some(value) = min_version_value(trimmed) {
                found = Some((i + 1, value));
                out.push_str(if line.ends_with('\n') { "\n" } else { "" });
                continue;
            }
        }
        out.push_str(line);
    }
    let Some((line, value)) = found else {
        return Ok(out);
    };
    let err = |message: String| ConfigError { file: file.to_string(), line, col: 1, message };
    let Some(need) = parse_version(&value) else {
        return Err(err(format!("{MIN_VERSION_KEY} = \"{value}\" is not a version (write it as \"X.Y.Z\")")));
    };
    let have = parse_version(binary).unwrap_or((0, 0, 0));
    if have < need {
        return Err(err(format!(
            "this file needs kads {value} or newer ({MIN_VERSION_KEY}); this binary is {binary}. \
             Install the newer binary first, or roll the file back"
        )));
    }
    Ok(out)
}

/// The string value of a `kads_min_version = "..."` line, or None when the line is not that key.
fn min_version_value(trimmed: &str) -> Option<String> {
    let rest = trimmed.strip_prefix(MIN_VERSION_KEY)?.trim_start();
    let rest = rest.strip_prefix('=')?.trim();
    let rest = rest.split('#').next().unwrap_or("").trim();
    let unquoted = rest
        .strip_prefix('"')
        .and_then(|r| r.strip_suffix('"'))
        .or_else(|| rest.strip_prefix('\'').and_then(|r| r.strip_suffix('\'')))?;
    Some(unquoted.to_string())
}

/// The byte range of the key-value pair whose key starts at `key_at` (the span toml reports for an
/// unknown field), widened over an inline table's separating comma. None when no key starts there.
pub fn key_value_range(text: &str, key_at: usize) -> Option<Range<usize>> {
    let doc = ImDocument::parse(text.to_string()).ok()?;
    let found = find_in_table(doc.as_table(), key_at)?;
    Some(widen_over_comma(text, found))
}

fn find_in_table(t: &Table, at: usize) -> Option<Range<usize>> {
    for (k, item) in t.iter() {
        if let (Some(key), Some(val)) = (t.key(k).and_then(|k| k.span()), item.span()) {
            if key.start == at || key.contains(&at) {
                return Some(key.start..val.end);
            }
        }
        if let Some(r) = find_in_item(item, at) {
            return Some(r);
        }
    }
    None
}

fn find_in_item(item: &Item, at: usize) -> Option<Range<usize>> {
    match item {
        Item::Table(t) => find_in_table(t, at),
        Item::ArrayOfTables(a) => a.iter().find_map(|t| find_in_table(t, at)),
        Item::Value(v) => find_in_value(v, at),
        Item::None => None,
    }
}

fn find_in_value(v: &Value, at: usize) -> Option<Range<usize>> {
    match v {
        Value::InlineTable(t) => find_in_inline(t, at),
        Value::Array(a) => a.iter().find_map(|v| find_in_value(v, at)),
        _ => None,
    }
}

fn find_in_inline(t: &InlineTable, at: usize) -> Option<Range<usize>> {
    for (k, v) in t.iter() {
        if let (Some(key), Some(val)) = (t.key(k).and_then(|k| k.span()), v.span()) {
            if key.start == at || key.contains(&at) {
                return Some(key.start..val.end);
            }
        }
        if let Some(r) = find_in_value(v, at) {
            return Some(r);
        }
    }
    None
}

/// An inline-table entry leaves a stray comma when cut alone: take the comma after it, or else the
/// one before it. A line entry has neither and is returned as it is.
fn widen_over_comma(text: &str, r: Range<usize>) -> Range<usize> {
    let bytes = text.as_bytes();
    let mut end = r.end;
    while end < bytes.len() && (bytes[end] == b' ' || bytes[end] == b'\t') {
        end += 1;
    }
    if end < bytes.len() && bytes[end] == b',' {
        return r.start..end + 1;
    }
    let mut start = r.start;
    while start > 0 && (bytes[start - 1] == b' ' || bytes[start - 1] == b'\t') {
        start -= 1;
    }
    if start > 0 && bytes[start - 1] == b',' {
        return start - 1..r.end;
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_compare_numerically() {
        assert!(parse_version("0.10.0") > parse_version("0.9.9"));
        assert_eq!(parse_version("1.2"), Some((1, 2, 0)));
        assert_eq!(parse_version("1.2.3-dev"), Some((1, 2, 3)));
        assert_eq!(parse_version("x"), None);
    }

    #[test]
    fn the_key_is_blanked_and_line_numbers_hold() {
        let text = "# head\nkads_min_version = \"0.1.0\"\n[repo]\nname = \"x\"\n";
        let out = take_min_version("repo.toml", text, "0.2.0").unwrap();
        assert_eq!(out, "# head\n\n[repo]\nname = \"x\"\n");
    }

    #[test]
    fn a_newer_requirement_is_refused_with_both_versions() {
        let e = take_min_version("lanes.toml", "kads_min_version = \"9.0.0\"\n", "0.2.0").unwrap_err();
        assert_eq!((e.file.as_str(), e.line), ("lanes.toml", 1));
        assert!(e.message.contains("needs kads 9.0.0 or newer"), "{}", e.message);
        assert!(e.message.contains("this binary is 0.2.0"), "{}", e.message);
    }

    #[test]
    fn a_key_inside_a_table_is_not_taken() {
        let text = "[repo]\nkads_min_version = \"9.0.0\"\n";
        assert_eq!(take_min_version("repo.toml", text, "0.2.0").unwrap(), text);
    }

    #[test]
    fn a_bad_value_is_an_error() {
        let e = take_min_version("repo.toml", "kads_min_version = \"soon\"\n", "0.2.0").unwrap_err();
        assert!(e.message.contains("is not a version"));
    }

    #[test]
    fn key_ranges_cover_line_and_inline_entries() {
        let text = "[a]\nx = 1\nnew = [1,\n 2]\nlim = { a = 1, nope = 2 }\n";
        let at = text.find("new").unwrap();
        let r = key_value_range(text, at).unwrap();
        assert_eq!(&text[r], "new = [1,\n 2]");
        let at = text.find("nope").unwrap();
        let r = key_value_range(text, at).unwrap();
        assert_eq!(&text[r], ", nope = 2");
    }
}
