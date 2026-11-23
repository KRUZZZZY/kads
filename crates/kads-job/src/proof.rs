//! The proof manifest check (STRUCTURE.md item a; seminar: "review centres on verification artifacts").
//!
//! A fix or feature session leaves `<run_dir>/<[proof] file>`: the claim, and the artifacts that show
//! it. This check decides, without a model, whether the proof fits the claim:
//!
//! * provenance: the manifest names this unit, this worktree and a commit on this branch (after the
//!   fix base, an ancestor of HEAD) with no product file changed between it and HEAD, so the artifacts
//!   were made at the code under review;
//! * every file artifact exists inside this run's directory or the worktree, and its sha256 matches
//!   when one is given (a screenshot or recording must give one);
//! * what the claim needs comes from the fixer's verdict and the changed files, not from the
//!   manifest's own words: a bug fix needs a regression test that failed before and passes after, a
//!   not-a-bug claim a code reference or a test, a feature a test it added or changed, a change to a
//!   `ui_globs` file a screenshot or recording, a change to a `state_globs` file the state sequence a
//!   test exercised. A BLOCKED or NEEDS-CONTEXT verdict needs no proof (the honest exit stays legal).
//!
//! The check returns one [`CheckItem`]; a FAIL sends the work back like every other submit row.

use std::fs;
use std::path::{Path, PathBuf};

use kads_core::config::repo::ProofCfg;
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::checks::{git, CheckItem, Level};
use crate::glob::any_match;

/// The row label the submit table shows.
pub const LABEL: &str = "proof fits the claim";

/// What the proof check reads besides the manifest.
pub struct ProofInput<'a> {
    pub cfg: &'a ProofCfg,
    /// The config directory (the schema path is relative to it).
    pub cfg_dir: &'a Path,
    pub wt: &'a Path,
    pub base: &'a str,
    pub unit_id: &'a str,
    /// The fixer's verdict word from its report (`FIXED`, `IMPLEMENTED`, ...), if any.
    pub verdict: Option<&'a str>,
    pub run_dir: &'a Path,
    pub test_globs: &'a [String],
    pub product_globs: &'a [String],
    pub not_product_globs: &'a [String],
    /// Set for a port or rebase unit (D-108): what it rebases, and the proof already accepted for it.
    pub port: Option<PortProof>,
}

/// A port or rebase (D-108). It re-proves only what the rebase itself changed: the tests the fix
/// added or changed still pass, and a GUI or state artifact only for a `ui_globs` / `state_globs`
/// file whose change differs from the accepted head's (a diff of the two diffs). The accepted proof
/// manifests carry forward: their test artifacts count when they name a test file this branch
/// still changes.
#[derive(Debug, Clone, Default)]
pub struct PortProof {
    /// The accepted head the port rebases (the original's head, or the port's own accepted head).
    pub accepted_head: String,
    /// Accepted proof manifests to carry forward, each with the run directory its paths are read against.
    pub carried: Vec<(PathBuf, PathBuf)>,
}

/// What the check found, for the unit's data (the review brief shows it).
#[derive(Debug, Clone)]
pub struct ProofResult {
    pub item: CheckItem,
    /// The manifest path, when it exists.
    pub path: Option<PathBuf>,
    /// The proof kinds the claim needed.
    pub needed: Vec<&'static str>,
}

fn row(level: Level, detail: impl Into<String>) -> CheckItem {
    CheckItem { level, label: LABEL.to_string(), detail: detail.into() }
}

/// The proof kinds a result needs: from the verdict, then from the changed files.
pub fn needed_kinds(cfg: &ProofCfg, verdict: Option<&str>, changed: &[String], product_changed: bool) -> Vec<&'static str> {
    let mut need = Vec::new();
    match verdict {
        Some("BLOCKED") | Some("NEEDS-CONTEXT") => return need,
        Some("ALREADY-FIXED") | Some("FALSE-POSITIVE") if !product_changed => {
            need.push("code-reference-or-test");
            return need;
        }
        Some("IMPLEMENTED") => need.push("test"),
        _ => need.push("regression-test"),
    }
    if changed.iter().any(|f| any_match(&cfg.ui_globs, f)) {
        need.push("screenshot-or-recording");
    }
    if changed.iter().any(|f| any_match(&cfg.state_globs, f)) {
        need.push("state-sequence");
    }
    need
}

