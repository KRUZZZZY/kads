//! Train doctor (F-205..F-210). After repeated failures with the same signature that the
//! integrator could not pin, a diagnosis-only agent is asked which merged branches cause
//! it. Its answer is checked against the failing train's merge set, then applied as port
//! jobs. The doctor never edits or builds.

use crate::port::queue_port;
use anyhow::{bail, Context, Result};
use chrono::{DateTime, Utc};
use kads_core::config::repo::RepoFile;
use kads_core::model::EventKind;
use kads_core::records::EventRecord;
use kads_store::Store;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub const STREAK_KEY: &str = "doctor.streak";
pub const PENDING_KEY: &str = "doctor.pending";
pub const APPLIED_KEY: &str = "doctor.applied";

/// How many recent reasons the streak keeps and the request carries.
const KEEP_REASONS: usize = 3;
/// Cap on each error excerpt in the brief.
const EXCERPT_CHARS: usize = 2000;

/// A request for a diagnosis: the repeated failure and the branches the failing train merged.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DoctorRequest {
    pub signature: String,
    pub reasons: Vec<String>,
    /// Branches of the last failed train whose outcome was "merged". A diagnosis may name
    /// only these (F-207).
    pub merged: Vec<String>,
    /// Most branches the diagnosis may name (repo `doctor_max_exclusions`).
    pub max_branches: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
struct Streak {
    signature: String,
    count: u32,
    reasons: Vec<String>,
}

