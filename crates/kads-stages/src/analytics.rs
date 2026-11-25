//! Outcome analytics over the runs, decisions and units of any pipeline (DESIGN-ROLES §10.6).
//!
//! Everything here is read-only. `kads stats` prints it; the `tiers.toml` lines are suggestions
//! only and nothing in this module writes a file. The classic fix benchmark stays in
//! [`crate::benchmark`] (`kads bench`); this module covers every step's runs.

use std::collections::BTreeMap;

use anyhow::Result;
use chrono::{DateTime, Utc};
use kads_core::config::{ConfigSet, RoleKind};
use kads_core::model::StepState;
use kads_core::records::{DecisionRecord, RunRecord, Unit};
use kads_store::{DecisionFilter, Store};
use serde::Serialize;

/// Run outcomes that are not an attempt: the session ended without a finished answer (a usage
/// limit, a refusal, a transient failure, a stall, a cancellation, an identity mismatch or a driver
/// error). Such a run spends no round; its unit returns to its waiting position. A cap kill
/// (`killed`) does count as an attempt (`Outcome::counts_as_attempt`), so it is not listed.
pub const NOT_ATTEMPT_OUTCOMES: [&str; 7] =
    ["limit", "refused", "transient", "stalled", "cancelled", "identity", "driver-error"];

/// Whether a finished run was not an attempt.
pub fn is_not_attempt(run: &RunRecord) -> bool {
    run.outcome.as_deref().is_some_and(|o| NOT_ATTEMPT_OUTCOMES.contains(&o))
}

/// Whether the run recorded an invalid output at any point (`output_errors` is written when a
/// validation fails, and is kept when a retry then succeeds).
pub fn invalid_output_recorded(run: &RunRecord) -> bool {
    run.record
        .get("output_errors")
        .and_then(serde_json::Value::as_array)
        .is_some_and(|errors| !errors.is_empty())
}

/// The runs of the store, in id order, that started at or after `since` and have finished.
/// A run still running is left out: its outcome is not known yet.
pub fn finished_runs(store: &Store, since: Option<DateTime<Utc>>) -> Result<Vec<RunRecord>> {
    let mut runs = Vec::new();
    for unit in store.list_units()? {
        for run in store.runs_for_unit(&unit.id)? {
            if run.state == "running" || since.is_some_and(|s| run.started < s) {
                continue;
            }
            runs.push(run);
        }
    }
    runs.sort_by_key(|r| r.id);
    Ok(runs)
}

/// Which field a group is keyed by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum By {
    Role,
    Agent,
    Variant,
    Lane,
}

impl By {
    pub fn parse(text: &str) -> Option<By> {
        match text {
            "role" => Some(By::Role),
            "agent" => Some(By::Agent),
            "variant" => Some(By::Variant),
            "lane" => Some(By::Lane),
            _ => None,
        }
    }

    fn key(self, run: &RunRecord) -> String {
        match self {
            By::Role => run.role.clone(),
            By::Agent => run.agent.clone(),
            By::Variant => run.variant.clone().unwrap_or_else(|| "-".to_string()),
            By::Lane => run.lane.clone().unwrap_or_else(|| "-".to_string()),
        }
    }
}

/// One row of the table: everything the runs of one key say.
#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub struct Group {
    pub key: String,
    /// Finished runs in the group.
    pub runs: usize,
    /// Runs that were an attempt (not in [`NOT_ATTEMPT_OUTCOMES`]).
    pub attempts: usize,
    pub not_attempts: usize,
    pub outcomes: BTreeMap<String, usize>,
    /// Review-kind runs only: `accept`, `reject` and `rework` are decided, `unclear` is not.
    pub review_runs: usize,
    pub accepted: usize,
    pub rejected: usize,
    pub unclear: usize,
    /// accepted / (accepted + rejected), or None when nothing was decided.
    pub acceptance_rate: Option<f64>,
    pub tokens: u64,
    pub cost_usd: f64,
    pub mean_duration_s: Option<f64>,
    #[serde(skip)]
    duration_sum: f64,
    #[serde(skip)]
    duration_n: usize,
}

