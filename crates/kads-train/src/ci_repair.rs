//! Accepted CI repairs (D-62, port of `qwen/train_ci.py` queue_verified_repair). An accepted CI unit
//! whose head moved past its pinned source gets a commit on top of that source (the repair delta
//! only) and a LOCAL ref `fix/ci-repair-<unit>-<head12>`. Nothing is pushed, and nothing is queued
//! for the train: the record in kv `ci.repair.<unit>` is the store-side entry.
//!
//! A repair that changes gate enforcement is refused, by the same rule as the train repairs
//! ([`crate::repair::gate_enforcement_paths`]). Each accepted unit is decided once. Delete its kv
//! key to decide it again.

use crate::ci::{CiEnv, Step, REPAIR_PREFIX};
use crate::repair::gate_enforcement_paths;
use kads_core::model::{EventKind, UnitStatus};
use kads_core::records::{EventRecord, Unit};
use kads_job::checks::git;
use kads_store::Store;
use serde::{Deserialize, Serialize};
use std::path::Path;

/// Commit identity for the CI repair commit.
const IDENT: [&str; 4] = ["-c", "user.name=KADS CI repair", "-c", "user.email=noreply@kads.invalid"];

/// The kv record of one decided CI unit. `status` is `local` (ref made), `no-change` (the head is
/// the source) or `refused` (`reason` says why).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CiRepair {
    pub id: String,
    pub unit: String,
    pub status: String,
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub source_sha: String,
    #[serde(default)]
    pub head: String,
    #[serde(default)]
    pub commit: String,
    #[serde(default)]
    pub branch: String,
    #[serde(default)]
    pub paths: Vec<String>,
    pub at: String,
}

/// Decides every accepted CI unit that has no record yet. Needs `[ci] enabled`. Runs no push.
pub fn accept_repairs(store: &Store, env: &CiEnv) -> Result<Step, String> {
    if !env.policy.ci.enabled {
        return Ok(Step::Skipped(crate::ci::DISABLED.into()));
    }
    let mut decided: Vec<String> = Vec::new();
    for unit in store.units_with_status(&[UnitStatus::Accepted]).map_err(|e| e.to_string())? {
        // A unit with no pinned source is not one KADS's CI watch queued (the Python-era CI units the
        // import carried over): its accepted branch reaches the train like any other, and there is
        // no CI repair to make. Refusing each of them once (as before) only filled the log.
        if !unit.ci || text_field(&unit.data, "ci_source_sha").is_none() {
            continue;
        }
        let key = format!("{REPAIR_PREFIX}{}", unit.id);
        if store.kv_get(&key).map_err(|e| e.to_string())?.is_some() {
            continue;
        }
        let record = match accept_one(env, &unit) {
            Ok(record) => record,
            Err(reason) => CiRepair {
                id: format!("ci-repair-{}", unit.id),
                unit: unit.id.clone(),
                status: "refused".into(),
                reason,
                source_sha: String::new(),
                head: String::new(),
                commit: String::new(),
                branch: String::new(),
                paths: Vec::new(),
                at: String::new(),
            },
        };
        let record = CiRepair { at: crate::ci::ts(env.now), ..record };
        let text = serde_json::to_string(&record).map_err(|e| e.to_string())?;
        store.kv_set(&key, &text, env.now).map_err(|e| e.to_string())?;
        store
            .append_event(
                &EventRecord::new(
                    EventKind::Train,
                    "ci",
                    format!("CI unit {} repair {}: {}{}", unit.id, record.status, record.reason, if record.branch.is_empty() { String::new() } else { format!(" ({} local, not pushed)", record.branch) }),
                )
                .at(env.now)
                .unit(&unit.id),
            )
            .map_err(|e| e.to_string())?;
        decided.push(format!("{} {}", unit.id, record.status));
    }
    if decided.is_empty() {
        Ok(Step::Ran("no accepted CI unit awaiting a repair record".into()))
    } else {
        Ok(Step::Ran(decided.join("; ")))
    }
}

/// Builds the local repair for one accepted CI unit, or the reason it is refused.
fn accept_one(env: &CiEnv, unit: &Unit) -> Result<CiRepair, String> {
    let source = text_field(&unit.data, "ci_source_sha").ok_or("the unit has no pinned ci_source_sha")?;
    let head = text_field(&unit.data, "head_after").ok_or("the unit has no head_after from its acceptance")?;
    let repo = Path::new(&env.repo.repo.path);
    let id = format!("ci-repair-{}-{}", unit.id, head.chars().take(12).collect::<String>());
    let paths: Vec<String> = git(repo, &["diff", "--name-only", &source, &head])
        .map_err(|e| e.to_string())?
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(str::to_string)
        .collect();
    let forbidden = gate_enforcement_paths(&env.repo.repair, paths.iter());
    if !forbidden.is_empty() {
        return Err(format!("repair changes gate enforcement rather than its declared inputs: {forbidden:?}"));
    }
    if paths.is_empty() {
        return Ok(CiRepair {
            id,
            unit: unit.id.clone(),
            status: "no-change".into(),
            reason: "the accepted head has no changes over the pinned source".into(),
            source_sha: source,
            head,
            commit: String::new(),
            branch: String::new(),
            paths,
            at: String::new(),
        });
    }
    git(repo, &["merge-base", "--is-ancestor", &source, &head])
        .map_err(|_| "the accepted head does not descend from the pinned source".to_string())?;
    let tree = git(repo, &["rev-parse", &format!("{head}^{{tree}}")]).map_err(|e| e.to_string())?.trim().to_string();
    let message = format!("fix(ci): {}\n\nCI-Repair-Id: {id}", unit.title);
    let mut commit_args: Vec<&str> = IDENT.to_vec();
    commit_args.extend(["commit-tree", tree.as_str(), "-p", source.as_str(), "-m", message.as_str()]);
    let fresh = git(repo, &commit_args).map_err(|e| e.to_string())?.trim().to_string();

    let branch = format!("fix/{id}");
    let commit = match git(repo, &["rev-parse", "--verify", "--quiet", &format!("refs/heads/{branch}")]) {
        Ok(existing) => {
            // A ref from an earlier decision is reused only when it is the same delta on the same parent.
            let existing = existing.trim().to_string();
            let same_tree = git(repo, &["rev-parse", &format!("{existing}^{{tree}}")]).map_err(|e| e.to_string())?.trim() == tree;
            let same_parent = git(repo, &["rev-parse", &format!("{existing}^")]).map_err(|e| e.to_string())?.trim() == source;
            if !same_tree || !same_parent {
                return Err(format!("existing ref {branch} differs; preserved, nothing changed"));
            }
            existing
        }
        Err(_) => {
            git(repo, &["branch", &branch, &fresh]).map_err(|e| e.to_string())?;
            fresh
        }
    };
    Ok(CiRepair {
        id,
        unit: unit.id.clone(),
        status: "local".into(),
        reason: format!("accepted repair on {branch}"),
        source_sha: source,
        head,
        commit,
        branch,
        paths,
        at: String::new(),
    })
}

fn text_field(data: &serde_json::Value, key: &str) -> Option<String> {
    data.get(key).and_then(serde_json::Value::as_str).filter(|s| !s.trim().is_empty()).map(str::to_string)
}
