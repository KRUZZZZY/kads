//! Benchmark of models on fix attempts (F-215 per-model rows, F-216 difficulty-adjusted
//! expectation, F-217 sample sizes, F-218 markdown table, F-219 rejection categories).
//! For the runs of any pipeline (roles, agents, prompt variants, tiers) see `analytics` and `kads stats`.
//!
//! An attempt is a fix-lane implementation session that finished in state `done` or `killed`.
//! Every other state (`limit`, `refused`, `transient`, `cancelled`, `driver-error`, ...) is not
//! an attempt (F-024, P-05). Only bug and feature units are counted.
//!
//! Each attempt is credited with the first accept or rework verdict on its unit that comes after
//! the session finished and before the unit's next attempt. The attempt is *decided* when such a
//! verdict exists, *accepted* when the verdict is an accepted-ledger row, and a *first pass* when
//! it is accepted with no rework verdict earlier on the same unit.
//!
//! Difficulty is the unit's `pct` (0 = easiest; a missing value counts as 0.5). One logistic
//! curve `p = 1 / (1 + exp(-(a + b * pct)))` is fitted over all decided attempts, and a model's
//! expected acceptance is the mean of that curve over its own decided attempts.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::path::PathBuf;

use anyhow::Result;
use chrono::{DateTime, TimeZone, Utc};
use kads_core::model::{EventKind, LaneRole, UnitKind};
use kads_core::records::Unit;
use kads_store::{EventFilter, Store};
use serde::Serialize;
use serde_json::{json, Value};

use crate::contract::{StageInput, StageOutput};
use crate::runner::InternalStage;

/// Logistic fit: ridge term that keeps the Newton step defined on separable or constant data.
const RIDGE: f64 = 1e-6;
/// Difficulty used for attempts whose unit has no `pct`.
const DEFAULT_PCT: f64 = 0.5;

/// One row of the benchmark: a model on one unit kind (`"bug"` or `"feature"`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ModelRow {
    pub model: String,
    pub kind: String,
    /// Finished attempts (done or killed fix sessions).
    pub attempts: u32,
    /// Attempts whose unit later received an accept or rework verdict.
    pub decided: u32,
    pub accepted: u32,
    /// Accepted with no earlier rework on the unit.
    pub first_pass: u32,
    /// Mean `pct` over attempts whose unit has one.
    pub mean_pct: Option<f64>,
    /// Attempts with a `pct` behind `mean_pct`.
    pub pct_n: u32,
    /// Mean wall time per attempt, over attempts with a finish time.
    pub minutes_per_attempt: Option<f64>,
    /// Accepted per hour of attempt time; only when every attempt has a finish time.
    pub accepted_per_hour: Option<f64>,
    /// Mean output tokens over the attempts that have them (see `token_coverage`).
    pub output_tokens_per_attempt: Option<f64>,
    /// Output tokens of all attempts divided by accepted; only when every attempt has tokens.
    pub output_tokens_per_accept: Option<f64>,
    /// Cost of all attempts divided by accepted; only when every attempt has a cost.
    pub cost_per_accept: Option<f64>,
    /// Fraction of attempts with output-token data.
    pub token_coverage: f64,
    /// Fraction of attempts with cost data.
    pub cost_coverage: f64,
    /// Mean of the fitted acceptance curve over the decided attempts.
    pub expected_rate: Option<f64>,
    /// `accepted / decided - expected_rate`, as a fraction (0.1 = 10 points).
    pub diff_from_expected: Option<f64>,
}

/// The fitted acceptance curve `p = 1 / (1 + exp(-(a + b * pct)))` and its sample size.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Logit {
    pub a: f64,
    pub b: f64,
    /// Decided attempts the curve was fitted on.
    pub n: u32,
}

impl Logit {
    pub fn p(&self, pct: f64) -> f64 {
        1.0 / (1.0 + (-(self.a + self.b * pct)).exp())
    }
}

/// The whole benchmark for one window.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Benchmark {
    /// Start of the window; `None` means all time.
    pub since: Option<DateTime<Utc>>,
    pub fit: Logit,
    pub rows: Vec<ModelRow>,
}

/// Internal: one finished fix session on a bug or feature unit, with its verdict.
#[derive(Debug, Clone)]
struct Attempt {
    unit: String,
    kind: &'static str,
    model: String,
    started: DateTime<Utc>,
    finished: Option<DateTime<Utc>>,
    output_tokens: Option<u64>,
    cost_usd: Option<f64>,
    pct: Option<f64>,
    counted: bool,
    decided: bool,
    accepted: bool,
    first_pass: bool,
}

