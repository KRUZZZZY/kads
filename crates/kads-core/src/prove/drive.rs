//! D-93: the flow drives the supervisor.
//!
//! A `flows.toml` process can be *bound* to a real kind of thing (`bind = "unit" | "train" |
//! "sweep"`), its states to real positions (`map`), its counters to real counters (`counters`) and
//! the shared `[[var]]`s to real quantities (`bind`). A rule can be bound to one of the supervisor's
//! own actions (`action`). This module is pure: it turns a [`Snapshot`] of the real store into
//! flow states (the abstraction, [`Drive::abstract_snapshot`]) and answers two questions over it:
//! may this action be taken ([`Drive::action`]) and where does this outcome go ([`Drive::route`]).
//! Building the snapshot from the store, and acting on the answers, is the supervisor's job.
//!
//! The model's `count` and its counter ranges are the bounds of the proof, a small-scope proof; the
//! answers here count over the REAL units, whatever their number.

use super::{FlowsFile, Model};
use crate::expr::{Expr, Value};
use std::collections::{BTreeMap, BTreeSet};

/// `[flow] drive`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
    /// The flow is a checked description only.
    #[default]
    Off,
    /// The engine decides; the flow's answer is computed alongside and a disagreement is recorded.
    Shadow,
    /// The flow decides (an evaluation fault falls back to the engine and turns health red).
    On,
}

impl Mode {
    pub fn parse(text: &str) -> Result<Mode, String> {
        match text.trim() {
            "" | "off" => Ok(Mode::Off),
            "shadow" => Ok(Mode::Shadow),
            "on" => Ok(Mode::On),
            other => Err(format!("[flow] drive = \"{other}\": expected \"off\", \"shadow\" or \"on\"")),
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Off => "off",
            Mode::Shadow => "shadow",
            Mode::On => "on",
        }
    }
}

/// The kind of real thing a process stands for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Unit,
    Train,
    Sweep,
}

impl Kind {
    pub fn parse(text: &str) -> Option<Kind> {
        match text {
            "unit" => Some(Kind::Unit),
            "train" => Some(Kind::Train),
            "sweep" => Some(Kind::Sweep),
            _ => None,
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Unit => "unit",
            Kind::Train => "train",
            Kind::Sweep => "sweep",
        }
    }
}

/// The supervisor actions a rule can gate. `dispatch:<step>` gates only the starts at that step and
/// is looked up before the plain `dispatch`.
pub const ACTIONS: &[&str] = &["dispatch", "review-start", "train-start", "train-promote", "sweep-start"];

/// Real quantities a `[[var]]` can be bound to (`running.<role>` is any role name).
pub const VAR_BINDINGS: &[&str] = &["running.work", "running.reviews", "running.all", "running.<role>", "cap.work", "cap.reviews", "trains.building", "sweeps.running"];

pub fn valid_action(a: &str) -> bool {
    ACTIONS.contains(&a) || a.strip_prefix("dispatch:").is_some_and(|s| !s.is_empty())
}

/// The position a route value (`fix`, `complete`, `hold:escalated`) leads to, as far as it can be
/// known without the store: a step is entered waiting.
pub fn route_position(value: &str) -> String {
    match value.trim() {
        v @ ("complete" | "drop" | "fail") => v.to_string(),
        "hold" => "hold:held".to_string(),
        v if v.starts_with("hold:") => v.replace("hold: ", "hold:"),
        step => format!("{step}:waiting"),
    }
}

fn valid_var_binding(b: &str) -> bool {
    matches!(b, "running.all" | "cap.work" | "cap.reviews" | "trains.building" | "sweeps.running") || b.strip_prefix("running.").is_some_and(|r| !r.is_empty())
}

fn valid_unit_counter(c: &str) -> bool {
    matches!(c, "round" | "escalation") || c.strip_prefix("rounds:").is_some_and(|s| !s.is_empty()) || c.strip_prefix("data:").is_some_and(|s| !s.is_empty())
}

/// One bound process.
#[derive(Debug, Clone)]
pub struct ProcBind {
    pub process: String,
    pub kind: Kind,
    /// Expression over `unit.*` selecting the real units that are instances (empty: every unit).
    pub filter: String,
    /// Flow state -> the real positions it stands for, in `states` order (the first match wins).
    pub states: Vec<(String, Vec<String>)>,
    /// Flow counter -> real counter.
    pub counters: BTreeMap<String, String>,
}

