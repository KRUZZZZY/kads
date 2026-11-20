//! Ranking of ready fix units (D-48). Within each selection class the first unit in the ranked
//! order is the one a lane takes. The order is lexicographic over the terms of `[ranking]`; when
//! no `[ranking]` is written it is the D-15 order, through the same code (`DEFAULT_RANK_TERMS`).
//!
//! A term reads one fact of a unit and gives it a key. Keys compare with `total_cmp` for numbers
//! and by instant for times, so the default order is exactly what `pick_fix` computed before.

use std::cmp::Ordering;

use chrono::{DateTime, Utc};
use kads_core::config::policy::DEFAULT_RANK_TERMS;
use kads_core::config::ConfigSet;
use kads_core::expr::Expr;
use kads_core::model::{UnitKind, UnitStatus};
use kads_core::records::Unit;
use kads_core::timeutil::fmt_local;
use serde::Serialize;

use crate::expr_ctx::unit_fact;

/// The terms a ranking may name (`RANK_TERMS`), as values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Term {
    Ci,
    Urgent,
    Terra,
    Pinned,
    Priority,
    Pct,
    TierRank,
    Escalation,
    Rework,
    Age,
    Kind,
    Round,
    Clef,
}

impl Term {
    /// The name the config uses (one of `RANK_TERMS`).
    pub fn name(self) -> &'static str {
        match self {
            Term::Ci => "ci",
            Term::Urgent => "urgent",
            Term::Terra => "terra",
            Term::Pinned => "pinned",
            Term::Priority => "priority",
            Term::Pct => "pct",
            Term::TierRank => "tier_rank",
            Term::Escalation => "escalation",
            Term::Rework => "rework",
            Term::Age => "age",
            Term::Kind => "kind",
            Term::Round => "round",
            Term::Clef => "clef",
        }
    }

    pub fn parse(name: &str) -> Option<Term> {
        Some(match name {
            "ci" => Term::Ci,
            "urgent" => Term::Urgent,
            "terra" => Term::Terra,
            "pinned" => Term::Pinned,
            "priority" => Term::Priority,
            "pct" => Term::Pct,
            "tier_rank" => Term::TierRank,
            "escalation" => Term::Escalation,
            "rework" => Term::Rework,
            "age" => Term::Age,
            "kind" => Term::Kind,
            "round" => Term::Round,
            "clef" => Term::Clef,
            _ => return None,
        })
    }
}

/// One term of the active ranking: which fact, and whether larger comes first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Spec {
    pub term: Term,
    pub desc: bool,
}

impl Spec {
    /// `name asc` or `name desc`.
    pub fn text(&self) -> String {
        format!("{} {}", self.term.name(), if self.desc { "desc" } else { "asc" })
    }
}

/// The terms in force: the `[ranking]` terms when written, else the D-15 terms.
pub fn specs(cfg: &ConfigSet) -> Vec<Spec> {
    let from = |name: &str, order: &str| Term::parse(name).map(|term| Spec { term, desc: order == "desc" });
    match &cfg.policy.ranking {
        Some(r) => r.terms.iter().filter_map(|t| from(&t.term, &t.order)).collect(),
        None => DEFAULT_RANK_TERMS.iter().filter_map(|(n, o)| from(n, o)).collect(),
    }
}

/// True when `[ranking]` is written. Explanations show the deciding terms only then, or with
/// `--explain-rank`.
pub fn configured(cfg: &ConfigSet) -> bool {
    cfg.policy.ranking.is_some()
}

/// A term's key for one unit. Numbers and booleans are `Num`; ages are `Time`.
#[derive(Debug, Clone, Copy)]
pub enum Key {
    Num(f64),
    Time(DateTime<Utc>),
}

impl Key {
    fn cmp(self, other: Key) -> Ordering {
        match (self, other) {
            (Key::Num(a), Key::Num(b)) => a.total_cmp(&b),
            (Key::Time(a), Key::Time(b)) => a.cmp(&b),
            _ => Ordering::Equal,
        }
    }
}