impl Group {
    fn add(&mut self, run: &RunRecord, review: bool) {
        self.runs += 1;
        if is_not_attempt(run) {
            self.not_attempts += 1;
        } else {
            self.attempts += 1;
        }
        let outcome = run.outcome.clone().unwrap_or_else(|| "-".to_string());
        *self.outcomes.entry(outcome.clone()).or_default() += 1;
        if review {
            self.review_runs += 1;
            match outcome.as_str() {
                "accept" => self.accepted += 1,
                // A rework is a rejection of the work under review (builtin:review reports it so).
                "reject" | "rework" => self.rejected += 1,
                "unclear" => self.unclear += 1,
                _ => {}
            }
        }
        let input = run.record.pointer("/tokens/input").and_then(serde_json::Value::as_u64).unwrap_or(0);
        let output = run.record.pointer("/tokens/output").and_then(serde_json::Value::as_u64).unwrap_or(0);
        self.tokens += input + output;
        self.cost_usd += run.record.get("cost_usd").and_then(serde_json::Value::as_f64).unwrap_or(0.0);
        if let Some(secs) = run.record.get("duration_s").and_then(serde_json::Value::as_f64) {
            self.duration_sum += secs;
            self.duration_n += 1;
        }
    }

    fn finish(&mut self) {
        let decided = self.accepted + self.rejected;
        self.acceptance_rate = (decided > 0).then(|| self.accepted as f64 / decided as f64);
        self.mean_duration_s = (self.duration_n > 0).then(|| self.duration_sum / self.duration_n as f64);
    }
}

/// Rounds to accept for one tier: units whose first review accept was found.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct TierRounds {
    pub tier: String,
    pub n: usize,
    pub mean_rounds: Option<f64>,
}

/// Decision accuracy for one tier (the `kads decisions --report` figures).
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct TierAccuracy {
    pub tier: String,
    /// Decided children with this tier.
    pub n: usize,
    /// Of those, the children that reached complete.
    pub completed: usize,
    /// Work or integrate runs summed over the completed children.
    pub rounds: u32,
}

impl TierAccuracy {
    pub fn mean_rounds(&self) -> Option<f64> {
        (self.completed > 0).then(|| f64::from(self.rounds) / self.completed as f64)
    }
}

/// Cost of the units that reached complete, over their count.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct CostPerAccepted {
    pub n: usize,
    pub total_cost_usd: f64,
    pub per_unit_usd: Option<f64>,
}

/// A suggested change to one tier's `below` cut. Suggestions only: no file is written.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Suggestion {
    pub tier: String,
    pub n: usize,
    pub mean_rounds: f64,
    pub below: f64,
    pub suggested_below: f64,
    pub text: String,
}

/// Everything `kads stats` prints.
#[derive(Debug, Clone, Serialize)]
pub struct Stats {
    pub by: String,
    pub groups: Vec<Group>,
    pub variants: Vec<Group>,
    pub rounds_by_tier: Vec<TierRounds>,
    pub cost_per_accepted: CostPerAccepted,
    pub decision_accuracy: Vec<TierAccuracy>,
    pub suggestions: Vec<Suggestion>,
    /// D-170: per first reviewer, its sampled accepts and what the spot checker made of them.
    pub spot_checks: Vec<SpotCheckRow>,
    pub runs: usize,
    pub units: usize,
}

/// One first reviewer's spot checks (D-170): accepts sampled, second reviews done, and how many of
/// those the spot checker upheld (an accept) or overturned (REWORK or REJECT). A QA-ERROR second
/// review is `other`. `pending` units await their spot check now.
#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub struct SpotCheckRow {
    /// The first review's lane.
    pub lane: String,
    /// The first review's model.
    pub model: String,
    pub sampled: usize,
    pub checked: usize,
    pub upheld: usize,
    pub overturned: usize,
    pub other: usize,
    pub pending: usize,
    /// overturned / checked; `None` before the first second review.
    pub overturn_rate: Option<f64>,
}