/// One rule as the driver reads it.
#[derive(Debug, Clone)]
pub struct RuleBind {
    pub name: String,
    pub process: Option<String>,
    pub action: Option<String>,
    pub on: Option<String>,
    pub from: Vec<String>,
    pub when_src: String,
    pub when: Expr,
    pub to: Option<String>,
}

/// A compiled, validated driver.
#[derive(Debug, Clone)]
pub struct Drive {
    pub mode: Mode,
    pub model: Model,
    pub procs: Vec<ProcBind>,
    /// Flow `[[var]]` -> real quantity.
    pub vars: BTreeMap<String, String>,
    pub rules: Vec<RuleBind>,
}

/// One real thing: a unit, the train or a sweep.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RealItem {
    pub id: String,
    /// `<step>:<state>` for a unit at a step, `hold:<reason>`, `complete`, `drop`, `fail`; for the
    /// train `idle` or `building`; for a sweep `none`, `running`, `complete` or `failed`.
    pub position: String,
    pub counters: BTreeMap<String, i64>,
}

/// The real store, reduced to what the flow reads. `items[process]` holds the real things already
/// selected for that process (the filter is applied by whoever builds the snapshot, see
/// [`Drive::proc_bind`]).
#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    pub items: BTreeMap<String, Vec<RealItem>>,
    pub vars: BTreeMap<String, i64>,
}

/// One real thing as the flow sees it.
#[derive(Debug, Clone, PartialEq)]
pub struct AbsItem {
    pub id: String,
    pub state: String,
    pub counters: BTreeMap<String, i64>,
}

/// The abstraction of a snapshot.
#[derive(Debug, Clone, Default)]
pub struct Abs {
    pub procs: BTreeMap<String, Vec<AbsItem>>,
    pub vars: BTreeMap<String, i64>,
    /// Findings: a real state that maps to no flow state, or a counter outside the proof's bounds.
    pub unmapped: Vec<String>,
}

impl Abs {
    pub fn state_of(&self, process: &str, id: &str) -> Option<&str> {
        self.procs.get(process)?.iter().find(|i| i.id == id).map(|i| i.state.as_str())
    }
}

/// Whether an action may be taken, and which rule said so.
#[derive(Debug, Clone, PartialEq)]
pub struct Verdict {
    pub allowed: bool,
    /// The rule that allowed it, or (refused) the rule whose condition is false.
    pub rule: Option<String>,
    pub why: String,
}

/// What the flow answers to an outcome.
#[derive(Debug, Clone, PartialEq)]
pub enum RouteAnswer {
    /// Exactly one rule applies: its name and the flow state it leads to.
    One { rule: String, to: String },
    /// No rule answers this outcome here (incomplete).
    None(String),
    /// More than one applies with different results.
    Many(Vec<String>),
}

/// Glob match with `*` for any run of characters.
pub fn glob(pattern: &str, text: &str) -> bool {
    let parts: Vec<&str> = pattern.split('*').collect();
    if parts.len() == 1 {
        return pattern == text;
    }
    let mut rest = text;
    for (i, part) in parts.iter().enumerate() {
        if i == 0 {
            match rest.strip_prefix(part) {
                Some(r) => rest = r,
                None => return false,
            }
        } else if i == parts.len() - 1 {
            return rest.ends_with(part);
        } else {
            match rest.find(part) {
                Some(at) => rest = &rest[at + part.len()..],
                None => return false,
            }
        }
    }
    true
}