/// A unit's key and shown value for one term.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TermValue {
    pub term: String,
    pub value: String,
}

/// The keys of one unit under the given terms, with the text each term shows.
#[derive(Debug, Clone)]
pub struct Keyed {
    pub keys: Vec<Key>,
    pub shown: Vec<String>,
}

/// The key and shown text of one term for one unit. `unit.data` flags read `false` when unset.
pub fn term_key(cfg: &ConfigSet, term: Term, u: &Unit) -> (Key, String) {
    term_key_shown(cfg, term, u, true)
}

/// [`term_key`]; with `show` false the text is left empty and not formatted (D-105: a tick sorts
/// thousands of candidates per lane and only compares the keys).
fn term_key_shown(cfg: &ConfigSet, term: Term, u: &Unit, show: bool) -> (Key, String) {
    let text = |make: &dyn Fn() -> String| if show { make() } else { String::new() };
    let flag = |name: &str| u.data.get(name).and_then(serde_json::Value::as_bool).unwrap_or(false);
    let yes_no = |b: bool| (Key::Num(if b { 1.0 } else { 0.0 }), text(&|| if b { "yes" } else { "no" }.to_string()));
    match term {
        Term::Ci => yes_no(u.ci),
        Term::Urgent => yes_no(u.urgent),
        Term::Terra => yes_no(flag("terra") || sweep_terra(cfg, u)),
        Term::Pinned => yes_no(flag("pinned")),
        Term::Rework => yes_no(matches!(u.status, UnitStatus::Rework | UnitStatus::Retry)),
        Term::Priority => (Key::Num(u.priority as f64), text(&|| u.priority.to_string())),
        Term::Pct => {
            let p = u.pct.unwrap_or(0.5);
            (Key::Num(p), text(&|| format!("{p:.2}")))
        }
        Term::TierRank => {
            // The position of the unit's tier in the ladder of its kind (tiers.toml `[ladder]`).
            // A tier not on that ladder, or no tier, ranks after every rung.
            let ladder = match u.kind {
                UnitKind::Feature => &cfg.tiers.ladder.feature,
                UnitKind::Bug | UnitKind::Claim | UnitKind::TestFix => &cfg.tiers.ladder.bug,
                UnitKind::Doctor => &cfg.tiers.ladder.doctor,
                UnitKind::Port | UnitKind::Integration => &[][..],
            };
            let index = u.tier.as_deref().and_then(|t| ladder.iter().position(|x| x == t));
            match index {
                Some(i) => (Key::Num(i as f64), text(&|| i.to_string())),
                None => (Key::Num(ladder.len() as f64), text(&|| "unranked".to_string())),
            }
        }
        Term::Escalation => (Key::Num(f64::from(u.escalation_level)), text(&|| u.escalation_level.to_string())),
        Term::Age => (Key::Time(u.created_at), text(&|| fmt_local(u.created_at))),
        Term::Kind => {
            let kinds = cfg.policy.ranking.as_ref().map(|r| r.kind_order.as_slice()).unwrap_or(&[]);
            let index = kinds.iter().position(|k| k == u.kind.as_str());
            match index {
                Some(i) => (Key::Num(i as f64), text(&|| u.kind.as_str().to_string())),
                None => (Key::Num(kinds.len() as f64), text(&|| u.kind.as_str().to_string())),
            }
        }
        Term::Round => (Key::Num(f64::from(u.round)), text(&|| u.round.to_string())),
        // Clef's urgency rank from intake (D-89): `data.clef_rank`, 0 least and 1 most urgent. A unit
        // Clef has not ranked reads `[intake].default_rank`, so the existing queue keeps its order.
        Term::Clef => match clef_rank(u) {
            Some(r) => (Key::Num(r), text(&|| format!("{r:.2}"))),
            None => {
                let d = cfg.policy.intake.default_rank;
                (Key::Num(d), text(&|| format!("{d:.2} (unranked)")))
            }
        },
    }
}

