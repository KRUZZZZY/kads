//! Display versions of promoted trains (PY `train_versions.py`).
//!
//! Every promoted train gets one ledger row: a display version `M.m.F.R-stage`, where `F` is the
//! feature train and `R` the revision. A promotion that delivers feature work (a cluster with a
//! feature prefix, or a merged branch with a feature branch prefix) starts the next feature train
//! at revision 0; any other promotion (a repair, a CI fix) bumps the revision only. The ledger is
//! the `train.versions` kv entry, written under the train lock at promotion. It advances only from
//! the promoted base, and an existing train can never be relabelled to another commit.

use anyhow::{bail, Context, Result};
use chrono::{DateTime, Utc};
use kads_core::config::repo::VersionsCfg;
use kads_store::Store;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// kv key of the ledger. Value: JSON `{"history": [VersionRow...]}`.
pub const LEDGER_KEY: &str = "train.versions";

/// The version words of one identity.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Identity {
    /// `M.m`, for example `0.4`.
    pub milestone: String,
    pub feature_train: u32,
    pub revision: u32,
    pub stage: String,
    /// `M.m.F.R-stage`, for example `0.4.21.2-alpha`.
    pub display_version: String,
    /// `M.m.F-stage.R`, for example `0.4.21-alpha.2`.
    pub version: String,
    /// `F.R`, for example `21.2`.
    pub train_label: String,
}

/// One promoted train of the ledger.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct VersionRow {
    #[serde(flatten)]
    pub id: Identity,
    /// Internal train name, as the fix base names it.
    pub train: String,
    /// The train this one was promoted on top of (`seed` for a seed row).
    pub base: String,
    pub sha: String,
    /// `feature`, `maintenance`, or `seed`.
    pub kind: String,
    /// Feature clusters the train delivered, sorted.
    pub feature_items: Vec<String>,
    /// Evidence text the Python ledger kept for the row (import-legacy only). Not written when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<Value>,
    /// The Python ledger's per-feature merge evidence (import-legacy only). Not written when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feature_merge_evidence: Option<Value>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Ledger {
    history: Vec<VersionRow>,
}

/// The identity words for a feature train and revision.
pub fn identity(milestone: (u32, u32), feature_train: u32, revision: u32, stage: &str) -> Identity {
    let (major, minor) = milestone;
    Identity {
        milestone: format!("{major}.{minor}"),
        feature_train,
        revision,
        stage: stage.to_string(),
        display_version: format!("{major}.{minor}.{feature_train}.{revision}-{stage}"),
        version: format!("{major}.{minor}.{feature_train}-{stage}.{revision}"),
        train_label: format!("{feature_train}.{revision}"),
    }
}

/// The feature clusters among `merged` (cluster, branch) pairs, sorted and unique. A cluster is a
/// feature when its id has a feature cluster prefix, or its branch has a feature branch prefix.
pub fn feature_items(cfg: &VersionsCfg, merged: &[(String, String)]) -> Vec<String> {
    let mut out: Vec<String> = merged
        .iter()
        .filter(|(cluster, branch)| {
            cfg.feature_cluster_prefixes.iter().any(|p| cluster.starts_with(p.as_str()))
                || cfg.feature_branch_prefixes.iter().any(|p| branch.starts_with(p.as_str()))
        })
        .map(|(cluster, _)| cluster.clone())
        .collect();
    out.sort();
    out.dedup();
    out
}

/// The ledger as it stands. An empty ledger starts from the configured seed, if any.
fn load(store: &Store, cfg: &VersionsCfg) -> Result<Ledger> {
    let mut ledger: Ledger = match store.kv_get(LEDGER_KEY)? {
        Some(raw) => serde_json::from_str(&raw).context("reading the train version ledger")?,
        None => Ledger::default(),
    };
    if ledger.history.is_empty() {
        if let Some(seed) = &cfg.seed {
            let id = identity((cfg.milestone[0], cfg.milestone[1]), seed.feature_train, seed.revision, &cfg.stage);
            ledger.history.push(VersionRow {
                id,
                train: seed.train.clone(),
                base: "seed".into(),
                sha: seed.sha.clone(),
                kind: "seed".into(),
                feature_items: Vec::new(),
                evidence: None,
                feature_merge_evidence: None,
            });
        }
    }
    Ok(ledger)
}