impl Drive {
    /// Compile the bindings of a flow file. Bindings are validated whenever `drive` is not `off`
    /// (a binding that does not resolve is a config error then); with `off` they are read but only
    /// their syntax is checked.
    pub fn compile(file: &FlowsFile, model: Model) -> Result<Drive, Vec<String>> {
        let mut errs = Vec::new();
        let mode = match Mode::parse(&file.flow.drive) {
            Ok(m) => m,
            Err(e) => {
                errs.push(e);
                Mode::Off
            }
        };
        let strict = mode != Mode::Off;
        let mut procs = Vec::new();
        for p in &file.process {
            let what = format!("process `{}`", p.name);
            let Some(bind) = &p.bind else {
                if !p.map.is_empty() || !p.counters.is_empty() || !p.filter.is_empty() {
                    errs.push(format!("{what}: `map`, `counters` and `filter` need `bind`"));
                }
                continue;
            };
            let Some(kind) = Kind::parse(bind) else {
                errs.push(format!("{what}: bind = \"{bind}\": expected \"unit\", \"train\" or \"sweep\""));
                continue;
            };
            if kind != Kind::Unit && !p.filter.is_empty() {
                errs.push(format!("{what}: `filter` is for bind = \"unit\" only"));
            }
            if kind != Kind::Unit && p.count.unwrap_or(1) != 1 {
                errs.push(format!("{what}: a {} has one instance; drop `count`", kind.as_str()));
            }
            if !p.filter.is_empty() {
                if let Err(e) = Expr::parse(&p.filter) {
                    errs.push(format!("{what}: filter: {e}"));
                }
            }
            let mut states = Vec::new();
            for s in &p.states {
                match p.map.get(s) {
                    Some(m) => {
                        let pats: Vec<String> = m.list().iter().map(|x| (*x).to_string()).collect();
                        // An empty list is allowed: a state only the model has (`none`, before a thing exists).
                        states.push((s.clone(), pats));
                    }
                    None => {
                        if strict {
                            errs.push(format!("{what}: state `{s}` is bound to nothing; add it to `map`"));
                        }
                        states.push((s.clone(), Vec::new()));
                    }
                }
            }
            for k in p.map.keys() {
                if !p.states.contains(k) {
                    errs.push(format!("{what}: `map` names `{k}`, which is not a state"));
                }
            }
            for (c, real) in &p.counters {
                if !p.vars.contains_key(c) {
                    errs.push(format!("{what}: `counters` names `{c}`, which is not one of its counters"));
                }
                if kind == Kind::Unit && !valid_unit_counter(real) {
                    errs.push(format!("{what}: counter `{c}` is bound to `{real}`; use round, escalation, rounds:<step> or data:<key>"));
                }
            }
            if strict {
                for c in p.vars.keys() {
                    if !p.counters.contains_key(c) {
                        errs.push(format!("{what}: counter `{c}` is bound to nothing; add it to `counters`"));
                    }
                }
            }
            procs.push(ProcBind { process: p.name.clone(), kind, filter: p.filter.clone(), states, counters: p.counters.clone() });
        }
        let mut vars = BTreeMap::new();
        for v in &file.var {
            match &v.bind {
                Some(b) => {
                    if !valid_var_binding(b) {
                        errs.push(format!("var `{}`: bind = \"{b}\"; known: {}", v.name, VAR_BINDINGS.join(", ")));
                    }
                    vars.insert(v.name.clone(), b.clone());
                }
                None if strict => errs.push(format!("var `{}` is bound to nothing; give it `bind` (one of {})", v.name, VAR_BINDINGS.join(", "))),
                None => {}
            }
        }
        let mut rules = Vec::new();
        for r in &file.rule {
            let what = format!("rule `{}`", r.name);
            if let Some(a) = &r.action {
                if !valid_action(a) {
                    errs.push(format!("{what}: action = \"{a}\"; known: {}, dispatch:<step>", ACTIONS.join(", ")));
                }
                if r.process.is_none() {
                    errs.push(format!("{what}: an `action` rule needs a `process`"));
                }
            }
            let when = Expr::parse(&r.when).unwrap_or_else(|_| Expr::Lit(Value::Bool(true)));
            let reads_state = r.action.is_some() || r.on.is_some();
            if strict && reads_state {
                for n in when.names() {
                    check_name(&n, &mut errs, &what, file, &procs, &vars);
                }
                if let Some(p) = &r.process {
                    if !procs.iter().any(|b| &b.process == p) {
                        errs.push(format!("{what}: its process `{p}` is not bound; add `bind`"));
                    }
                }
            }
            rules.push(RuleBind {
                name: r.name.clone(),
                process: r.process.clone(),
                action: r.action.clone(),
                on: r.on.clone(),
                from: r.from.as_ref().map(|f| f.list().iter().map(|s| (*s).to_string()).collect()).unwrap_or_default(),
                when_src: r.when.clone(),
                when,
                to: r.to.clone(),
            });
        }
        if !errs.is_empty() {
            return Err(errs);
        }
        Ok(Drive { mode, model, procs, vars, rules })
    }

    pub fn proc_bind(&self, process: &str) -> Option<&ProcBind> {
        self.procs.iter().find(|p| p.process == process)
    }

    /// Whether the flow binds anything at all.
    pub fn is_bound(&self) -> bool {
        !self.procs.is_empty() || !self.vars.is_empty()
    }

