//! The one write path for config edits: apply an edit to a file's text, validate the whole config
//! set, write atomically, then record a `config_change` event with the line diff.

use std::io::ErrorKind;
use std::path::Path;

use anyhow::Result;
use kads_core::config::edit::{apply_edit, apply_edits, write_atomic};
use kads_core::diff::line_diff;
use kads_core::model::EventKind;
use kads_core::records::EventRecord;
use serde_json::json;

use crate::ctx::Ctx;

/// Write `text` to `path` atomically (temp file, fsync, rename).
pub fn write_file(path: &Path, text: &str) -> Result<()> {
    write_atomic(path, text)?;
    Ok(())
}

/// A TOML basic string for `s`, quotes and backslashes escaped.
pub fn toml_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Apply `edit` to the text of `file` in the home directory and commit it.
///
/// - An edit error, or a config set that no longer validates, prints the errors to stderr and
///   returns 1. The file is not touched.
/// - Otherwise the file is written, a `config_change` event (actor `operator`, `summary`, the
///   file and its line diff as data) is appended to the store, and the diff is printed.
/// - An edit that changes nothing writes nothing, records nothing, and returns 0.
pub fn commit(
    ctx: &Ctx,
    file: &str,
    lane: Option<&str>,
    summary: &str,
    edit: impl FnOnce(&str) -> std::result::Result<String, String>,
) -> Result<i32> {
    let old = match std::fs::read_to_string(ctx.path(file)) {
        Ok(text) => text,
        Err(e) if e.kind() == ErrorKind::NotFound => String::new(),
        Err(e) => return Err(anyhow::Error::from(e).context(format!("cannot read {file}"))),
    };
    let new = match edit(&old) {
        Ok(text) => text,
        Err(msg) => {
            eprintln!("{file}: {msg}");
            return Ok(1);
        }
    };
    let set = match apply_edit(&ctx.home, file, &new) {
        Ok(set) => set,
        Err(errs) => {
            for e in &errs {
                eprintln!("{e}");
            }
            eprintln!("{file} not changed");
            return Ok(1);
        }
    };
    let diff = line_diff(&old, &new);
    if diff.is_empty() {
        println!("no change to {file}");
        return Ok(0);
    }
    let mut rec = EventRecord::new(EventKind::ConfigChange, "operator", summary)
        .data(json!({ "file": file, "diff": diff }));
    if let Some(lane) = lane {
        rec = rec.lane(lane);
    }
    let store = ctx.open_store(&set)?;
    store.append_event(&rec)?;
    println!("{summary}");
    print!("{diff}");
    Ok(0)
}

/// Like [`commit`], for an edit that writes several config files as one (a role or step edit that
/// also creates its partner file). `edit` gets the text of `file` and returns the new text of
/// every file it wants written, `file` included. Files whose text does not change are not
/// reported; each changed file gets its own `config_change` event.
pub fn commit_many(
    ctx: &Ctx,
    file: &str,
    lane: Option<&str>,
    summary: &str,
    edit: impl FnOnce(&str) -> std::result::Result<Vec<(String, String)>, String>,
) -> Result<i32> {
    let old_text = read_or_empty(&ctx.path(file))?;
    let edits = match edit(&old_text) {
        Ok(edits) => edits,
        Err(msg) => {
            eprintln!("{file}: {msg}");
            return Ok(1);
        }
    };
    let mut changes: Vec<(String, String, String)> = Vec::with_capacity(edits.len());
    for (name, new) in edits {
        let old = read_or_empty(&ctx.path(&name))?;
        changes.push((name, old, new));
    }
    let writes: Vec<(String, String)> = changes.iter().map(|(n, _, new)| (n.clone(), new.clone())).collect();
    let set = match apply_edits(&ctx.home, &writes) {
        Ok(set) => set,
        Err(errs) => {
            for e in &errs {
                eprintln!("{e}");
            }
            eprintln!("{file} not changed");
            return Ok(1);
        }
    };
    let changed: Vec<(String, String)> = changes
        .iter()
        .filter(|(_, old, new)| old != new)
        .map(|(name, old, new)| (name.clone(), line_diff(old, new)))
        .collect();
    if changed.is_empty() {
        println!("no change to {file}");
        return Ok(0);
    }
    let store = ctx.open_store(&set)?;
    for (name, diff) in &changed {
        let mut rec = EventRecord::new(EventKind::ConfigChange, "operator", summary)
            .data(json!({ "file": name, "diff": diff }));
        if let Some(lane) = lane {
            rec = rec.lane(lane);
        }
        store.append_event(&rec)?;
    }
    println!("{summary}");
    for (_, diff) in &changed {
        print!("{diff}");
    }
    Ok(0)
}

/// The text of `path`, or "" when the file does not exist yet.
fn read_or_empty(path: &Path) -> Result<String> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(text),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(anyhow::Error::from(e).context(format!("cannot read {}", path.display()))),
    }
}
