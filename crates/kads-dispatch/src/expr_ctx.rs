//! The expression context for lane `when`, policy `when` and policy `unit_filter`. It resolves the
//! dotted names of `kads_core::expr` against the config and the tick's world. An unknown name is
//! `None`, which the evaluator reads as missing (false).

use std::collections::BTreeMap;

use chrono::{Datelike, Local, NaiveDate, Timelike};
use kads_core::config::lanes::Lane;
use kads_core::config::policy::LaneView;
use kads_core::config::roles::RoleKind;
use kads_core::config::ConfigSet;
use kads_core::expr::{Expr, ExprContext, Value};
use kads_core::records::Unit;
use kads_quota::admit::admit;
use serde_json::Value as Json;

use crate::position::{lane_role, position, waiting_at_kind};
use crate::world::World;

/// A policy may name another policy in its `when`; this bounds the chain so a cycle ends.
pub const MAX_DEPTH: u8 = 4;

/// Priority of a unit whose `pct` is unset. Matches the default used by the `max_pct` filter.
const DEFAULT_PCT: f64 = 0.5;

const WEEKDAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];

/// Per-channel facts for one unit, gathered by the caller (the pipeline router reads the store;
/// dispatch never does).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ChannelFact {
    /// Records on the channel written by the unit or by its parent.
    pub count: usize,
    /// The unit has children and every child is `done`.
    pub all_done: bool,
}

/// Store-derived facts a pipeline gate may read (DESIGN-ROLES §4.1): `channel.<name>.*` and
/// `run.<role>.outcome`. Absent facts read as zero or missing.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PipelineFacts {
    pub channels: BTreeMap<String, ChannelFact>,
    /// Role -> outcome of the latest finished run of that role on the unit.
    pub run_outcomes: BTreeMap<String, String>,
}

/// Everything an expression may read: the config, the world, and optionally the lane and unit
/// being judged. `depth` counts policy-to-policy references. `facts` is set only by the pipeline
/// router; lane and policy evaluation leave it `None`, so `channel.*` and `run.*` are missing there.
pub struct EvalCtx<'a> {
    pub cfg: &'a ConfigSet,
    pub world: &'a World,
    pub lane: Option<&'a Lane>,
    pub unit: Option<&'a Unit>,
    pub depth: u8,
    pub facts: Option<&'a PipelineFacts>,
}

impl ExprContext for EvalCtx<'_> {
    fn get(&self, path: &str) -> Option<Value> {
        let (root, rest) = path.split_once('.').unwrap_or((path, ""));
        match root {
            "policy" => Some(Value::Bool(policy_active(self.cfg, self.world, rest, self.depth))),
            "lane" => self.lane_value(rest),
            "signal" => self.world.signals.get(rest).map(|on| Value::Bool(*on)),
            "account" => self.account_value(rest),
            "time" => self.time_value(rest),
            "queue" => self.queue_value(rest),
            "unit" => self.unit_value(rest),
            "now" => self.time_value(rest),
            "channel" => self.channel_value(rest),
            "run" => self.run_value(rest),
            "prev" => self.prev_value(rest),
            _ => None,
        }
    }
}

impl EvalCtx<'_> {
    fn lane_value(&self, field: &str) -> Option<Value> {
        let lane = self.lane?;
        Some(match field {
            "name" => Value::Str(lane.name.clone()),
            "kind" => Value::Str(lane.kind.as_str().to_string()),
            "role" => Value::Str(lane_role(self.cfg, lane).as_str().to_string()),
            "roles" => Value::List(self.cfg.lane_roles(lane).into_iter().map(Value::Str).collect()),
            "account" => Value::Str(lane.account.clone().unwrap_or_default()),
            "slot_group" => Value::Str(lane.slot_group.clone()),
            "urgent_only" => Value::Bool(lane.urgent_only),
            other => Value::Bool(lane.has_flag(other)),
        })
    }

    /// `account.<name>.limited` and `account.<name>.ok`, judged without urgency.
    fn account_value(&self, rest: &str) -> Option<Value> {
        let (name, field) = rest.rsplit_once('.')?;
        let ok = admit(self.cfg, &self.world.quota, name, false, self.world.now).is_ok();
        match field {
            "limited" => Some(Value::Bool(!ok)),
            "ok" => Some(Value::Bool(ok)),
            _ => None,
        }
    }

    fn time_value(&self, field: &str) -> Option<Value> {
        let local = self.world.now.with_timezone(&Local);
        match field {
            "hour" => Some(Value::Num(f64::from(local.hour()))),
            "weekday" => {
                let day = usize::try_from(local.weekday().num_days_from_monday()).ok()?;
                Some(Value::Str(WEEKDAYS.get(day)?.to_string()))
            }
            _ => None,
        }
    }

    /// `channel.<name>.count`, `.any` (count > 0) and `.all` (every child of the unit is done).
    /// Name may contain dots; the field is the last segment.
    fn channel_value(&self, rest: &str) -> Option<Value> {
        let facts = self.facts?;
        let (name, field) = rest.rsplit_once('.')?;
        let fact = facts.channels.get(name).copied().unwrap_or_default();
        match field {
            "count" => Some(count(fact.count)),
            "any" => Some(Value::Bool(fact.count > 0)),
            "all" => Some(Value::Bool(fact.all_done)),
            _ => None,
        }
    }

    /// `run.<role>.outcome`: the latest finished run of the role on the unit. Missing when none.
    fn run_value(&self, rest: &str) -> Option<Value> {
        let facts = self.facts?;
        let (role, field) = rest.rsplit_once('.')?;
        match field {
            "outcome" => facts.run_outcomes.get(role).map(|o| Value::Str(o.clone())),
            _ => None,
        }
    }

    /// `prev.outcome` and `prev.step`: the step and outcome the unit last left, from `data.prev`.
    fn prev_value(&self, field: &str) -> Option<Value> {
        let prev = self.unit?.data.get("prev")?;
        match field {
            "outcome" | "step" => prev.get(field)?.as_str().map(|s| Value::Str(s.to_string())),
            _ => None,
        }
    }

    fn queue_value(&self, field: &str) -> Option<Value> {
        let units = &self.world.units;
        match field {
            "ready" => Some(count(units.iter().filter(|u| waiting_at_kind(self.cfg, u, RoleKind::Work)).count())),
            "review" => Some(count(units.iter().filter(|u| waiting_at_kind(self.cfg, u, RoleKind::Review)).count())),
            "running" => Some(count(self.world.running.len())),
            _ => None,
        }
    }

    fn unit_value(&self, field: &str) -> Option<Value> {
        unit_fact(self.cfg, self.unit?, field)
    }
}