    /// The abstraction function: the real store -> flow states. One place, tested.
    pub fn abstract_snapshot(&self, snap: &Snapshot) -> Abs {
        let mut abs = Abs::default();
        for pb in &self.procs {
            let items = snap.items.get(&pb.process).map(Vec::as_slice).unwrap_or_default();
            let mut out = Vec::new();
            for it in items {
                let state = pb.states.iter().find(|(_, pats)| pats.iter().any(|p| glob(p, &it.position))).map(|(s, _)| s.clone());
                let Some(state) = state else {
                    abs.unmapped.push(format!("{} {} is at `{}`, which no state of process `{}` describes", pb.kind.as_str(), it.id, it.position, pb.process));
                    continue;
                };
                let mut counters = BTreeMap::new();
                for c in pb.counters.keys() {
                    let real = it.counters.get(pb.counters.get(c).map_or("", String::as_str)).copied().unwrap_or(0);
                    counters.insert(c.clone(), real);
                    if let Some(range) = self.counter_range(&pb.process, c) {
                        if real < range.0 || real > range.1 {
                            abs.unmapped.push(format!(
                                "{} {}: counter `{c}` is {real}, outside the proved range {}..{} of `{}`",
                                pb.kind.as_str(), it.id, range.0, range.1, pb.process
                            ));
                        }
                    }
                }
                out.push(AbsItem { id: it.id.clone(), state, counters });
            }
            abs.procs.insert(pb.process.clone(), out);
        }
        for (var, real) in &self.vars {
            if let Some(v) = snap.vars.get(real) {
                abs.vars.insert(var.clone(), *v);
            }
        }
        abs
    }

    fn counter_range(&self, process: &str, counter: &str) -> Option<(i64, i64)> {
        let p = self.model.procs.iter().find(|p| p.name == process)?;
        let off = *p.vars.get(counter)?;
        match &self.model.slots.get(p.base + off)?.dom {
            super::Dom::Range(lo, hi) => Some((*lo, *hi)),
            super::Dom::Enum(_) => None,
        }
    }

    fn eval(&self, e: &Expr, abs: &Abs, subject: Option<(&str, &AbsItem)>) -> Result<bool, String> {
        for n in e.names() {
            self.resolve(&n, abs, subject)?;
        }
        let ctx = |name: &str| self.resolve(name, abs, subject).ok().flatten();
        Ok(e.eval_bool(&ctx))
    }

    /// The value of a name over the real store. `Err` means it cannot be computed (a fault);
    /// `Ok(None)` means it is legitimately absent (no train item, say), which reads as false.
    fn resolve(&self, name: &str, abs: &Abs, subject: Option<(&str, &AbsItem)>) -> Result<Option<Value>, String> {
        let num = |n: usize| Value::Num(n as f64);
        if let Some(rest) = name.strip_prefix("count.") {
            let (p, s) = rest.split_once('.').ok_or_else(|| format!("`{name}` is not count.<process>.<state>"))?;
            let items = abs.procs.get(p).ok_or_else(|| format!("`{name}`: process `{p}` is not bound, so its count cannot be read from the store"))?;
            return Ok(Some(num(items.iter().filter(|i| i.state == s).count())));
        }
        if let Some(field) = name.strip_prefix("self.") {
            let (_, item) = subject.ok_or_else(|| format!("`{name}` read with nothing to read it for"))?;
            return Ok(if field == "state" { Some(Value::Str(item.state.clone())) } else { item.counters.get(field).map(|v| Value::Num(*v as f64)) });
        }
        if self.vars.contains_key(name) {
            return match abs.vars.get(name) {
                Some(v) => Ok(Some(Value::Num(*v as f64))),
                None => Err(format!("variable `{name}` is bound to `{}`, which the store did not supply", self.vars[name])),
            };
        }
        let (p, field) = name.split_once('.').ok_or_else(|| format!("unknown name `{name}`"))?;
        let items = abs.procs.get(p).ok_or_else(|| format!("`{name}`: process `{p}` is not bound"))?;
        Ok(items.first().and_then(|i| if field == "state" { Some(Value::Str(i.state.clone())) } else { i.counters.get(field).map(|v| Value::Num(*v as f64)) }))
    }

    /// The flow state a real position stands for in a process (the first match), if any.
    pub fn classify(&self, process: &str, position: &str) -> Option<String> {
        let pb = self.proc_bind(process)?;
        pb.states.iter().find(|(_, pats)| pats.iter().any(|p| glob(p, position))).map(|(s, _)| s.clone())
    }

