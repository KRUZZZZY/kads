//! Doctor rule `review-coverage` (D-119, review P0-3): under the family rule (D-107: a reviewer
//! never shares a model family with a model that fixed the unit) every unit waiting for review,
//! and every enabled fix lane, needs at least one enabled review lane of another family.
//!
//! RECONCILE AT MERGE with stream/promote: `family`, `lane_review_families`, `lane_fix_families`
//! and `unit_fix_families` below are local copies of `ConfigSet::model_family`,
//! `ConfigSet::lane_review_families`, `ConfigSet::lane_families` and
//! `kads_dispatch::strength::fix_families` (D-107), which are not on master yet. Same rules: the
//! configured `family` of the model in providers.toml, else derived from the id (route prefix
//! stripped; `claude-*` -> claude, `gpt-*` -> openai, else the first dash-separated token, so
//! `deepseek-v4.1-flash` -> deepseek and `glm-5.3` -> glm). A pairing lane's review is answered by
//! its lead alone; its fix sessions run both sides. Once promote is merged, replace the local
//! functions with those and keep the rule.

use std::collections::BTreeSet;

use kads_core::config::{ConfigSet, Lane};
use kads_core::model::{LaneRole, UnitStatus};
use kads_core::records::Unit;
use serde_json::Value;

use crate::doctor::{finding, Finding, Severity};

/// Family of a model id: providers.toml `family` when set, else derived from the id.
pub fn family(cfg: &ConfigSet, id: &str) -> String {
    match cfg.model(id).map(|m| m.family.trim()).filter(|f| !f.is_empty()) {
        Some(f) => f.to_ascii_lowercase(),
        None => derive_family(id),
    }
}

/// The family of an id no providers.toml entry names (promote's `derive_family`).
pub fn derive_family(id: &str) -> String {
    let bare = id.rsplit('/').next().unwrap_or(id).trim().to_ascii_lowercase();
    let first = bare.split(['-', '_', ':', '.']).next().unwrap_or("").to_string();
    match first.as_str() {
        "gpt" | "chatgpt" | "codex" => "openai".to_string(),
        f if f.len() == 2 && f.starts_with('o') && f[1..].chars().all(|c| c.is_ascii_digit()) => "openai".to_string(),
        "" => bare,
        _ => first,
    }
}

fn paired(lane: &Lane) -> bool {
    lane.runner.as_ref().is_some_and(|r| r.pairing.is_some() && r.model.is_none())
}

/// The families that answer a lane's reviews: a pairing lane's lead, else every model it runs.
pub fn lane_review_families(cfg: &ConfigSet, lane: &Lane) -> BTreeSet<String> {
    cfg.lane_models(lane)
        .iter()
        .filter(|(side, _, _)| !paired(lane) || side == "lead")
        .map(|(_, m, _)| family(cfg, m))
        .collect()
}

/// Every family a lane's fix sessions run: both sides of a pairing.
pub fn lane_fix_families(cfg: &ConfigSet, lane: &Lane) -> BTreeSet<String> {
    cfg.lane_models(lane).iter().map(|(_, m, _)| family(cfg, m)).collect()
}

/// The families that fixed a unit: `data.fix_models` and `data.fixer_model`; a `pairing:<name>`
/// label stands for both sides of that pairing.
pub fn unit_fix_families(cfg: &ConfigSet, u: &Unit) -> BTreeSet<String> {
    let mut models: BTreeSet<String> = u
        .data
        .get("fix_models")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect();
    if let Some(m) = u.data.get("fixer_model").and_then(Value::as_str).filter(|m| !m.is_empty()) {
        models.insert(m.to_string());
    }
    let mut out = BTreeSet::new();
    for m in models {
        match m.strip_prefix("pairing:") {
            Some(name) => {
                if let Some(p) = cfg.pairing(name) {
                    for profile in [&p.lead, &p.worker].into_iter().filter_map(|n| cfg.profile(n)) {
                        out.insert(family(cfg, &profile.model));
                    }
                }
            }
            None => {
                out.insert(family(cfg, &m));
            }
        }
    }
    out
}

/// The enabled lanes that give the classic review verdict: review lanes serving the step `in-qa`
/// waits at.
fn review_lanes(cfg: &ConfigSet) -> Vec<&Lane> {
    let step = cfg.unit_position(UnitStatus::InQa).map(|(s, _)| s).unwrap_or_else(|| "review".to_string());
    cfg.lanes
        .lane
        .iter()
        .filter(|l| l.enabled && l.role == LaneRole::Review && cfg.lane_serves_step(l, &step))
        .collect()
}

