//! The conflict forecast and freshness gate of the merge train (ports `qwen/conflict_forecast.py`).
//!
//! Read-only git plumbing only: nothing here merges, checks out or writes. For each waiting
//! candidate it counts the commits the fix base has moved past the candidate's merge base, the
//! files both that movement and the candidate touched ("hot" overlap), the files it shares with the
//! other waiting candidates, and its age. The train uses this to start early when enough waiting
//! branches have gone stale ([`early_due`]) and to merge the most exposed candidates first
//! ([`order`]). Off unless `[train.freshness]` says `enabled = true` (see [`gate`]). A forecast that
//! fails never stops a train: the gate adds a note and behaves as if it were off.

use crate::train::{git_rc, GitOut};
use anyhow::{bail, Result};
use chrono::{DateTime, Utc};
use kads_core::config::repo::FreshnessCfg;
use regex::Regex;
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::OnceLock;

/// Files every branch touches and the train already resolves (union merge driver, regenerated
/// registries, per-unit reports). Counting them would make every branch "share files" with every
/// other one. The list is the Python one, unchanged.
const GENERATED: &str = r"^(tests/(all-sources|fork-sources|upstream-modifications)\.txt|tests/CMakeLists\.txt|README\.md|docs/RELEASE-NOTES[^/]*\.md|docs/KNOWN-LIMITATIONS\.md|docs/qwen-fixes-[^/]*/.*|docs/050-features/.*|tools/mcp-zene-control/zene_control/commands_snapshot\.json)$";

/// A waiting candidate: the unit and branch it belongs to, and the commit the train would merge.
#[derive(Debug, Clone, PartialEq)]
pub struct Candidate {
    pub unit: String,
    pub branch: String,
    pub commit: String,
}

/// What the forecast knows about one candidate.
#[derive(Debug, Clone, PartialEq)]
pub struct Forecast {
    pub unit: String,
    pub branch: String,
    pub commit: String,
    /// Commits the fix base has moved past the candidate's merge base.
    pub behind: u64,
    /// Files the base's movement and the candidate both changed, sorted.
    pub overlap: Vec<String>,
    /// Files the candidate changed, generated registries left out.
    pub files: usize,
    /// Other waiting candidates this one shares a file with.
    pub shared_with: usize,
    /// Hours since the candidate's commit time, None when git gave no timestamp.
    pub age_h: Option<f64>,
}

fn generated_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(GENERATED).expect("GENERATED is a valid pattern"))
}

/// stdout of a git command that must succeed.
fn git_ok(wt: &Path, args: &[&str]) -> Result<String> {
    let out: GitOut = git_rc(wt, args)?;
    if out.rc != 0 {
        bail!(
            "git {} failed (rc {}): {}",
            args.join(" "),
            out.rc,
            out.stderr.trim()
        );
    }
    Ok(out.stdout.trim().to_string())
}

/// The merge base, or None when the two share no history (git rc 1).
fn merge_base(wt: &Path, base: &str, commit: &str) -> Result<Option<String>> {
    let out = git_rc(wt, &["merge-base", base, commit])?;
    match out.rc {
        0 => Ok(Some(out.stdout.trim().to_string())),
        1 => Ok(None),
        rc => bail!(
            "git merge-base {base} {commit} failed (rc {rc}): {}",
            out.stderr.trim()
        ),
    }
}

/// Files changed between two commits, generated registries left out.
fn files_between(wt: &Path, a: &str, b: &str) -> Result<BTreeSet<String>> {
    let re = generated_re();
    Ok(git_ok(wt, &["diff", "--name-only", a, b])?
        .lines()
        .filter(|f| !f.is_empty() && !re.is_match(f))
        .map(str::to_string)
        .collect())
}