/// What a port or rebase must prove (D-108): nothing for an honest blocked exit; otherwise the
/// fix's tests still pass, plus a GUI or state artifact only for the files the rebase itself changed.
pub fn port_needed_kinds(cfg: &ProofCfg, verdict: Option<&str>, rebase_touched: &[String]) -> Vec<&'static str> {
    if matches!(verdict, Some("BLOCKED") | Some("NEEDS-CONTEXT")) {
        return Vec::new();
    }
    let mut need = vec!["test"];
    if rebase_touched.iter().any(|f| any_match(&cfg.ui_globs, f)) {
        need.push("screenshot-or-recording");
    }
    if rebase_touched.iter().any(|f| any_match(&cfg.state_globs, f)) {
        need.push("state-sequence");
    }
    need
}

/// The changed `ui_globs` / `state_globs` files whose change on this branch differs from the
/// accepted head's change to them: the added and removed lines of `base...HEAD` against those of
/// `fork..accepted_head`, where `fork` is where the accepted head left the new base. A file whose
/// change cannot be compared (git failed, accepted head unknown) counts as touched.
fn rebase_touched(inp: &ProofInput, port: &PortProof, changed: &[String]) -> Vec<String> {
    let watched: Vec<&String> = changed
        .iter()
        .filter(|f| any_match(&inp.cfg.ui_globs, f) || any_match(&inp.cfg.state_globs, f))
        .collect();
    if watched.is_empty() {
        return Vec::new();
    }
    let fork = if port.accepted_head.is_empty() {
        None
    } else {
        git(inp.wt, &["merge-base", &port.accepted_head, inp.base]).ok().map(|s| s.trim().to_string())
    };
    let Some(fork) = fork.filter(|f| !f.is_empty()) else {
        return watched.into_iter().cloned().collect();
    };
    watched
        .into_iter()
        .filter(|f| {
            let now = git(inp.wt, &["diff", "--no-renames", "-U0", &format!("{}...HEAD", inp.base), "--", f]);
            let then = git(inp.wt, &["diff", "--no-renames", "-U0", &format!("{fork}..{}", port.accepted_head), "--", f]);
            match (now, then) {
                (Ok(a), Ok(b)) => changed_lines(&a) != changed_lines(&b),
                _ => true,
            }
        })
        .cloned()
        .collect()
}

/// The added and removed lines of a diff, sorted: the change without its position.
fn changed_lines(diff: &str) -> Vec<&str> {
    let mut lines: Vec<&str> = diff
        .lines()
        .filter(|l| (l.starts_with('+') && !l.starts_with("+++")) || (l.starts_with('-') && !l.starts_with("---")))
        .collect();
    lines.sort_unstable();
    lines
}

/// The artifacts of the accepted manifests, with relative paths made absolute against their run.
fn carried_artifacts(port: &PortProof) -> Vec<Value> {
    let mut out = Vec::new();
    for (manifest, run_dir) in &port.carried {
        let Some(m) = fs::read_to_string(manifest).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()) else {
            continue;
        };
        for mut a in m.get("artifacts").and_then(Value::as_array).cloned().unwrap_or_default() {
            if let Some(p) = a.get("path").and_then(Value::as_str).filter(|p| !Path::new(p).is_absolute()) {
                let abs = run_dir.join(p).display().to_string();
                a["path"] = Value::String(abs);
            }
            out.push(a);
        }
    }
    out
}