    /// The route value (`fix`, `complete`, `hold:escalated`, ...) a flow state stands for, when its
    /// map names one: a `<step>:waiting` or `<step>:pending` pattern, a terminal, or a `hold:<reason>`
    /// with no wildcard. `None` for a state that is not a place a unit can be sent to.
    pub fn target_of(&self, process: &str, state: &str) -> Option<String> {
        let pb = self.proc_bind(process)?;
        let (_, pats) = pb.states.iter().find(|(s, _)| s == state)?;
        for p in pats {
            match p.as_str() {
                "complete" | "drop" | "fail" => return Some(p.clone()),
                _ => {}
            }
            if p.contains('*') {
                continue;
            }
            if let Some(r) = p.strip_prefix("hold:") {
                return Some(format!("hold:{r}"));
            }
            if let Some(step) = p.strip_suffix(":waiting").or_else(|| p.strip_suffix(":pending")) {
                return Some(step.to_string());
            }
        }
        None
    }

    /// The unit process (and flow state) a real unit is an instance of in this abstraction.
    pub fn process_of<'a>(&'a self, abs: &'a Abs, id: &str) -> Option<(&'a str, &'a AbsItem)> {
        for pb in self.procs.iter().filter(|p| p.kind == Kind::Unit) {
            if let Some(i) = abs.procs.get(&pb.process).and_then(|v| v.iter().find(|i| i.id == id)) {
                return Some((pb.process.as_str(), i));
            }
        }
        None
    }

    /// Whether some rule is bound to `action`.
    pub fn has_action(&self, action: &str) -> bool {
        self.rules.iter().any(|r| r.action.as_deref() == Some(action))
    }

    /// May `action` be taken for `subject` (a unit id; ignored for the train and the sweep)? A rule
    /// allows it when the subject's flow state is in `from` and `when` holds over the real store.
    /// With no rule bound to the action the answer is "allowed, ungated". `Err` is a fault.
    pub fn action(&self, abs: &Abs, action: &str, subject: Option<&str>) -> Result<Verdict, String> {
        let mut rules: Vec<&RuleBind> = self.rules.iter().filter(|r| r.action.as_deref() == Some(action)).collect();
        if rules.is_empty() {
            if let Some(_step) = action.strip_prefix("dispatch:") {
                rules = self.rules.iter().filter(|r| r.action.as_deref() == Some("dispatch")).collect();
            }
        }
        if rules.is_empty() {
            return Ok(Verdict { allowed: true, rule: None, why: format!("no flow rule gates `{action}`") });
        }
        let mut first_reason: Option<(String, String)> = None;
        for r in rules {
            let p = r.process.as_deref().unwrap_or_default();
            let item = match abs.procs.get(p) {
                Some(items) => match subject {
                    Some(id) if self.proc_bind(p).is_some_and(|b| b.kind == Kind::Unit) => items.iter().find(|i| i.id == id),
                    _ => items.first(),
                },
                None => return Err(format!("rule `{}`: process `{p}` is not bound", r.name)),
            };
            let Some(item) = item else {
                first_reason.get_or_insert((r.name.clone(), format!("{} is not an instance of `{p}` (filter or unmapped state)", subject.unwrap_or(p))));
                continue;
            };
            if !r.from.is_empty() && !r.from.contains(&item.state) {
                first_reason.get_or_insert((r.name.clone(), format!("{} is in state `{}`, rule needs one of [{}]", item.id, item.state, r.from.join(", "))));
                continue;
            }
            if !self.eval(&r.when, abs, Some((p, item)))? {
                first_reason = Some((r.name.clone(), format!("`{}` is false", r.when_src.split_whitespace().collect::<Vec<_>>().join(" "))));
                // a rule whose `from` matched is the better explanation; keep looking only for an allowing one
                continue;
            }
            return Ok(Verdict { allowed: true, rule: Some(r.name.clone()), why: format!("rule `{}` allows `{action}`", r.name) });
        }
        let (rule, why) = first_reason.unwrap_or_default();
        Ok(Verdict { allowed: false, rule: Some(rule.clone()), why: format!("flow rule `{rule}`: {why}") })
    }

    /// Where does `outcome` reported by `unit` go? Over the abstraction of the live store.
    pub fn route(&self, abs: &Abs, process: &str, unit: &str, outcome: &str) -> Result<RouteAnswer, String> {
        let item = abs
            .procs
            .get(process)
            .and_then(|v| v.iter().find(|i| i.id == unit))
            .ok_or_else(|| format!("unit {unit} is not an instance of `{process}`"))?;
        let mut hits: Vec<(&RuleBind, String)> = Vec::new();
        for r in self.rules.iter().filter(|r| r.on.as_deref() == Some(outcome) && r.process.as_deref() == Some(process)) {
            if !r.from.is_empty() && !r.from.contains(&item.state) {
                continue;
            }
            if self.eval(&r.when, abs, Some((process, item)))? {
                hits.push((r, r.to.clone().unwrap_or_else(|| item.state.clone())));
            }
        }
        Ok(match hits.len() {
            0 => RouteAnswer::None(format!("no rule answers `{outcome}` in state `{}`", item.state)),
            1 => RouteAnswer::One { rule: hits[0].0.name.clone(), to: hits[0].1.clone() },
            _ if hits.iter().all(|h| h.1 == hits[0].1) => RouteAnswer::One { rule: hits[0].0.name.clone(), to: hits[0].1.clone() },
            _ => RouteAnswer::Many(hits.iter().map(|h| h.0.name.clone()).collect()),
        })
    }

    /// With drive on, `pipeline.toml` keeps which role runs at which step, but its `next` routes must
    /// agree with the flow: for each `(step, outcome, route)`, some rule answering `outcome` from a
    /// state standing for `<step>:running` must lead to the flow state the route reaches. Returns one
    /// message per disagreement, naming both files.
    pub fn agreement(&self, routes: &[(String, String, String)]) -> Vec<String> {
        let mut out = Vec::new();
        for (step, outcome, route) in routes {
            let running = format!("{step}:running");
            for pb in self.procs.iter().filter(|p| p.kind == Kind::Unit) {
                let from: Vec<&str> = pb.states.iter().filter(|(_, pats)| pats.iter().any(|p| p == &running)).map(|(s, _)| s.as_str()).collect();
                if from.is_empty() {
                    continue;
                }
                let want = self.classify(&pb.process, &route_position(route));
                let answers: Vec<&RuleBind> = self
                    .rules
                    .iter()
                    .filter(|r| r.process.as_deref() == Some(pb.process.as_str()) && r.on.as_deref() == Some(outcome.as_str()) && r.from.iter().any(|f| from.contains(&f.as_str())))
                    .collect();
                if answers.is_empty() {
                    continue; // completeness reports a missing answer
                }
                if !answers.iter().any(|r| r.to.as_deref().is_some_and(|t| Some(t) == want.as_deref())) {
                    let leads: Vec<String> = answers.iter().map(|r| format!("`{}` -> {}", r.name, r.to.as_deref().unwrap_or("(stays)"))).collect();
                    out.push(format!(
                        "pipeline.toml: step `{step}` routes outcome `{outcome}` to `{route}` ({}), but flows.toml: {} (drive is on, so they must agree: change `next` or drop it)",
                        want.map_or("no flow state".to_string(), |w| format!("flow state `{w}`")),
                        leads.join(", ")
                    ));
                }
            }
        }
        out
    }

    /// For the completeness check: every unit process state that stands for `<step>:running`, with
    /// the outcomes the role of that step can report there.
    pub fn expectations(&self, outcomes_of_step: &dyn Fn(&str) -> Option<Vec<String>>) -> Vec<super::Expect> {
        let mut out = Vec::new();
        for pb in self.procs.iter().filter(|p| p.kind == Kind::Unit) {
            let Some(pi) = self.model.procs.iter().position(|p| p.name == pb.process) else { continue };
            for (si, (_, pats)) in pb.states.iter().enumerate() {
                let steps: BTreeSet<&str> = pats.iter().filter_map(|p| p.strip_suffix(":running")).filter(|s| !s.contains('*')).collect();
                let mut outcomes = BTreeSet::new();
                for s in steps {
                    outcomes.extend(outcomes_of_step(s).unwrap_or_default());
                }
                if !outcomes.is_empty() {
                    out.push(super::Expect { proc: pi, state: si as i16, outcomes: outcomes.into_iter().collect() });
                }
            }
        }
        out
    }
}