/// Records the promotion of `train` at `sha` on top of `base`, and returns its row.
///
/// `merged` lists the (cluster, branch) pairs the train merged. A train already in the ledger
/// returns its row unchanged when the sha matches, and is refused otherwise. A new train must
/// follow the last ledger row, and an empty ledger without a seed is refused.
pub fn promote(
    store: &Store,
    cfg: &VersionsCfg,
    train: &str,
    base: &str,
    sha: &str,
    merged: &[(String, String)],
    now: DateTime<Utc>,
) -> Result<VersionRow> {
    let mut ledger = load(store, cfg)?;
    if let Some(existing) = ledger.history.iter().find(|r| r.train == train) {
        if existing.sha != sha {
            bail!("a promoted version cannot be reassigned to another commit ({train} is {})", existing.sha);
        }
        return Ok(existing.clone());
    }
    let previous = ledger
        .history
        .last()
        .context("the version ledger is empty and has no [train.versions.seed]")?;
    if previous.train != base {
        bail!("version base {} does not match {base}", previous.train);
    }
    let features = feature_items(cfg, merged);
    let feature_train = previous.id.feature_train + u32::from(!features.is_empty());
    let revision = if features.is_empty() { previous.id.revision + 1 } else { 0 };
    let row = VersionRow {
        id: identity((cfg.milestone[0], cfg.milestone[1]), feature_train, revision, &cfg.stage),
        train: train.to_string(),
        base: base.to_string(),
        sha: sha.to_string(),
        kind: if features.is_empty() { "maintenance" } else { "feature" }.to_string(),
        feature_items: features,
        evidence: None,
        feature_merge_evidence: None,
    };
    ledger.history.push(row.clone());
    store.kv_set(LEDGER_KEY, &serde_json::to_string(&ledger)?, now)?;
    Ok(row)
}

/// The version of a promoted train. With `train` None, the newest row. With `sha` given, the row
/// must be at that commit. An unpromoted train, or a different sha, has no version.
pub fn current(store: &Store, cfg: &VersionsCfg, train: Option<&str>, sha: Option<&str>) -> Result<VersionRow> {
    let ledger = load(store, cfg)?;
    let row = match train {
        None => ledger.history.last(),
        Some(t) => ledger.history.iter().find(|r| r.train == t),
    };
    let Some(row) = row else {
        bail!("no promoted version for {}", train.unwrap_or("the newest train"));
    };
    if let Some(sha) = sha {
        if row.sha != sha {
            bail!("no promoted version for {} at {sha}", row.train);
        }
    }
    Ok(row.clone())
}

/// Whether the ledger holds any promoted history (a seed counts). Used by the backup.
pub fn has_history(store: &Store, cfg: &VersionsCfg) -> Result<bool> {
    Ok(!load(store, cfg)?.history.is_empty())
}

/// The whole ledger, seed included, for the backup.
pub fn history(store: &Store, cfg: &VersionsCfg) -> Result<Vec<VersionRow>> {
    Ok(load(store, cfg)?.history)
}

/// What [`import`] did: the rows it wrote and the display version now current, or the rows a
/// ledger that already held history kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LedgerImport {
    Written { rows: usize, current: String },
    Kept { rows: usize, current: String },
}

/// Seeds the ledger from legacy rows (import-legacy). `rows` is the whole legacy history, its seed
/// row first. The rows must chain: each row's `base` is the previous row's `train`, and the first
/// row's base is `seed`. A ledger that already holds history is never replaced: the import reports
/// its rows and writes nothing. An empty ledger takes the rows in one kv write, or with `dry_run`
/// reports `Written` without writing.
pub fn import(store: &Store, rows: Vec<VersionRow>, now: DateTime<Utc>, dry_run: bool) -> Result<LedgerImport> {
    let Some(last) = rows.last() else {
        bail!("the legacy version history is empty");
    };
    let current = last.id.display_version.clone();
    let stored: Ledger = match store.kv_get(LEDGER_KEY)? {
        Some(raw) => serde_json::from_str(&raw).context("reading the train version ledger")?,
        None => Ledger::default(),
    };
    if let Some(newest) = stored.history.last() {
        return Ok(LedgerImport::Kept { rows: stored.history.len(), current: newest.id.display_version.clone() });
    }
    let mut previous = "seed".to_string();
    for row in &rows {
        if row.base != previous {
            bail!("legacy version row {} has base {} but follows {previous}", row.train, row.base);
        }
        previous = row.train.clone();
    }
    let count = rows.len();
    if !dry_run {
        store.kv_set(LEDGER_KEY, &serde_json::to_string(&Ledger { history: rows })?, now)?;
    }
    Ok(LedgerImport::Written { rows: count, current })
}