/// D-170: the spot-check report from the `reviews` table (rows since `since`) and the units awaiting
/// one now. A sampled first review is the row with `decision = "spot-check"`; the second review is
/// the row with stage `spot-check`, whose `spot_check` names the first lane and model and says
/// whether it overturned the accept.
pub fn spot_checks(store: &Store, since: Option<DateTime<Utc>>) -> Result<Vec<SpotCheckRow>> {
    let since = since.map_or_else(String::new, |t| t.to_rfc3339_opts(chrono::SecondsFormat::Millis, true));
    let mut rows: BTreeMap<(String, String), SpotCheckRow> = BTreeMap::new();
    fn row(rows: &mut BTreeMap<(String, String), SpotCheckRow>, lane: String, model: String) -> &mut SpotCheckRow {
        rows.entry((lane.clone(), model.clone())).or_insert_with(|| SpotCheckRow { lane, model, ..SpotCheckRow::default() })
    }
    let conn = store.conn();
    let mut stmt = conn.prepare(
        "SELECT COALESCE(json_extract(json, '$.reviewer'), reviewer), model FROM reviews \
         WHERE json_extract(json, '$.decision') = 'spot-check' AND at >= ?1",
    )?;
    for r in stmt.query_map([&since], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
        let (lane, model) = r?;
        row(&mut rows, lane, model).sampled += 1;
    }
    let mut stmt = conn.prepare(
        "SELECT COALESCE(json_extract(json, '$.spot_check.first_lane'), '-'), \
                COALESCE(json_extract(json, '$.spot_check.first_model'), '-'), \
                COALESCE(json_extract(json, '$.spot_check.overturned'), 0), COALESCE(verdict, '') \
         FROM reviews WHERE stage = 'spot-check' AND at >= ?1",
    )?;
    for r in stmt.query_map([&since], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?, r.get::<_, String>(3)?))
    })? {
        let (lane, model, overturned, verdict) = r?;
        let e = row(&mut rows, lane, model);
        e.checked += 1;
        if overturned != 0 {
            e.overturned += 1;
        } else if verdict.starts_with("ACCEPT") {
            e.upheld += 1;
        } else {
            e.other += 1;
        }
    }
    for u in store.list_units()? {
        let Some(spot) = u.data.get("spot_check").filter(|s| s.get("by").is_some()) else {
            continue;
        };
        if !(u.status.awaiting_review() || u.status == kads_core::model::UnitStatus::Reviewing) {
            continue;
        }
        let text = |k: &str| spot.get(k).and_then(serde_json::Value::as_str).unwrap_or("-").to_string();
        row(&mut rows, text("first_lane"), text("first_model")).pending += 1;
    }
    Ok(rows
        .into_values()
        .map(|mut r| {
            r.overturn_rate = (r.checked > 0).then(|| r.overturned as f64 / r.checked as f64);
            r
        })
        .collect())
}