fn check_name(n: &str, errs: &mut Vec<String>, what: &str, file: &FlowsFile, procs: &[ProcBind], vars: &BTreeMap<String, String>) {
    if let Some(rest) = n.strip_prefix("count.") {
        let p = rest.split('.').next().unwrap_or("");
        if !procs.iter().any(|b| b.process == p) {
            errs.push(format!("{what}: `{n}` reads process `{p}`, which is not bound, so the store cannot supply it"));
        }
        return;
    }
    if n.starts_with("self.") || vars.contains_key(n) {
        return;
    }
    if file.var.iter().any(|v| v.name == n) {
        errs.push(format!("{what}: variable `{n}` is not bound to a real quantity"));
        return;
    }
    let mut it = n.split('.');
    let (p, second) = (it.next().unwrap_or(""), it.next().unwrap_or(""));
    if second.chars().all(|c| c.is_ascii_digit()) && !second.is_empty() {
        errs.push(format!("{what}: `{n}` names one numbered instance; with drive on, read `count.{p}.<state>` or `self.<counter>`"));
    } else if !procs.iter().any(|b| b.process == p) {
        errs.push(format!("{what}: `{n}` reads process `{p}`, which is not bound"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) const FLOW: &str = r#"
[flow]
name = "t"
drive = "shadow"

[[var]]
name = "fixing"
range = [0, 2]
bind = "running.fix"

[[process]]
name = "unit"
count = 2
bind = "unit"
filter = 'unit.kind == "bug"'
states = ["waiting", "fixing", "review", "held", "done"]
rest = ["held", "done"]
vars = { rounds = [0, 2] }
map = { waiting = "fix:waiting", fixing = "fix:running", review = "review:*", held = "hold:*", done = "complete" }
counters = { rounds = "rounds:fix" }

[[rule]]
name = "start"
action = "dispatch"
process = "unit"
from = "waiting"
to = "fixing"
when = "fixing < 2 and count.unit.review == 0"
set = { fixing = "+1" }

[[rule]]
name = "fix passes"
process = "unit"
on = "pass"
from = "fixing"
to = "review"
set = { fixing = "-1" }

[[rule]]
name = "fix fails, retry"
process = "unit"
on = "fail"
from = "fixing"
to = "waiting"
when = "self.rounds < 2"
set = { fixing = "-1", "self.rounds" = "+1" }

[[rule]]
name = "fix fails, give up"
process = "unit"
on = "fail"
from = "fixing"
to = "held"
when = "self.rounds >= 2"
set = { fixing = "-1" }
"#;

    pub(crate) fn drive(extra: &str) -> Result<Drive, Vec<String>> {
        let text = format!("{FLOW}{extra}");
        let file: FlowsFile = toml::from_str(&text).map_err(|e| vec![e.to_string()])?;
        let model = Model::compile(&file)?;
        Drive::compile(&file, model)
    }

    fn item(id: &str, pos: &str, rounds: i64) -> RealItem {
        RealItem { id: id.into(), position: pos.into(), counters: BTreeMap::from([("rounds:fix".to_string(), rounds)]) }
    }

    fn snap(items: Vec<RealItem>, fixing: i64) -> Snapshot {
        Snapshot { items: BTreeMap::from([("unit".to_string(), items)]), vars: BTreeMap::from([("running.fix".to_string(), fixing)]) }
    }

    #[test]
    fn globs() {
        assert!(glob("review:*", "review:running"));
        assert!(glob("hold:*", "hold:max-rounds:fix"));
        assert!(!glob("fix:running", "fix:waiting"));
        assert!(glob("*:held", "fix:held"));
    }

    #[test]
    fn bindings_compile_and_unbound_things_are_refused_when_driving() {
        let d = drive("").unwrap();
        assert_eq!(d.mode, Mode::Shadow);
        assert_eq!(d.proc_bind("unit").unwrap().kind, Kind::Unit);
        let bad = FLOW.replace("counters = { rounds = \"rounds:fix\" }", "").replace("bind = \"running.fix\"", "");
        let file: FlowsFile = toml::from_str(&bad).unwrap();
        let errs = Drive::compile(&file, Model::compile(&file).unwrap()).unwrap_err();
        assert!(errs.iter().any(|e| e.contains("counter `rounds` is bound to nothing")), "{errs:?}");
        assert!(errs.iter().any(|e| e.contains("var `fixing` is bound to nothing")), "{errs:?}");
        let bad = FLOW.replace("map = { waiting", "map = { bogus = \"x\", waiting");
        let file: FlowsFile = toml::from_str(&bad).unwrap();
        let errs = Drive::compile(&file, Model::compile(&file).unwrap()).unwrap_err();
        assert!(errs.iter().any(|e| e.contains("`bogus`, which is not a state")), "{errs:?}");
    }

    #[test]
    fn a_guard_may_not_read_a_numbered_instance_or_an_unbound_process() {
        let bad = FLOW.replace("fixing < 2 and count.unit.review == 0", "unit.1.state == 'waiting'");
        let file: FlowsFile = toml::from_str(&bad).unwrap();
        let errs = Drive::compile(&file, Model::compile(&file).unwrap()).unwrap_err();
        assert!(errs.iter().any(|e| e.contains("names one numbered instance")), "{errs:?}");
    }

    #[test]
    fn the_abstraction_maps_positions_and_reports_what_it_cannot() {
        let d = drive("").unwrap();
        let abs = d.abstract_snapshot(&snap(
            vec![item("a", "fix:waiting", 1), item("b", "review:running", 1), item("c", "hold:escalated", 2), item("d", "integrate:waiting", 1), item("e", "fix:running", 5)],
            0,
        ));
        assert_eq!(abs.state_of("unit", "a"), Some("waiting"));
        assert_eq!(abs.state_of("unit", "b"), Some("review"));
        assert_eq!(abs.state_of("unit", "c"), Some("held"));
        assert_eq!(abs.state_of("unit", "d"), None);
        assert!(abs.unmapped.iter().any(|m| m.contains("unit d is at `integrate:waiting`")), "{:?}", abs.unmapped);
        assert!(abs.unmapped.iter().any(|m| m.contains("counter `rounds` is 5")), "{:?}", abs.unmapped);
        assert_eq!(abs.vars["fixing"], 0);
    }

    #[test]
    fn a_bound_action_is_allowed_or_refused_with_the_false_condition() {
        let d = drive("").unwrap();
        let abs = d.abstract_snapshot(&snap(vec![item("a", "fix:waiting", 1), item("b", "fix:running", 1), item("c", "fix:running", 1)], 2));
        let v = d.action(&abs, "dispatch", Some("a")).unwrap();
        assert!(!v.allowed);
        assert_eq!(v.rule.as_deref(), Some("start"));
        assert!(v.why.contains("fixing < 2"), "{}", v.why);
        let abs = d.abstract_snapshot(&snap(vec![item("a", "fix:waiting", 1)], 1));
        assert!(d.action(&abs, "dispatch", Some("a")).unwrap().allowed);
        // a unit that is not waiting is not allowed to be dispatched
        let abs = d.abstract_snapshot(&snap(vec![item("a", "review:waiting", 1)], 0));
        let v = d.action(&abs, "dispatch", Some("a")).unwrap();
        assert!(!v.allowed && v.why.contains("is in state `review`"), "{}", v.why);
        // an action no rule gates is allowed and says so
        assert!(d.action(&abs, "train-start", None).unwrap().rule.is_none());
    }

    #[test]
    fn an_outcome_routes_by_the_rule_whose_when_holds() {
        let d = drive("").unwrap();
        let abs = d.abstract_snapshot(&snap(vec![item("a", "fix:running", 1), item("b", "fix:running", 2)], 2));
        assert_eq!(d.route(&abs, "unit", "a", "fail").unwrap(), RouteAnswer::One { rule: "fix fails, retry".into(), to: "waiting".into() });
        assert_eq!(d.route(&abs, "unit", "b", "fail").unwrap(), RouteAnswer::One { rule: "fix fails, give up".into(), to: "held".into() });
        assert!(matches!(d.route(&abs, "unit", "a", "escalate").unwrap(), RouteAnswer::None(_)));
    }

    #[test]
    fn a_name_the_store_cannot_supply_is_a_fault_not_a_guess() {
        let d = drive("").unwrap();
        let mut s = snap(vec![item("a", "fix:waiting", 1)], 0);
        s.vars.clear();
        let abs = d.abstract_snapshot(&s);
        let err = d.action(&abs, "dispatch", Some("a")).unwrap_err();
        assert!(err.contains("running.fix"), "{err}");
    }

    #[test]
    fn completeness_finds_an_outcome_with_no_answer_and_one_with_two() {
        let d = drive("").unwrap();
        let outcomes = |step: &str| (step == "fix").then(|| vec!["pass".to_string(), "fail".to_string(), "escalate".to_string()]);
        let report = super::super::check(&d.model.clone().with_expect(d.expectations(&outcomes)));
        let f: Vec<_> = report.findings.iter().filter(|f| f.check == "completeness").collect();
        assert!(f.iter().any(|f| f.message.contains("no rule answers outcome `escalate`")), "{f:?}");
        assert!(!f.iter().any(|f| f.message.contains("`pass`") || f.message.contains("`fail`")), "{f:?}");
    }

    #[test]
    fn a_pipeline_route_must_agree_with_the_flow_when_driving() {
        let d = drive("").unwrap();
        let ok = vec![("fix".to_string(), "fail".to_string(), "fix".to_string()), ("fix".to_string(), "pass".to_string(), "review".to_string())];
        assert!(d.agreement(&ok).is_empty());
        let bad = vec![("fix".to_string(), "fail".to_string(), "complete".to_string())];
        let msgs = d.agreement(&bad);
        assert_eq!(msgs.len(), 1, "{msgs:?}");
        assert!(msgs[0].contains("pipeline.toml") && msgs[0].contains("flows.toml") && msgs[0].contains("fix fails, retry"), "{}", msgs[0]);
    }
}