/// Normalised failure signature (F-205): lowercase, with hex runs of 7+ characters, digits,
/// and path-like tokens (containing '/') removed, and whitespace collapsed.
pub fn signature(reason: &str) -> String {
    let lower = reason.to_lowercase();
    let no_paths: Vec<&str> = lower.split_whitespace().filter(|t| !t.contains('/')).collect();
    let joined = no_paths.join(" ");
    let hex = Regex::new(r"\b[0-9a-f]{7,}\b").expect("static regex");
    let digits = Regex::new(r"[0-9]+").expect("static regex");
    let no_hex = hex.replace_all(&joined, " ");
    let no_digits = digits.replace_all(&no_hex, " ");
    no_digits.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Records one failed train. Returns a request once the streak of this signature reaches
/// `repo.train.doctor_streak`. Postponements and merge conflicts do not count, and the
/// streak is left as it was for them. Any other reason extends or restarts the streak.
pub fn note_failure(
    store: &Store,
    repo: &RepoFile,
    reason: &str,
    now: DateTime<Utc>,
) -> Result<Option<DoctorRequest>> {
    let low = reason.to_lowercase();
    if low.contains("postponed") || low.contains("merge conflict") {
        return Ok(None);
    }
    let sig = signature(reason);
    let prev: Option<Streak> = store
        .kv_get(STREAK_KEY)?
        .and_then(|v| serde_json::from_str(&v).ok());
    let streak = match prev {
        Some(mut s) if s.signature == sig => {
            s.count = s.count.saturating_add(1);
            s.reasons.push(reason.to_string());
            if s.reasons.len() > KEEP_REASONS {
                let drop = s.reasons.len() - KEEP_REASONS;
                s.reasons.drain(..drop);
            }
            s
        }
        _ => Streak { signature: sig.clone(), count: 1, reasons: vec![reason.to_string()] },
    };
    store.kv_set(STREAK_KEY, &serde_json::to_string(&streak)?, now)?;

    if streak.count < repo.train.doctor_streak {
        // Below the threshold there is no request, so a stale one must not linger.
        store.kv_delete(PENDING_KEY)?;
        return Ok(None);
    }
    let merged = last_failed_merged(store)?;
    let req = DoctorRequest {
        signature: sig,
        reasons: streak.reasons.clone(),
        merged: merged.clone(),
        max_branches: repo.train.doctor_max_exclusions,
    };
    store.append_event(
        &EventRecord::new(
            EventKind::Train,
            "train",
            format!("doctor requested for {} ({} failures)", req.signature, streak.count),
        )
        .at(now)
        .data(json!({
            "signature": req.signature,
            "count": streak.count,
            "merged": merged,
        })),
    )?;
    Ok(Some(req))
}

/// Clears the streak and any pending request after a promotion.
pub fn note_promoted(store: &Store) -> Result<()> {
    store.kv_delete(STREAK_KEY)?;
    store.kv_delete(PENDING_KEY)?;
    Ok(())
}

/// Branches with outcome "merged" in the most recent failed train.
fn last_failed_merged(store: &Store) -> Result<Vec<String>> {
    let conn = store.conn();
    let mut stmt =
        conn.prepare("SELECT id FROM trains WHERE verdict = 'failed' ORDER BY id DESC LIMIT 1")?;
    let ids = stmt
        .query_map([], |r| r.get::<_, i64>(0))?
        .collect::<std::result::Result<Vec<i64>, _>>()?;
    let id = ids.first().copied();
    let Some(id) = id else {
        return Ok(Vec::new());
    };
    let mut stmt = conn.prepare(
        "SELECT branch FROM train_members WHERE train_id = ?1 AND outcome = 'merged' ORDER BY rowid",
    )?;
    let rows = stmt
        .query_map([id], |r| r.get::<_, String>(0))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(rows)
}

/// Self-contained brief for a diagnosis-only agent. It carries everything the agent needs,
/// so it does not depend on any other state.
pub fn doctor_brief(req: &DoctorRequest) -> String {
    let mut out = String::new();
    out.push_str("Merge train doctor: DIAGNOSIS ONLY.\n\n");
    out.push_str(&format!("Repeated failure signature: {}\n\n", req.signature));
    out.push_str("Error excerpts from the failing runs (most recent last):\n");
    for r in &req.reasons {
        let excerpt: String = r.chars().take(EXCERPT_CHARS).collect();
        out.push_str(&format!("- {excerpt}\n"));
    }
    out.push_str("\nBranches merged into the failing train (the only ones you may name):\n");
    if req.merged.is_empty() {
        out.push_str("- (none recorded)\n");
    }
    for b in &req.merged {
        out.push_str(&format!("- {b}\n"));
    }
    out.push_str(&format!(
        "\nInstructions:\n\
         - Diagnosis only: you may not edit files, build, or run the test bar.\n\
         - Name at most {} branches, and only from the list above.\n\
         - Each named branch needs file:line evidence (for example src/foo.rs:42).\n\
         - Answer with one fenced json block and nothing after it:\n\
         ```json\n\
         {{\"branches\": [{{\"branch\": \"<name>\", \"evidence\": \"<file:line>\"}}], \"summary\": \"<short>\"}}\n\
         ```\n",
        req.max_branches
    ));
    out
}

/// Checks a diagnosis answer. Uses the LAST fenced json block in `text`. Every named branch
/// must be in `req.merged` (F-207) and carry `file:line` evidence. At most `max` branches
/// may be named, and at least one. Returns the branch names, without duplicates.
pub fn verify_diagnosis(text: &str, req: &DoctorRequest, max: u32) -> Result<Vec<String>, String> {
    let fence = Regex::new(r"(?s)```json[ \t]*\r?\n(.*?)```").expect("static regex");
    let Some(block) = fence.captures_iter(text).last() else {
        return Err("no fenced json block in the answer".into());
    };
    let body = block.get(1).map(|m| m.as_str()).unwrap_or("");
    let value: Value = serde_json::from_str(body).map_err(|e| format!("json does not parse: {e}"))?;
    let items = value
        .get("branches")
        .and_then(Value::as_array)
        .ok_or_else(|| "json has no \"branches\" array".to_string())?;
    if items.is_empty() {
        return Err("no branch named".into());
    }
    if items.len() > max as usize {
        return Err(format!("{} branches named; at most {max} allowed", items.len()));
    }
    let evidence_re = Regex::new(r"[\w./-]+\.\w+:\d+").expect("static regex");
    let mut out: Vec<String> = Vec::new();
    for item in items {
        let branch = item
            .get("branch")
            .and_then(Value::as_str)
            .ok_or_else(|| "a branch entry has no \"branch\" string".to_string())?;
        let evidence = item
            .get("evidence")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("branch {branch} has no \"evidence\" string"))?;
        if !req.merged.iter().any(|m| m == branch) {
            return Err(format!("branch {branch} was not merged by the failing train"));
        }
        if !evidence_re.is_match(evidence) {
            return Err(format!("branch {branch} has no file:line evidence"));
        }
        if !out.iter().any(|b| b == branch) {
            out.push(branch.to_string());
        }
    }
    Ok(out)
}