/// Compute the whole report over the runs since `since`.
pub fn compute(store: &Store, set: &ConfigSet, by: By, since: Option<DateTime<Utc>>) -> Result<Stats> {
    let runs = finished_runs(store, since)?;
    let units = store.list_units()?;
    let by_id: BTreeMap<&str, &Unit> = units.iter().map(|u| (u.id.as_str(), u)).collect();

    let mut groups: BTreeMap<String, Group> = BTreeMap::new();
    let mut variants: BTreeMap<String, Group> = BTreeMap::new();
    for run in &runs {
        let review = role_kind(set, &run.role) == Some(RoleKind::Review);
        let key = by.key(run);
        groups.entry(key.clone()).or_insert_with(|| Group { key, ..Group::default() }).add(run, review);
        if review {
            let key = run.variant.clone().unwrap_or_else(|| "-".to_string());
            variants.entry(key.clone()).or_insert_with(|| Group { key, ..Group::default() }).add(run, true);
        }
    }
    let groups = finish_all(groups);
    let variants = finish_all(variants);

    // Per unit: the runs of the window, in id order. Rounds are the work-kind attempts before the
    // unit's first review accept; cost is every run's cost, for units that reached complete.
    let mut per_unit: BTreeMap<&str, Vec<&RunRecord>> = BTreeMap::new();
    for run in &runs {
        per_unit.entry(run.unit.as_str()).or_default().push(run);
    }
    let mut rounds: BTreeMap<String, (usize, u32)> = BTreeMap::new();
    let mut accepted_cost = (0usize, 0.0f64);
    for (unit_id, unit_runs) in &per_unit {
        let tier = by_id.get(unit_id).and_then(|u| u.tier.clone()).unwrap_or_else(|| "-".to_string());
        if let Some(first_accept) = unit_runs
            .iter()
            .position(|r| role_kind(set, &r.role) == Some(RoleKind::Review) && r.outcome.as_deref() == Some("accept"))
        {
            let work = unit_runs[..first_accept]
                .iter()
                .filter(|r| role_kind(set, &r.role) == Some(RoleKind::Work) && !is_not_attempt(r))
                .count();
            let entry = rounds.entry(tier).or_insert((0, 0));
            entry.0 += 1;
            entry.1 += u32::try_from(work).unwrap_or(u32::MAX);
        }
        if by_id.get(unit_id).is_some_and(|u| u.state == Some(StepState::Done)) {
            accepted_cost.0 += 1;
            accepted_cost.1 += unit_runs
                .iter()
                .map(|r| r.record.get("cost_usd").and_then(serde_json::Value::as_f64).unwrap_or(0.0))
                .sum::<f64>();
        }
    }
    let rounds_by_tier: Vec<TierRounds> = rounds
        .iter()
        .map(|(tier, (n, total))| TierRounds {
            tier: tier.clone(),
            n: *n,
            mean_rounds: (*n > 0).then(|| f64::from(*total) / *n as f64),
        })
        .collect();
    let cost_per_accepted = CostPerAccepted {
        n: accepted_cost.0,
        total_cost_usd: accepted_cost.1,
        per_unit_usd: (accepted_cost.0 > 0).then(|| accepted_cost.1 / accepted_cost.0 as f64),
    };

    let decisions = store.decisions(&DecisionFilter { since, ..DecisionFilter::default() })?;
    let decision_accuracy = decision_accuracy(store, set, &decisions)?;
    let below: BTreeMap<String, f64> = set
        .tiers
        .tier
        .iter()
        .filter_map(|t| t.below.map(|b| (t.name.clone(), b)))
        .collect();
    let suggestions = suggestions(&rounds_by_tier, &below);

    Ok(Stats {
        by: format!("{by:?}").to_lowercase(),
        groups,
        variants,
        rounds_by_tier,
        cost_per_accepted,
        decision_accuracy,
        suggestions,
        spot_checks: spot_checks(store, since)?,
        runs: runs.len(),
        units: per_unit.len(),
    })
}

fn finish_all(groups: BTreeMap<String, Group>) -> Vec<Group> {
    groups
        .into_values()
        .map(|mut g| {
            g.finish();
            g
        })
        .collect()
}

fn role_kind(set: &ConfigSet, role: &str) -> Option<RoleKind> {
    set.role(role).map(|r| r.kind)
}