/// Forecast for each candidate, in the same order as `cands`. `now` is the reference for ages.
pub fn forecast(
    wt: &Path,
    base: &str,
    cands: &[Candidate],
    now: DateTime<Utc>,
) -> Result<Vec<Forecast>> {
    let mut out = Vec::with_capacity(cands.len());
    let mut mine_by: Vec<BTreeSet<String>> = Vec::with_capacity(cands.len());
    for c in cands {
        let mb = merge_base(wt, base, &c.commit)?;
        let behind = match &mb {
            Some(mb) => {
                git_ok(wt, &["rev-list", "--count", &format!("{mb}..{base}")])?.parse::<u64>()?
            }
            None => 0,
        };
        let hot = match &mb {
            Some(mb) if behind > 0 => files_between(wt, mb, base)?,
            _ => BTreeSet::new(),
        };
        let mine = match &mb {
            Some(mb) => files_between(wt, mb, &c.commit)?,
            None => BTreeSet::new(),
        };
        let stamp = git_ok(wt, &["show", "-s", "--format=%ct", &c.commit])
            .ok()
            .and_then(|s| s.parse::<i64>().ok());
        out.push(Forecast {
            unit: c.unit.clone(),
            branch: c.branch.clone(),
            commit: c.commit.clone(),
            behind,
            overlap: hot.intersection(&mine).cloned().collect(),
            files: mine.len(),
            shared_with: 0,
            age_h: stamp.map(|t| (now.timestamp() - t) as f64 / 3600.0),
        });
        mine_by.push(mine);
    }
    for i in 0..out.len() {
        out[i].shared_with = (0..out.len())
            .filter(|&j| j != i && !mine_by[i].is_disjoint(&mine_by[j]))
            .count();
    }
    Ok(out)
}

/// How likely a branch is to conflict: files the head already changed under it, plus the waiting
/// branches it shares files with.
pub fn exposure(f: &Forecast) -> usize {
    f.overlap.len() + f.shared_with
}

/// Behind the base by the knob's commit count, and touching files the base moved.
pub fn is_stale(f: &Forecast, cfg: &FreshnessCfg) -> bool {
    f.behind >= u64::from(cfg.min_behind) && f.overlap.len() >= cfg.min_overlap_files as usize
}

/// Indices of the forecasts, most exposed first. Equal exposure keeps the incoming (oldest first)
/// order, because the sort is stable.
pub fn order(forecasts: &[Forecast]) -> Vec<usize> {
    let mut idx: Vec<usize> = (0..forecasts.len()).collect();
    idx.sort_by_key(|&i| std::cmp::Reverse(exposure(&forecasts[i])));
    idx
}

/// A one-line reason to start a train now, or None. It needs `min_stale` stale branches, and the
/// oldest of them must have waited `min_wait_h` hours. The worst branch is the first most-exposed one.
pub fn early_due(forecasts: &[Forecast], cfg: &FreshnessCfg) -> Option<String> {
    let stale: Vec<&Forecast> = forecasts.iter().filter(|f| is_stale(f, cfg)).collect();
    if stale.is_empty() || (stale.len() as u64) < u64::from(cfg.min_stale) {
        return None;
    }
    let waited = stale
        .iter()
        .map(|f| f.age_h.unwrap_or(0.0))
        .fold(f64::MIN, f64::max);
    if waited < cfg.min_wait_h {
        return None;
    }
    let mut worst = stale[0];
    for f in &stale[1..] {
        if exposure(f) > exposure(worst) {
            worst = f;
        }
    }
    Some(format!(
        "{} waiting branches are stale (base moved >= {} commits under them and touched their files; worst {}: {} behind, {} hot files)",
        stale.len(),
        cfg.min_behind,
        worst.unit,
        worst.behind,
        worst.overlap.len()
    ))
}

/// The freshness gate of one train: the config when it is on, and an early-train reason when the
/// knob asks for one and enough branches are stale. Off (None, None) when the knob is absent or
/// disabled, or when there are no candidates. A failing forecast adds a note and gives (None, None).
pub fn gate(
    wt: &Path,
    base: &str,
    cands: &[Candidate],
    cfg: Option<&FreshnessCfg>,
    now: DateTime<Utc>,
    notes: &mut Vec<String>,
) -> (Option<FreshnessCfg>, Option<String>) {
    let Some(cfg) = cfg.filter(|c| c.enabled) else {
        return (None, None);
    };
    if cands.is_empty() {
        return (None, None);
    }
    if !cfg.early_train {
        return (Some(cfg.clone()), None);
    }
    match forecast(wt, base, cands, now) {
        Ok(fcs) => (Some(cfg.clone()), early_due(&fcs, cfg)),
        Err(e) => {
            notes.push(format!("freshness gate ignored: {e:#}"));
            (None, None)
        }
    }
}

/// The candidates' indices in train order, most exposed first. The identity order when the forecast
/// fails (a note is added).
pub fn order_indices(
    wt: &Path,
    base: &str,
    cands: &[Candidate],
    now: DateTime<Utc>,
    notes: &mut Vec<String>,
) -> Vec<usize> {
    match forecast(wt, base, cands, now) {
        Ok(fcs) => order(&fcs),
        Err(e) => {
            notes.push(format!("freshness order ignored: {e:#}"));
            (0..cands.len()).collect()
        }
    }
}