/// Queues a port job for each named branch (F-208). The unit is found by its branch. If any
/// branch has no unit, nothing changes and the call fails. Clears the streak and the pending
/// request, so the next train runs with the ports in place and a fresh streak. Returns the
/// port unit ids.
pub fn apply_diagnosis(
    store: &mut Store,
    branches: &[String],
    reason: &str,
    target_base: &str,
    now: DateTime<Utc>,
) -> Result<Vec<String>> {
    let units = store.list_units()?;
    let mut targets: Vec<String> = Vec::new();
    for branch in branches {
        let found = units.iter().find(|u| u.branch.as_deref() == Some(branch.as_str()));
        match found {
            Some(u) => targets.push(u.id.clone()),
            None => bail!("no unit has branch {branch}; nothing applied"),
        }
    }

    let mut ports = Vec::new();
    for (branch, unit_id) in branches.iter().zip(&targets) {
        let port = queue_port(store, unit_id, reason, target_base, now)
            .with_context(|| format!("queueing port for {branch}"))?;
        ports.push(port);
    }

    let mut applied: Vec<Value> = store
        .kv_get(APPLIED_KEY)?
        .and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or_default();
    for (branch, port) in branches.iter().zip(&ports) {
        applied.push(json!({ "branch": branch, "port": port }));
    }
    store.kv_set(APPLIED_KEY, &serde_json::to_string(&applied)?, now)?;
    store.kv_delete(STREAK_KEY)?;
    store.kv_delete(PENDING_KEY)?;
    store.append_event(
        &EventRecord::new(
            EventKind::Train,
            "train",
            format!("doctor applied: {} port job(s): {}", ports.len(), branches.join(", ")),
        )
        .at(now)
        .data(json!({ "branches": branches, "ports": ports, "reason": reason })),
    )?;
    Ok(ports)
}

/// First rung of `ladder` that has not been tried and whose model is available (F-209).
/// Unavailable rungs are skipped. `None` means every rung failed: the caller should mark the
/// unit HumanQueue and tell the owner.
pub fn ladder_next(ladder: &[String], tried: &[String], available: &dyn Fn(&str) -> bool) -> Option<String> {
    ladder
        .iter()
        .find(|rung| !tried.iter().any(|t| t == *rung) && available(rung))
        .cloned()
}

/// Lines for `kads why --train`: the failure streak and any pending request.
pub fn describe(store: &Store, repo: &RepoFile) -> Vec<String> {
    let mut out = Vec::new();
    match store.kv_get(STREAK_KEY) {
        Ok(Some(v)) => match serde_json::from_str::<Streak>(&v) {
            Ok(s) => out.push(format!(
                "doctor: streak {} x{} (request at {}); last: {}",
                s.signature,
                s.count,
                repo.train.doctor_streak,
                s.reasons.last().map(String::as_str).unwrap_or("-")
            )),
            Err(_) => out.push("doctor: streak unreadable".into()),
        },
        Ok(None) => out.push("doctor: no failure streak".into()),
        Err(e) => out.push(format!("doctor: streak unreadable ({e})")),
    }
    match store.kv_get(PENDING_KEY) {
        Ok(Some(v)) => match serde_json::from_str::<DoctorRequest>(&v) {
            Ok(r) => out.push(format!(
                "doctor: request pending for {}; may name up to {} of: {}",
                r.signature,
                r.max_branches,
                if r.merged.is_empty() { "(none)".to_string() } else { r.merged.join(", ") }
            )),
            Err(_) => out.push("doctor: pending request unreadable".into()),
        },
        Ok(None) => out.push("doctor: no request pending".into()),
        Err(e) => out.push(format!("doctor: pending request unreadable ({e})")),
    }
    out
}