/// Accuracy by tier over the decisions given: every child a decision named with a tier, grouped by
/// that tier. The children are counted once even when several decisions name them. Rounds are the
/// work or integrate attempts (top level only, not-attempt runs left out) of each completed child. This is the logic behind
/// `kads decisions --report`.
pub fn decision_accuracy(store: &Store, set: &ConfigSet, decisions: &[DecisionRecord]) -> Result<Vec<TierAccuracy>> {
    let mut ids = std::collections::BTreeSet::new();
    for d in decisions {
        for item in d.applied.get("items").and_then(serde_json::Value::as_array).into_iter().flatten() {
            if let Some(id) = item.get("id").and_then(serde_json::Value::as_str) {
                ids.insert(id.to_string());
            }
        }
    }
    let mut groups: BTreeMap<String, TierAccuracy> = BTreeMap::new();
    for id in &ids {
        let Some(unit) = store.get_unit(id)? else { continue };
        let Some(tier) = unit.tier.clone() else { continue };
        let group = groups.entry(tier.clone()).or_insert_with(|| TierAccuracy {
            tier,
            n: 0,
            completed: 0,
            rounds: 0,
        });
        group.n += 1;
        if unit.state == Some(StepState::Done) {
            // An attempt, as in `compute`: a run that ended without an answer (a limit, a refusal, a
            // transient failure, ...) spent no round and does not count.
            let rounds = store
                .runs_for_unit(id)?
                .iter()
                .filter(|r| {
                    r.parent_run.is_none()
                        && r.state != "running"
                        && is_work_step(set, &r.step)
                        && !is_not_attempt(r)
                })
                .count();
            group.completed += 1;
            group.rounds += u32::try_from(rounds).unwrap_or(u32::MAX);
        }
    }
    Ok(groups.into_values().collect())
}

/// Whether a step's role does work on the repository (kinds work and integrate).
pub fn is_work_step(set: &ConfigSet, step: &str) -> bool {
    set.step(step)
        .and_then(|s| set.role(&s.role))
        .is_some_and(|r| matches!(r.kind, RoleKind::Work | RoleKind::Integrate))
}

/// The `tiers.toml` suggestions. A tier whose units need more than 1.5 rounds on average gets its
/// `below` cut moved down by 0.05 (the tier takes fewer units); one under 1.1 rounds with at least
/// 10 units gets it moved up by 0.05. `below_cuts` maps tier names to their cut; a tier without one
/// gets none (the unnamed tier "-" has no cut).
pub fn suggestions(rounds: &[TierRounds], below_cuts: &BTreeMap<String, f64>) -> Vec<Suggestion> {
    let mut out = Vec::new();
    for row in rounds {
        let Some(mean) = row.mean_rounds else { continue };
        let Some(&below) = below_cuts.get(&row.tier) else {
            continue;
        };
        let suggested = if mean > 1.5 {
            round2(below - 0.05)
        } else if mean < 1.1 && row.n >= 10 {
            round2(below + 0.05)
        } else {
            continue;
        };
        let direction = if suggested < below { "down" } else { "up" };
        out.push(Suggestion {
            tier: row.tier.clone(),
            n: row.n,
            mean_rounds: mean,
            below,
            suggested_below: suggested,
            text: format!(
                "tier {} (n={}, mean rounds to accept {:.2}): below {:.2} -> {:.2} ({direction}); suggestion only",
                row.tier, row.n, mean, below, suggested
            ),
        });
    }
    out
}

fn round2(x: f64) -> f64 {
    (x * 100.0).round() / 100.0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn review_run(outcome: &str) -> RunRecord {
        RunRecord {
            id: 0,
            unit: "u".into(),
            pipeline: "p".into(),
            step: "review".into(),
            role: "review".into(),
            agent: "a".into(),
            lane: None,
            attempt: 1,
            started: Utc::now(),
            finished: None,
            state: "done".into(),
            outcome: Some(outcome.into()),
            prompt_sha: None,
            variant: None,
            config_snapshot: None,
            parent_run: None,
            run_dir: None,
            record: serde_json::json!({}),
        }
    }

    /// builtin:review reports a REWORK as `rework`: it is a decided rejection, so a lane that
    /// reworks one unit and accepts it next time has an acceptance rate of 50%, not 100%.
    #[test]
    fn a_rework_counts_as_a_rejection() {
        let mut g = Group::default();
        g.add(&review_run("rework"), true);
        g.add(&review_run("accept"), true);
        g.add(&review_run("unclear"), true);
        g.finish();
        assert_eq!((g.accepted, g.rejected, g.unclear), (1, 1, 1));
        assert_eq!(g.acceptance_rate, Some(0.5));
    }
}