/// Clef's rank of a unit (`data.clef_rank`) when it is a number in [0, 1].
pub fn clef_rank(u: &Unit) -> Option<f64> {
    u.data.get("clef_rank").and_then(serde_json::Value::as_f64).filter(|r| (0.0..=1.0).contains(r))
}

/// True when the sweep gate is configured (enabled, in either mode) and its `item_filter` selects this
/// unit (D-81). The filter is read over `unit.*` only: a `lane.*` fact is missing here, so such a
/// filter does not match. With no enabled `[sweep_gate]` this is false and the term reads `data.terra`.
fn sweep_terra(cfg: &ConfigSet, u: &Unit) -> bool {
    let gate = &cfg.policy.sweep_gate;
    if !gate.enabled {
        return false;
    }
    let facts = |path: &str| path.strip_prefix("unit.").and_then(|field| unit_fact(cfg, u, field));
    // The filter is parsed once per text, not once per unit (D-105): a tick ranks thousands.
    PARSED_FILTER.with(|cell| {
        let mut cached = cell.borrow_mut();
        if cached.as_ref().is_none_or(|(text, _)| *text != gate.item_filter) {
            *cached = Some((gate.item_filter.clone(), Expr::parse(&gate.item_filter).ok()));
        }
        cached.as_ref().and_then(|(_, expr)| expr.as_ref()).is_some_and(|expr| expr.eval_bool(&facts))
    })
}

thread_local! {
    /// The last `[sweep_gate].item_filter` parsed by [`sweep_terra`], with its parse (None: invalid).
    static PARSED_FILTER: std::cell::RefCell<Option<(String, Option<Expr>)>> = const { std::cell::RefCell::new(None) };
}

/// Keys for every term of `specs`, for one unit.
pub fn keyed(cfg: &ConfigSet, specs: &[Spec], u: &Unit) -> Keyed {
    keyed_shown(cfg, specs, u, true)
}

/// [`keyed`] with every shown text empty: for sorting only (D-105).
pub fn sort_keys(cfg: &ConfigSet, specs: &[Spec], u: &Unit) -> Keyed {
    keyed_shown(cfg, specs, u, false)
}

fn keyed_shown(cfg: &ConfigSet, specs: &[Spec], u: &Unit, show: bool) -> Keyed {
    let mut keys = Vec::with_capacity(specs.len());
    let mut shown = Vec::with_capacity(specs.len());
    for s in specs {
        let (k, text) = term_key_shown(cfg, s.term, u, show);
        keys.push(k);
        shown.push(text);
    }
    Keyed { keys, shown }
}

/// Compare two keyed units under the specs: the first term that differs decides.
pub fn compare(specs: &[Spec], a: &Keyed, b: &Keyed) -> Ordering {
    for (i, s) in specs.iter().enumerate() {
        let ord = a.keys[i].cmp(b.keys[i]);
        if ord != Ordering::Equal {
            return if s.desc { ord.reverse() } else { ord };
        }
    }
    Ordering::Equal
}

/// The term names and orders in force, as text: `urgent desc, priority asc, ...`.
pub fn describe(specs: &[Spec]) -> String {
    let parts: Vec<String> = specs.iter().map(Spec::text).collect();
    parts.join(", ")
}

/// Terms on which two keyed units differ, in ranking order, with both shown values. At most
/// `limit` of them.
pub fn differing(specs: &[Spec], chosen: &Keyed, other: &Keyed, limit: usize) -> Vec<(String, String, String)> {
    let mut out = Vec::new();
    for (i, s) in specs.iter().enumerate() {
        if chosen.keys[i].cmp(other.keys[i]) != Ordering::Equal {
            out.push((s.term.name().to_string(), chosen.shown[i].clone(), other.shown[i].clone()));
            if out.len() == limit {
                break;
            }
        }
    }
    out
}