/// The enabled review lanes independent of `fixed_by`.
fn independent<'a>(cfg: &ConfigSet, reviewers: &[&'a Lane], fixed_by: &BTreeSet<String>) -> Vec<&'a Lane> {
    reviewers.iter().copied().filter(|l| lane_review_families(cfg, l).is_disjoint(fixed_by)).collect()
}

fn fmt_set(s: &BTreeSet<String>) -> String {
    s.iter().cloned().collect::<Vec<_>>().join("+")
}

/// Rule `review-coverage`. Bad: units waiting for review, or enabled fix lanes, that no enabled
/// review lane may review under the family rule. Warn: a fix lane with exactly one such reviewer
/// (one capped or limited account stops its reviews). Silent when no review lane is enabled at all:
/// the `flow-proof` rule reports that.
pub fn rule(cfg: &ConfigSet, units: &[Unit]) -> Vec<Finding> {
    // RECONCILE AT MERGE: on master the family rule binds only with `[review.diversity]` enabled in
    // `require` mode; under D-107 (stream/promote) it always binds, so `enforced` becomes `true`.
    // While it does not bind, the same findings are info: what would block once it does.
    let div = &cfg.policy.review.diversity;
    let enforced = div.enabled && div.mode == "require";
    let (bad, warn) = if enforced { (Severity::Bad, Severity::Warn) } else { (Severity::Info, Severity::Info) };
    let reviewers = review_lanes(cfg);
    let mut out = Vec::new();
    // No enabled review lane at all is the flow proof's finding ("step review can never start").
    if reviewers.is_empty() {
        return out;
    }

    let mut orphans: Vec<String> = Vec::new();
    for u in units.iter().filter(|u| u.status.awaiting_review()) {
        let fixed_by = unit_fix_families(cfg, u);
        if !fixed_by.is_empty() && independent(cfg, &reviewers, &fixed_by).is_empty() {
            orphans.push(format!("{} (fixed by {})", u.id, fmt_set(&fixed_by)));
        }
    }
    if !orphans.is_empty() {
        let shown: Vec<&str> = orphans.iter().take(8).map(String::as_str).collect();
        out.push(finding(
            bad,
            "review-coverage",
            format!(
                "{} unit(s) waiting for review have no eligible enabled review lane under the family rule (D-107): {}{}",
                orphans.len(),
                shown.join(", "),
                if orphans.len() > shown.len() { ", ..." } else { "" }
            ),
            "enable a review lane of another model family (lanes.toml role = \"review\"), e.g. glm-qa for DeepSeek and Claude fixes",
        ));
    }

    let mut none: Vec<String> = Vec::new();
    let mut single: Vec<String> = Vec::new();
    for lane in cfg.lanes.lane.iter().filter(|l| l.enabled && l.role == LaneRole::Fix && l.runner.is_some()) {
        let fams = lane_fix_families(cfg, lane);
        if fams.is_empty() {
            continue;
        }
        let ok = independent(cfg, &reviewers, &fams);
        match ok.as_slice() {
            [] => none.push(format!("{} ({})", lane.name, fmt_set(&fams))),
            [only] => single.push(format!("{} ({}: only {})", lane.name, fmt_set(&fams), only.name)),
            _ => {}
        }
    }
    if !none.is_empty() {
        out.push(finding(
            bad,
            "review-coverage",
            format!(
                "{} enabled fix lane(s) produce units no enabled review lane may review (D-107): {}",
                none.len(),
                none.join(", ")
            ),
            "enable a review lane of a family none of these lanes runs, or disable the lanes",
        ));
    }
    if !single.is_empty() {
        out.push(finding(
            warn,
            "review-coverage",
            format!(
                "{} enabled fix lane(s) have exactly one eligible review lane, so its cap or quota stops their reviews: {}",
                single.len(),
                single.join(", ")
            ),
            "add a second independent review lane (another family than the fixer's sides)",
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn families_are_derived_like_promote() {
        assert_eq!(derive_family("opencode-go/deepseek-v4.1-flash"), "deepseek");
        assert_eq!(derive_family("claude-opus-5-5"), "claude");
        assert_eq!(derive_family("gpt-6-luna"), "openai");
        assert_eq!(derive_family("opencode-go/glm-5.3"), "glm");
        assert_eq!(derive_family("o3"), "openai");
    }
}