/// Run the check. Never panics; an error reading git or the schema is a FAIL with the reason.
pub fn check(inp: &ProofInput) -> ProofResult {
    let path = inp.run_dir.join(&inp.cfg.file);
    // Three dots: what the branch changed since it left the base, so a fix base the branch has not
    // merged yet does not lend it the base's own ui/state changes (D-141).
    let changed = match git(inp.wt, &["diff", "--name-only", "--no-renames", &format!("{}...HEAD", inp.base)]) {
        Ok(s) => s.lines().filter(|l| !l.is_empty()).map(str::to_string).collect::<Vec<_>>(),
        Err(e) => return fail(None, Vec::new(), format!("git diff failed: {e}")),
    };
    let product_changed = changed
        .iter()
        .any(|f| any_match(inp.product_globs, f) && !any_match(inp.not_product_globs, f));
    let (needed, carried) = match &inp.port {
        None => (needed_kinds(inp.cfg, inp.verdict, &changed, product_changed), Vec::new()),
        Some(port) => {
            let touched = rebase_touched(inp, port, &changed);
            (port_needed_kinds(inp.cfg, inp.verdict, &touched), carried_artifacts(port))
        }
    };
    if needed.is_empty() {
        let exists = path.is_file().then(|| path.clone());
        return ProofResult { item: row(Level::Pass, "no proof needed for a blocked verdict"), path: exists, needed };
    }
    let carried_ok = |need: &str| carried.iter().any(|a| satisfies(inp, need, a, &changed));
    if inp.port.is_some() && !path.is_file() && needed.iter().all(|n| carried_ok(n)) {
        return ProofResult {
            item: row(Level::Pass, format!("port: accepted proof carried forward ({})", needed.join(", "))),
            path: None,
            needed,
        };
    }
    let Ok(text) = fs::read_to_string(&path) else {
        return fail(
            None,
            needed.clone(),
            format!("missing {} (the claim needs: {})", path.display(), needed.join(", ")),
        );
    };
    let manifest: Value = match serde_json::from_str(&text) {
        Ok(v) => v,
        Err(e) => return fail(Some(path), needed, format!("not valid JSON: {e}")),
    };
    if let Some(err) = schema_errors(inp, &manifest) {
        return fail(Some(path), needed, err);
    }
    let mut problems = provenance(inp, &manifest, &changed);
    let artifacts = manifest.get("artifacts").and_then(Value::as_array).cloned().unwrap_or_default();
    for (i, a) in artifacts.iter().enumerate() {
        problems.extend(artifact_problems(inp, i, a));
    }
    for need in &needed {
        if !artifacts.iter().any(|a| satisfies(inp, need, a, &changed)) && !carried_ok(need) {
            problems.push(format!("no artifact shows `{need}` ({})", need_hint(need)));
        }
    }
    if problems.is_empty() {
        let kinds: Vec<&str> = artifacts.iter().filter_map(|a| a.get("kind").and_then(Value::as_str)).collect();
        ProofResult {
            item: row(Level::Pass, format!("{} artifact(s): {}", artifacts.len(), kinds.join(", "))),
            path: Some(path),
            needed,
        }
    } else {
        fail(Some(path), needed, problems.join("; "))
    }
}

fn fail(path: Option<PathBuf>, needed: Vec<&'static str>, detail: String) -> ProofResult {
    ProofResult { item: row(Level::Fail, detail), path, needed }
}

fn need_hint(need: &str) -> &'static str {
    match need {
        "regression-test" => "kind regression-test: a changed test file, red_exit non-zero without the fix, green_exit 0 with it",
        "test" => "kind test or regression-test naming a test file this branch added or changed, with green_exit 0",
        "code-reference-or-test" => "kind code-reference (path and line that show the behaviour) or a regression-test",
        "screenshot-or-recording" => "kind screenshot or recording made by the GUI harness, with its sha256",
        "state-sequence" => "kind state-sequence: the states a test drove, in order (two or more), and the test",
        _ => "",
    }
}

fn schema_errors(inp: &ProofInput, manifest: &Value) -> Option<String> {
    let schema_path = inp.cfg_dir.join(&inp.cfg.schema);
    let schema: Value = match fs::read_to_string(&schema_path).ok().and_then(|t| serde_json::from_str(&t).ok()) {
        Some(s) => s,
        None => return Some(format!("proof schema {} unreadable", schema_path.display())),
    };
    match kads_core::jsonschema::validate(&schema, manifest) {
        Ok(()) => None,
        Err(errs) => Some(format!("does not match {}: {}", inp.cfg.schema, errs.join("; "))),
    }
}

/// The manifest must belong to this unit, this worktree, and a commit on this branch whose product
/// files are the ones at HEAD.
fn provenance(inp: &ProofInput, m: &Value, changed: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let s = |k: &str| m.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    if s("unit") != inp.unit_id {
        out.push(format!("manifest unit `{}` is not {}", s("unit"), inp.unit_id));
    }
    let same_tree = match (fs::canonicalize(s("worktree")), fs::canonicalize(inp.wt)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    };
    if !same_tree {
        out.push(format!("manifest worktree `{}` is not this worktree", s("worktree")));
    }
    let commit = s("commit");
    let on_branch = !commit.is_empty()
        && git(inp.wt, &["merge-base", "--is-ancestor", &commit, "HEAD"]).is_ok()
        && git(inp.wt, &["merge-base", "--is-ancestor", &commit, inp.base]).is_err();
    if !on_branch {
        out.push(format!("manifest commit `{commit}` is not a commit of this branch (after {} and in HEAD)", inp.base));
        return out;
    }
    let since = git(inp.wt, &["diff", "--name-only", "--no-renames", &format!("{commit}..HEAD")]).unwrap_or_default();
    let moved: Vec<&str> = since
        .lines()
        .filter(|f| changed.iter().any(|c| c == f))
        .filter(|f| any_match(inp.product_globs, f) && !any_match(inp.not_product_globs, f))
        .collect();
    if !moved.is_empty() {
        out.push(format!("product files changed after the proof commit: {}", moved.join(", ")));
    }
    out
}

