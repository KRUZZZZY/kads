//! Scope guard for a bug-fix patch (PY `qwen/scope_guard.py`, D-68).
//!
//! Reviewers send work back as out-of-scope when a fix changes behaviour outside its finding, and each
//! bounce costs a rework round. This check reads the file list and the diff stat of the unit's branch
//! and adds one pre-submit row when product files are outside the finding's neighbourhood or the patch
//! is large.
//!
//! A changed product file (`[negctl].product_globs`, minus `not_product_globs`) is in scope when it is
//! - a file named by the finding (`resolved_path` or `file`, or a batch companion's), or sits in the
//!   same directory as one,
//! - the header or implementation sibling of one (same stem, `Test`/`Tests` suffix ignored),
//! - named in the fixer's report (a path ending in a source or build extension),
//! - a `CMakeLists.txt`.
//!
//! Feature units are never checked. Off unless `[scope_guard].enabled`.

use std::collections::HashSet;
use std::path::{Component, Path};
use std::sync::OnceLock;

use crate::checks::Level;
use crate::glob::any_match;
use kads_core::config::repo::ScopeGuardCfg;
use kads_core::model::UnitKind;
use regex::Regex;
use serde_json::Value;

/// What `checks::submit_check` needs to run the guard: the config and the finding's files.
#[derive(Debug, Clone)]
pub struct ScopeInput<'a> {
    pub cfg: &'a ScopeGuardCfg,
    pub finding: Vec<String>,
}

/// The scope input for a unit, or `None` when the guard is off, the unit is a feature, or the unit
/// names no file.
pub fn scope_for<'a>(cfg: &'a ScopeGuardCfg, kind: UnitKind, data: &Value) -> Option<ScopeInput<'a>> {
    if !cfg.enabled || kind == UnitKind::Feature {
        return None;
    }
    let finding = finding_files(data);
    (!finding.is_empty()).then_some(ScopeInput { cfg, finding })
}

/// The files a unit's finding names: `resolved_path` (else `file`) of the unit and of each `batch`
/// companion, in that order.
pub fn finding_files(data: &Value) -> Vec<String> {
    let mut out = Vec::new();
    let own = std::iter::once(data);
    let batch = data.get("batch").and_then(Value::as_array).into_iter().flatten();
    for item in own.chain(batch) {
        let path = ["resolved_path", "file"]
            .iter()
            .filter_map(|k| item.get(*k).and_then(Value::as_str))
            .map(str::trim)
            .find(|s| !s.is_empty());
        if let Some(p) = path {
            out.push(normal_path(p));
        }
    }
    out
}

struct Patterns {
    path_in_text: Regex,
}

fn patterns() -> &'static Patterns {
    static P: OnceLock<Patterns> = OnceLock::new();
    P.get_or_init(|| Patterns {
        path_in_text: Regex::new(r"[\w./+-]+\.(?:cpp|h|hpp|cc|c|txt|cmake|py|lua)\b").expect("path"),
    })
}

/// A repo-relative path with `.` components dropped (`./src/x.cpp` becomes `src/x.cpp`).
fn normal_path(p: &str) -> String {
    Path::new(p)
        .components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn dir_of(p: &str) -> String {
    Path::new(p).parent().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default()
}

fn name_of(p: &str) -> String {
    Path::new(p).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// The file stem with a trailing `Test` or `Tests` removed (`MixerTests` becomes `Mixer`).
fn stem(p: &str) -> String {
    let s = Path::new(p).file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    if let Some(x) = s.strip_suffix("Tests") {
        x.to_string()
    } else if let Some(x) = s.strip_suffix("Test") {
        x.to_string()
    } else {
        s
    }
}

fn is_product(path: &str, product: &[String], not_product: &[String]) -> bool {
    any_match(product, path) && !any_match(not_product, path)
}

/// The changed product files outside the finding's neighbourhood and not named in the report.
pub fn out_of_scope(
    changed: &[String],
    finding: &[String],
    report: &str,
    product: &[String],
    not_product: &[String],
) -> Vec<String> {
    let named: Vec<String> = patterns()
        .path_in_text
        .find_iter(report)
        .map(|m| normal_path(m.as_str()))
        .collect();
    let dirs: HashSet<String> = finding.iter().map(|f| dir_of(f)).collect();
    let stems: HashSet<String> = finding.iter().map(|f| stem(f)).collect();
    let mut out = Vec::new();
    for f in changed {
        if !is_product(f, product, not_product) {
            continue;
        }
        if finding.contains(f) || dirs.contains(&dir_of(f)) || stems.contains(&stem(f)) || name_of(f) == "CMakeLists.txt" {
            continue;
        }
        let is_named = named.contains(f)
            || named
                .iter()
                .any(|n| n.contains('/') && (f.ends_with(&format!("/{n}")) || n.ends_with(&format!("/{f}"))));
        if is_named {
            continue;
        }
        out.push(f.clone());
    }
    out
}

/// Added plus deleted lines of the product files in a `git diff --numstat` output. Binary rows
/// (`-`) count nothing.
pub fn product_lines(numstat: &str, product: &[String], not_product: &[String]) -> u64 {
    let mut total = 0u64;
    for line in numstat.lines() {
        let parts: Vec<&str> = line.split('\t').collect();
        if parts.len() != 3 || !is_product(parts[2], product, not_product) {
            continue;
        }
        if let (Ok(added), Ok(deleted)) = (parts[0].parse::<u64>(), parts[1].parse::<u64>()) {
            total += added + deleted;
        }
    }
    total
}

/// `None` when there is nothing to say, else the row's level (WARN, or FAIL in fail mode) and detail.
pub fn evaluate(
    cfg: &ScopeGuardCfg,
    finding: &[String],
    changed: &[String],
    numstat: &str,
    report: &str,
    product: &[String],
    not_product: &[String],
) -> Option<(Level, String)> {
    if !cfg.enabled || finding.is_empty() {
        return None;
    }
    let bad = out_of_scope(changed, finding, report, product, not_product);
    let lines = product_lines(numstat, product, not_product);
    let mut notes = Vec::new();
    if !bad.is_empty() {
        let shown = bad.iter().take(5).cloned().collect::<Vec<_>>().join(", ");
        let more = if bad.len() > 5 { " ..." } else { "" };
        notes.push(format!(
            "product files outside the finding's neighbourhood and not named in the report: {shown}{more} - say in the report why each must change, or revert it (reviewers reject unexplained scope growth)"
        ));
    }
    if lines > cfg.max_product_lines {
        notes.push(format!(
            "{lines} product lines changed (limit {}): is this one fix, or should part of it be a separate issue?",
            cfg.max_product_lines
        ));
    }
    if notes.is_empty() {
        return None;
    }
    let level = if cfg.fail { Level::Fail } else { Level::Warn };
    Some((level, notes.join("; ")))
}