/// One `unit.*` fact of a unit. Needs no world, so the ranking's Terra term can read it (D-81).
/// `data.<key>` facts read the unit's data object by name.
pub fn unit_fact(cfg: &ConfigSet, u: &Unit, field: &str) -> Option<Value> {
    Some(match field {
            "id" => Value::Str(u.id.clone()),
            "kind" => Value::Str(u.kind.as_str().to_string()),
            "tier" => Value::Str(u.tier.clone().unwrap_or_default()),
            "status" => Value::Str(u.status.as_str().to_string()),
            "step" => Value::Str(position(cfg, u).0),
            "state" => Value::Str(position(cfg, u).1.as_str().to_string()),
            "urgent" => Value::Bool(u.urgent),
            "ci" => Value::Bool(u.ci),
            "pct" => Value::Num(u.pct.unwrap_or(DEFAULT_PCT)),
            "priority" => Value::Num(u.priority as f64),
            key => match u.data.get(key)? {
                Json::Bool(b) => Value::Bool(*b),
                Json::Number(n) => Value::Num(n.as_f64()?),
                Json::String(s) => Value::Str(s.clone()),
                _ => return None,
            },
        })
}

fn count(n: usize) -> Value {
    Value::Num(f64::from(u32::try_from(n).unwrap_or(u32::MAX)))
}

/// Whether a named policy is in force at the world's time: enabled, not expired (its `expires`
/// date is today or later, local time), and its `when` evaluates true. An unparsable `when` or
/// `expires` is not in force. Nesting deeper than [`MAX_DEPTH`] is not in force.
pub fn policy_active(cfg: &ConfigSet, world: &World, name: &str, depth: u8) -> bool {
    if depth >= MAX_DEPTH {
        return false;
    }
    let Some(policy) = cfg.policy_named(name) else {
        return false;
    };
    if !policy.enabled {
        return false;
    }
    if let Some(expires) = &policy.expires {
        let Ok(date) = NaiveDate::parse_from_str(expires, "%Y-%m-%d") else {
            return false;
        };
        if date < world.now.with_timezone(&Local).date_naive() {
            return false;
        }
    }
    let ctx = EvalCtx { cfg, world, lane: None, unit: None, depth: depth + 1, facts: None };
    match Expr::parse(&policy.when) {
        Ok(expr) => expr.eval_bool(&ctx),
        Err(_) => false,
    }
}

/// The facts about a lane that a policy scope is matched against. A lane's providers are those
/// of the models it runs.
pub fn lane_view<'a>(cfg: &ConfigSet, lane: &'a Lane) -> LaneView<'a> {
    let providers: Vec<String> = cfg
        .lane_models(lane)
        .into_iter()
        .filter_map(|(_, model, _)| cfg.model_provider(&model).map(|p| p.name.clone()))
        .collect();
    LaneView {
        name: lane.name.as_str(),
        // Single-queue mode (D-88) matches every lane as `any`: a `kinds` scope then holds units
        // (`queue::unit_hold`), not lanes.
        kind: crate::queue::effective_kind(cfg, lane),
        role: lane_role(cfg, lane),
        tiers: &lane.tiers,
        providers,
        flags: &lane.flags,
        account: lane.account.as_deref(),
    }
}