impl Attempt {
    fn end(&self) -> DateTime<Utc> {
        self.finished.unwrap_or(self.started)
    }
}

/// A row of the `holds` table (F-033), read raw because the store has no typed accessor.
#[derive(Debug, Clone)]
pub(crate) struct HoldRow {
    pub issue: String,
    pub at: Option<DateTime<Utc>>,
    pub status: String,
    pub reason: String,
}

/// A row of the `trains` table; `at` is the finish time, or the start when unfinished.
#[derive(Debug, Clone)]
pub(crate) struct TrainRow {
    pub name: String,
    pub at: Option<DateTime<Utc>>,
    pub verdict: String,
    pub reason: String,
}

/// Parses a stored timestamp: RFC 3339 as the store writes it, or a naive UTC time.
pub(crate) fn parse_at(s: &str) -> Option<DateTime<Utc>> {
    if let Ok(d) = DateTime::parse_from_rfc3339(s) {
        return Some(d.with_timezone(&Utc));
    }
    chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S%.f")
        .ok()
        .map(|n| Utc.from_utc_datetime(&n))
}

pub(crate) fn holds(store: &Store) -> Result<Vec<HoldRow>> {
    let mut stmt = store.conn().prepare("SELECT issue, at, status, reason FROM holds ORDER BY id")?;
    let rows = stmt.query_map([], |r| {
        Ok(HoldRow {
            issue: r.get(0)?,
            at: parse_at(&r.get::<_, String>(1)?),
            status: r.get(2)?,
            reason: r.get(3)?,
        })
    })?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

pub(crate) fn trains(store: &Store) -> Result<Vec<TrainRow>> {
    let mut stmt = store
        .conn()
        .prepare("SELECT name, started, finished, verdict, reason FROM trains ORDER BY id")?;
    let rows = stmt.query_map([], |r| {
        let started: String = r.get(1)?;
        let finished: Option<String> = r.get(2)?;
        let at = finished.as_deref().and_then(parse_at).or_else(|| parse_at(&started));
        Ok(TrainRow {
            name: r.get(0)?,
            at,
            verdict: r.get::<_, Option<String>>(3)?.unwrap_or_default(),
            reason: r.get(4)?,
        })
    })?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

/// The start of time for the store's text timestamps (all rows are after it).
pub(crate) fn epoch() -> DateTime<Utc> {
    Utc.timestamp_opt(0, 0).single().expect("unix epoch is representable")
}

fn within(t: DateTime<Utc>, lower: DateTime<Utc>, upper: Option<DateTime<Utc>>) -> bool {
    if t < lower {
        return false;
    }
    match upper {
        Some(u) => t < u,
        None => true,
    }
}

fn load(store: &Store, since: Option<DateTime<Utc>>) -> Result<Vec<Attempt>> {
    let units: HashMap<String, Unit> = store.list_units()?.into_iter().map(|u| (u.id.clone(), u)).collect();

    let mut attempts: Vec<Attempt> = Vec::new();
    for s in store.sessions_since(epoch())? {
        if s.role != LaneRole::Fix
            || s.purpose != "implementation"
            || !matches!(s.state.as_str(), "done" | "killed")
        {
            continue;
        }
        let Some(unit) = units.get(&s.unit) else { continue };
        let kind = match unit.kind {
            UnitKind::Bug => "bug",
            UnitKind::Feature => "feature",
            _ => continue,
        };
        let counted = match since {
            Some(t) => s.started >= t,
            None => true,
        };
        attempts.push(Attempt {
            unit: s.unit.clone(),
            kind,
            model: s.model.clone(),
            started: s.started,
            finished: s.finished,
            output_tokens: s.output_tokens,
            cost_usd: s.cost_usd,
            pct: unit.pct,
            counted,
            decided: false,
            accepted: false,
            first_pass: false,
        });
    }

    // Verdicts per unit: accept and rework decisions, and the rework times for first pass.
    let mut decisions: HashMap<String, Vec<(DateTime<Utc>, bool)>> = HashMap::new();
    let mut reworks: HashMap<String, Vec<DateTime<Utc>>> = HashMap::new();
    let verdict_events = store.events(&EventFilter { kind: Some(EventKind::Verdict), ..Default::default() })?;
    for e in verdict_events {
        let (Some(unit), Some(decision)) = (e.unit.clone(), e.data.get("decision").and_then(Value::as_str)) else {
            continue;
        };
        match decision {
            "accept" => decisions.entry(unit).or_default().push((e.at, true)),
            "rework" => {
                decisions.entry(unit.clone()).or_default().push((e.at, false));
                reworks.entry(unit).or_default().push(e.at);
            }
            _ => {}
        }
    }

    // Accepted-ledger rows per unit.
    let mut accepts: HashMap<String, Vec<DateTime<Utc>>> = HashMap::new();
    for a in store.accepted_rows()? {
        accepts.entry(a.unit).or_default().push(a.at);
    }

    // Credit each attempt with the verdict that falls before the unit's next attempt.
    let mut by_unit: HashMap<String, Vec<usize>> = HashMap::new();
    for (i, a) in attempts.iter().enumerate() {
        by_unit.entry(a.unit.clone()).or_default().push(i);
    }
    for idxs in by_unit.values_mut() {
        idxs.sort_by_key(|&i| attempts[i].end());
        for (pos, &i) in idxs.iter().enumerate() {
            let lower = attempts[i].end();
            let upper = idxs.get(pos + 1).map(|&j| attempts[j].end());
            let unit = attempts[i].unit.clone();
            let dec = decisions
                .get(&unit)
                .into_iter()
                .flatten()
                .filter(|d| within(d.0, lower, upper))
                .min_by_key(|d| d.0)
                .copied();
            let acc = accepts
                .get(&unit)
                .into_iter()
                .flatten()
                .copied()
                .filter(|t| within(*t, lower, upper))
                .min();
            let (accepted, acc_at) = match (acc, dec) {
                (Some(a), Some((d, _))) => (a <= d, Some(a)),
                (Some(a), None) => (true, Some(a)),
                (None, _) => (false, None),
            };
            let first_pass = match acc_at {
                Some(a) => accepted && !reworks.get(&unit).is_some_and(|r| r.iter().any(|t| *t < a)),
                None => false,
            };
            let attempt = &mut attempts[i];
            attempt.decided = dec.is_some() || acc.is_some();
            attempt.accepted = accepted;
            attempt.first_pass = first_pass;
        }
    }
    Ok(attempts)
}

/// Logistic fit by Newton's method with a small ridge term. Points are `(pct, accepted)`.
/// With no points the curve is `p = 0.5`.
pub fn fit_logit(points: &[(f64, bool)]) -> Logit {
    let (mut a, mut b) = (0.0_f64, 0.0_f64);
    for _ in 0..100 {
        let mut g0 = -RIDGE * a;
        let mut g1 = -RIDGE * b;
        let mut h00 = RIDGE;
        let mut h01 = 0.0;
        let mut h11 = RIDGE;
        for &(x, y) in points {
            let p = 1.0 / (1.0 + (-(a + b * x)).exp());
            let w = p * (1.0 - p);
            let r = if y { 1.0 } else { 0.0 } - p;
            g0 += r;
            g1 += r * x;
            h00 += w;
            h01 += w * x;
            h11 += w * x * x;
        }
        let det = h00 * h11 - h01 * h01;
        if !det.is_finite() || det <= 0.0 {
            break;
        }
        let da = (h11 * g0 - h01 * g1) / det;
        let db = (-h01 * g0 + h00 * g1) / det;
        a += da;
        b += db;
        if !a.is_finite() || !b.is_finite() {
            return Logit { a: 0.0, b: 0.0, n: points.len() as u32 };
        }
        if da.abs().max(db.abs()) < 1e-10 {
            break;
        }
    }
    Logit { a, b, n: points.len() as u32 }
}

fn mean(values: &[f64]) -> Option<f64> {
    if values.is_empty() {
        None
    } else {
        Some(values.iter().sum::<f64>() / values.len() as f64)
    }
}

fn row(kind: &str, model: &str, list: &[&Attempt], fit: &Logit) -> ModelRow {
    let attempts = list.len();
    let decided: Vec<&&Attempt> = list.iter().filter(|a| a.decided).collect();
    let accepted = list.iter().filter(|a| a.accepted).count();
    let first_pass = list.iter().filter(|a| a.first_pass).count();

    let pcts: Vec<f64> = list.iter().filter_map(|a| a.pct).collect();
    let minutes: Vec<f64> = list
        .iter()
        .filter_map(|a| a.finished.map(|f| (f - a.started).num_milliseconds() as f64 / 60_000.0))
        .collect();
    let minutes_total: f64 = minutes.iter().sum();
    let accepted_per_hour = if !minutes.is_empty() && minutes.len() == attempts && minutes_total > 0.0 {
        Some(accepted as f64 / (minutes_total / 60.0))
    } else {
        None
    };

    let tokens: Vec<u64> = list.iter().filter_map(|a| a.output_tokens).collect();
    let token_sum: u64 = tokens.iter().sum();
    let output_tokens_per_accept = if tokens.len() == attempts && accepted > 0 {
        Some(token_sum as f64 / accepted as f64)
    } else {
        None
    };
    let output_tokens_per_attempt = if tokens.is_empty() {
        None
    } else {
        Some(token_sum as f64 / tokens.len() as f64)
    };

    let costs: Vec<f64> = list.iter().filter_map(|a| a.cost_usd).collect();
    let cost_per_accept = if costs.len() == attempts && accepted > 0 {
        Some(costs.iter().sum::<f64>() / accepted as f64)
    } else {
        None
    };

    let (expected_rate, diff_from_expected) = if decided.is_empty() {
        (None, None)
    } else {
        let expected = decided.iter().map(|a| fit.p(a.pct.unwrap_or(DEFAULT_PCT))).sum::<f64>() / decided.len() as f64;
        let raw = accepted as f64 / decided.len() as f64;
        (Some(expected), Some(raw - expected))
    };

    ModelRow {
        model: model.to_string(),
        kind: kind.to_string(),
        attempts: attempts as u32,
        decided: decided.len() as u32,
        accepted: accepted as u32,
        first_pass: first_pass as u32,
        mean_pct: mean(&pcts),
        pct_n: pcts.len() as u32,
        minutes_per_attempt: mean(&minutes),
        accepted_per_hour,
        output_tokens_per_attempt,
        output_tokens_per_accept,
        cost_per_accept,
        token_coverage: tokens.len() as f64 / attempts as f64,
        cost_coverage: costs.len() as f64 / attempts as f64,
        expected_rate,
        diff_from_expected,
    }
}

/// Computes the benchmark over attempts that started at or after `since` (all time if `None`).
pub fn compute(store: &Store, since: Option<DateTime<Utc>>) -> Result<Benchmark> {
    let attempts = load(store, since)?;
    let counted: Vec<&Attempt> = attempts.iter().filter(|a| a.counted).collect();
    let points: Vec<(f64, bool)> = counted
        .iter()
        .filter(|a| a.decided)
        .map(|a| (a.pct.unwrap_or(DEFAULT_PCT), a.accepted))
        .collect();
    let fit = fit_logit(&points);

    let mut groups: BTreeMap<(&str, &str), Vec<&Attempt>> = BTreeMap::new();
    for a in &counted {
        groups.entry((a.kind, a.model.as_str())).or_default().push(*a);
    }
    let rows = groups.iter().map(|((kind, model), list)| row(kind, model, list, &fit)).collect();
    Ok(Benchmark { since, fit, rows })
}

fn share(num: u32, den: u32) -> String {
    if den == 0 {
        "–".to_string()
    } else {
        format!("{:.0}% (n={den})", 100.0 * f64::from(num) / f64::from(den))
    }
}

fn cell_opt(value: Option<String>) -> String {
    value.unwrap_or_else(|| "–".to_string())
}

/// Markdown report: one table per unit kind, with sample sizes in every figure (F-217, F-218).
pub fn markdown(b: &Benchmark) -> String {
    let mut out = String::from("# Model benchmark\n\n");
    match b.since {
        Some(s) => {
            let _ = writeln!(out, "Window: since {}\n", s.to_rfc3339());
        }
        None => out.push_str("Window: all time\n\n"),
    }
    if b.rows.is_empty() {
        out.push_str("No fix attempts in the window.\n");
        return out;
    }
    for (kind, title) in [("bug", "Bug fixes"), ("feature", "Features")] {
        let rows: Vec<&ModelRow> = b.rows.iter().filter(|r| r.kind == kind).collect();
        if rows.is_empty() {
            continue;
        }
        let _ = writeln!(out, "## {title}\n");
        out.push_str(
            "| Model | n decided | Accepted % | First pass % | Mean difficulty | Expected % | Diff \
             | Min/attempt | Accepted/hour | Out tok/accept | $/accept | token coverage |\n",
        );
        out.push_str("|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|\n");
        for r in rows {
            let model = r.model.replace('|', "\\|");
            let difficulty = r.mean_pct.map(|p| format!("{p:.2} (n={})", r.pct_n));
            let expected = r.expected_rate.map(|e| format!("{:.0}% (n={})", 100.0 * e, r.decided));
            let diff = r.diff_from_expected.map(|d| format!("{:+.0} pp (n={})", 100.0 * d, r.decided));
            let minutes = r.minutes_per_attempt.map(|m| format!("{m:.1} (n={})", r.attempts));
            let per_hour = r.accepted_per_hour.map(|h| format!("{h:.2} (n={})", r.attempts));
            let tokens = r.output_tokens_per_accept.map(|t| format!("{t:.0} (n={})", r.accepted));
            let cost = r.cost_per_accept.map(|c| format!("${c:.2} (n={})", r.accepted));
            let _ = writeln!(
                out,
                "| {model} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {:.0}% (n={}) |",
                r.decided,
                share(r.accepted, r.decided),
                share(r.first_pass, r.decided),
                cell_opt(difficulty),
                cell_opt(expected),
                cell_opt(diff),
                cell_opt(minutes),
                cell_opt(per_hour),
                cell_opt(tokens),
                cell_opt(cost),
                100.0 * r.token_coverage,
                r.attempts,
            );
        }
        out.push('\n');
    }
    let _ = writeln!(
        out,
        "Notes: n is the number of decided attempts unless a cell says otherwise. First pass means \
         accepted with no earlier rework on the unit. Diff is accepted rate minus the difficulty-adjusted \
         expected rate, in percentage points. Expected rate uses p = 1 / (1 + exp(-(a + b * pct))) with \
         a = {:.3}, b = {:.3}, fitted on n = {} decided attempts. Token and cost figures show their coverage; \
         per-accept figures appear only when every attempt has the field.",
        b.fit.a, b.fit.b, b.fit.n
    );
    out
}

/// Rejection findings per model and category (F-219). Reads `Verdict` events with
/// `data.rejection.blocking` (or `data.blocking`); each entry is `[category, finding]` in the
/// pipeline's own format, or an object with `category`. Missing fields count as `unknown`.
pub fn rejection_breakdown(store: &Store, since: Option<DateTime<Utc>>) -> Result<BTreeMap<String, BTreeMap<String, u32>>> {
    let events = store.events(&EventFilter { since, kind: Some(EventKind::Verdict), ..Default::default() })?;
    let mut out: BTreeMap<String, BTreeMap<String, u32>> = BTreeMap::new();
    for e in events {
        let blocking = e
            .data
            .pointer("/rejection/blocking")
            .or_else(|| e.data.get("blocking"))
            .and_then(Value::as_array);
        let Some(entries) = blocking else { continue };
        let model = e.data.get("model").and_then(Value::as_str).unwrap_or("unknown").to_string();
        for entry in entries {
            let category = category_of(entry).unwrap_or_else(|| "unknown".to_string());
            *out.entry(model.clone()).or_default().entry(category).or_insert(0) += 1;
        }
    }
    Ok(out)
}

fn category_of(v: &Value) -> Option<String> {
    match v {
        Value::Array(items) => items.first().and_then(Value::as_str).map(str::to_string),
        Value::Object(_) => v.get("category").and_then(Value::as_str).map(str::to_string),
        Value::String(s) => Some(s.clone()),
        _ => None,
    }
}

/// Internal stage `benchmark`. It reads the store at `db`, because `InternalStage::run` gets no
/// store handle. Outputs: `benchmark` (JSON) and `benchmark_md` (markdown).
pub struct BenchmarkStage {
    db: PathBuf,
}

impl BenchmarkStage {
    pub fn new(db: impl Into<PathBuf>) -> BenchmarkStage {
        BenchmarkStage { db: db.into() }
    }
}

impl InternalStage for BenchmarkStage {
    fn name(&self) -> &str {
        "benchmark"
    }

    fn run(&self, _input: &StageInput) -> Result<StageOutput> {
        let store = Store::open(&self.db)?;
        let bench = compute(&store, None)?;
        let md = markdown(&bench);
        let mut outputs = std::collections::BTreeMap::new();
        outputs.insert("benchmark".to_string(), serde_json::to_value(&bench)?);
        outputs.insert("benchmark_md".to_string(), json!(md));
        Ok(StageOutput {
            ok: true,
            summary: format!("{} model row(s)", bench.rows.len()),
            outputs,
            ..Default::default()
        })
    }
}