/// A file artifact must exist inside the run directory or the worktree, with a matching sha256.
fn artifact_problems(inp: &ProofInput, i: usize, a: &Value) -> Vec<String> {
    let kind = a.get("kind").and_then(Value::as_str).unwrap_or("");
    let Some(raw) = a.get("path").and_then(Value::as_str).filter(|p| !p.is_empty()) else {
        return if matches!(kind, "screenshot" | "recording" | "log") {
            vec![format!("artifact {i} ({kind}) has no path")]
        } else {
            Vec::new()
        };
    };
    let p = resolve(inp, raw);
    let Ok(real) = fs::canonicalize(&p) else {
        return vec![format!("artifact {i} ({kind}): {} does not exist", p.display())];
    };
    let inside = [inp.run_dir, inp.wt]
        .iter()
        .filter_map(|root| fs::canonicalize(root).ok())
        .any(|root| real.starts_with(root));
    if !inside {
        return vec![format!("artifact {i} ({kind}): {} is outside this run and this worktree", real.display())];
    }
    let given = a.get("sha256").and_then(Value::as_str).unwrap_or("");
    if given.is_empty() {
        if matches!(kind, "screenshot" | "recording") {
            return vec![format!("artifact {i} ({kind}) has no sha256")];
        }
        return Vec::new();
    }
    match fs::read(&real) {
        Ok(bytes) => {
            let got = format!("{:x}", Sha256::digest(&bytes));
            if got.eq_ignore_ascii_case(given) {
                Vec::new()
            } else {
                vec![format!("artifact {i} ({kind}): sha256 {given} does not match the file ({got})")]
            }
        }
        Err(e) => vec![format!("artifact {i} ({kind}): cannot read {}: {e}", real.display())],
    }
}

/// A relative artifact path is read against the run directory first, then the worktree.
fn resolve(inp: &ProofInput, raw: &str) -> PathBuf {
    let p = PathBuf::from(raw);
    if p.is_absolute() {
        return p;
    }
    let in_run = inp.run_dir.join(&p);
    if in_run.exists() {
        in_run
    } else {
        inp.wt.join(p)
    }
}

fn int(a: &Value, k: &str) -> Option<i64> {
    a.get(k).and_then(Value::as_i64)
}

/// Whether artifact `a` shows `need`. Test artifacts must name a test file the branch changed.
fn satisfies(inp: &ProofInput, need: &str, a: &Value, changed: &[String]) -> bool {
    let kind = a.get("kind").and_then(Value::as_str).unwrap_or("");
    let test_file = a.get("test_file").and_then(Value::as_str).unwrap_or("");
    let changed_test = !test_file.is_empty()
        && changed.iter().any(|c| c == test_file)
        && any_match(inp.test_globs, test_file);
    let red_green = int(a, "red_exit").is_some_and(|rc| rc != 0) && int(a, "green_exit") == Some(0);
    match need {
        "regression-test" => kind == "regression-test" && changed_test && red_green,
        "test" => matches!(kind, "test" | "regression-test") && changed_test && int(a, "green_exit") == Some(0),
        "code-reference-or-test" => {
            (kind == "code-reference" && code_ref_exists(inp, a)) || (kind == "regression-test" && red_green)
        }
        "screenshot-or-recording" => matches!(kind, "screenshot" | "recording"),
        "state-sequence" => {
            kind == "state-sequence"
                && a.get("states").and_then(Value::as_array).is_some_and(|s| s.len() >= 2)
                && !a.get("test").and_then(Value::as_str).unwrap_or("").is_empty()
        }
        _ => false,
    }
}

/// A code reference names a repository file (as `file`) that exists at HEAD.
fn code_ref_exists(inp: &ProofInput, a: &Value) -> bool {
    let file = a.get("file").and_then(Value::as_str).unwrap_or("");
    !file.is_empty() && git(inp.wt, &["cat-file", "-e", &format!("HEAD:{file}")]).is_ok()
}
