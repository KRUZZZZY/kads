//! prove: the flow language and its exhaustive checker (D-86).
//!
//! A flow file (`flows.toml`) describes the automation as parallel processes. Each `[[process]]` is a
//! kind of thing (a unit, a lane, a train, a sweep) with a list of states, a count of instances that
//! run side by side, and bounded counters. Each `[[rule]]` moves one instance from one state to
//! another when its `when` condition holds. Each `[[law]]` states something that must be true of every
//! run. The checker visits every state the rules can reach and either proves each law or prints the
//! shortest run that breaks it.
//!
//! Everything is finite (every variable has a declared range), so the proof is a complete search and
//! not a sample: a law the checker passes cannot be broken by any order of events the rules allow.
//!
//! ```toml
//! [flow]
//! name = "example"
//!
//! [[process]]
//! name = "bug"
//! count = 2                      # two bugs explored in parallel
//! states = ["queued", "fixing", "accepted", "held"]
//! rest = ["accepted", "held"]    # states a bug may stay in for ever
//! vars = { rounds = [0, 2] }     # a counter from 0 to 2
//!
//! [[rule]]
//! name = "start"
//! process = "bug"
//! from = "queued"
//! to = "fixing"
//! when = "count.bug.fixing < 1"  # one fix at a time
//!
//! [[law]]
//! name = "one fix at a time"
//! never = "count.bug.fixing > 1"
//! ```
//!
//! Names a condition may read: a `[[var]]` by its name; `self.state` and `self.<counter>` for the
//! instance the rule moves; `<process>.state` and `<process>.<counter>` when the process has one
//! instance; `<process>.<n>.state` for instance n of several; `count.<process>.<state>` for how many
//! instances are in a state.
//!
//! What is always checked, with no law written:
//! - **deadlock**: no reachable state is stuck with something not at rest;
//! - **contradiction**: two rules answering the same event (`on`) never both apply with different results;
//! - **settle**: from every reachable state, a state where everything is at rest can still be reached;
//! - **dead rule / dead state**: every rule can fire and every state can be reached;
//! - **overflow**: no rule pushes a counter out of its range.

mod check;
mod derive;
pub mod drive;

pub use check::{check, Finding, Report, Step};
pub use derive::derive;

use crate::expr::{CmpOp, Expr, Value};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Default cap on visited states.
pub const DEFAULT_MAX_STATES: usize = 400_000;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct FlowsFile {
    pub flow: FlowHead,
    pub var: Vec<VarCfg>,
    pub process: Vec<ProcessCfg>,
    pub rule: Vec<RuleCfg>,
    pub law: Vec<LawCfg>,
}

impl FlowsFile {
    pub fn is_empty(&self) -> bool {
        self.process.is_empty() && self.rule.is_empty() && self.var.is_empty() && self.law.is_empty()
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct FlowHead {
    pub name: String,
    /// Stop with an error after this many states (0 means [`DEFAULT_MAX_STATES`]).
    pub max_states: usize,
    /// D-93: `off` (the default), `shadow` or `on`. With `shadow` the supervisor compares every
    /// decision it makes with the flow's answer; with `on` the flow decides (see [`drive`]).
    pub drive: String,
    pub note: String,
}

/// A shared variable. Give `values` (named values) or `range` (whole numbers, both ends included).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct VarCfg {
    pub name: String,
    pub values: Vec<String>,
    pub range: Option<[i64; 2]>,
    /// Starting value. Unset means the first of `values` or the low end of `range`.
    pub init: Option<toml::Value>,
    /// D-93: the real quantity this variable stands for (`sessions.work`, `cap.work`, ...). Required
    /// when the flow drives; see [`drive::VAR_BINDINGS`].
    pub bind: Option<String>,
    pub note: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct ProcessCfg {
    pub name: String,
    /// Instances explored side by side. Unset means 1.
    pub count: Option<usize>,
    pub states: Vec<String>,
    /// Starting state. Unset means the first of `states`.
    pub init: Option<String>,
    /// States an instance may stay in for ever. Required: a process with no resting state can never stop.
    pub rest: Vec<String>,
    /// Counters each instance carries: name -> [low, high]. They start at low.
    pub vars: BTreeMap<String, [i64; 2]>,
    /// D-93: the real kind of thing an instance stands for: `unit`, `train` or `sweep`.
    pub bind: Option<String>,
    /// D-93, `bind = "unit"` only: which real units are instances of this process (an expression
    /// over `unit.*`). Empty means every unit.
    pub filter: String,
    /// D-93: flow state -> the real states it stands for (patterns, see [`drive`]).
    pub map: BTreeMap<String, OneOrMany>,
    /// D-93: counter -> the real counter it stands for (`round`, `rounds:fix`, `port_attempts`, ...).
    pub counters: BTreeMap<String, String>,
    pub note: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(untagged)]
pub enum OneOrMany {
    One(String),
    Many(Vec<String>),
}

impl OneOrMany {
    pub fn list(&self) -> Vec<&str> {
        match self {
            OneOrMany::One(s) => vec![s.as_str()],
            OneOrMany::Many(v) => v.iter().map(String::as_str).collect(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct RuleCfg {
    pub name: String,
    /// The process whose instance this rule moves. Unset: a rule about shared variables only.
    pub process: Option<String>,
    /// State or states the instance must be in. Unset means any.
    pub from: Option<OneOrMany>,
    /// State the instance moves to. Unset means it stays.
    pub to: Option<String>,
    /// Condition, in the expression language of `when` fields elsewhere.
    pub when: String,
    /// The event this rule answers. Two rules of one process with the same `on` must never both
    /// apply to one instance with different results: that is a contradiction.
    pub on: Option<String>,
    /// Other changes: name -> value. A value is a number, a named value, "+1" / "-1" (add to a
    /// counter) or "=name" (copy another variable: both counters, or both with the same named values).
    /// Every effect reads the state before the rule; `move` applies first, then `to`, then `set`.
    pub set: BTreeMap<String, toml::Value>,
    /// Move every instance of a process in one state to another, e.g. a train merging all accepted units.
    #[serde(rename = "move")]
    pub moves: Vec<MoveCfg>,
    /// False for something that may never happen (a person stepping in, a new bug arriving). True
    /// (the default) means: if the rule stays possible, it does happen in the end.
    pub fair: Option<bool>,
    /// D-93: the supervisor action this rule gates (`dispatch`, `review-start`, `train-start`,
    /// `train-promote`, `sweep-start`). Before taking it the supervisor evaluates `from` and `when`
    /// against the live store.
    pub action: Option<String>,
    pub note: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct MoveCfg {
    pub process: String,
    pub from: String,
    pub to: String,
}

/// One law. Exactly one of `never`, `always_possible`, `leads_to`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct LawCfg {
    pub name: String,
    /// No reachable state satisfies this.
    pub never: Option<String>,
    /// From every reachable state, a state satisfying this can still be reached.
    pub always_possible: Option<String>,
    /// Whenever `when` holds, `then` is certain to follow, however the unfair rules behave.
    pub leads_to: Option<LeadsTo>,
    pub note: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct LeadsTo {
    pub when: String,
    pub then: String,
}

// ---- compiled model ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub(crate) enum Dom {
    Enum(Vec<String>),
    Range(i64, i64),
}

impl Dom {
    pub(crate) fn show(&self, v: i16) -> String {
        match self {
            Dom::Enum(names) => names.get(v as usize).cloned().unwrap_or_else(|| format!("?{v}")),
            Dom::Range(..) => v.to_string(),
        }
    }
    fn value(&self, v: i16) -> Value {
        match self {
            Dom::Enum(names) => Value::Str(names.get(v as usize).cloned().unwrap_or_default()),
            Dom::Range(..) => Value::Num(f64::from(v)),
        }
    }
    fn index_of(&self, name: &str) -> Option<i16> {
        match self {
            Dom::Enum(names) => names.iter().position(|n| n == name).map(|i| i as i16),
            Dom::Range(..) => None,
        }
    }
    /// Whether a raw value means the same in both: two ranges, or two lists of the same names.
    fn same_kind(&self, other: &Dom) -> bool {
        match (self, other) {
            (Dom::Range(..), Dom::Range(..)) => true,
            (Dom::Enum(a), Dom::Enum(b)) => a == b,
            _ => false,
        }
    }
    fn holds(&self, v: i64) -> bool {
        match self {
            Dom::Enum(names) => v >= 0 && (v as usize) < names.len(),
            Dom::Range(lo, hi) => v >= *lo && v <= *hi,
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Slot {
    pub name: String,
    pub dom: Dom,
}

#[derive(Debug, Clone)]
pub(crate) struct Proc {
    pub name: String,
    pub count: usize,
    /// Slot of instance 0's state; instance i starts at `base + i * width`.
    pub base: usize,
    pub width: usize,
    pub states: Vec<String>,
    pub rest: Vec<i16>,
    /// Counter name -> offset inside an instance (1..).
    pub vars: BTreeMap<String, usize>,
}

/// What a name in a condition reads.
#[derive(Debug, Clone)]
pub(crate) enum Ref {
    Slot(usize),
    /// Offset inside the moving instance.
    SelfOff(usize),
    /// How many instances of a process are in a state.
    Count(usize, i16),
}

#[derive(Debug, Clone)]
pub(crate) enum Val {
    Const(i16),
    Delta(i16),
    Copy(Ref),
}

#[derive(Debug, Clone)]
pub(crate) struct Rule {
    pub name: String,
    pub proc: Option<usize>,
    pub from: Vec<i16>,
    pub to: Option<i16>,
    pub when: Expr,
    pub on: Option<String>,
    pub set: Vec<(Ref, Val)>,
    pub moves: Vec<(usize, i16, i16)>,
    pub fair: bool,
}

#[derive(Debug, Clone)]
pub(crate) enum LawKind {
    Never(Expr),
    AlwaysPossible(Expr),
    LeadsTo(Expr, Expr),
}

#[derive(Debug, Clone)]
pub(crate) struct Law {
    pub name: String,
    pub kind: LawKind,
}

/// A flow file checked for sense and ready to explore.
#[derive(Debug, Clone)]
pub struct Model {
    pub name: String,
    pub max_states: usize,
    pub(crate) slots: Vec<Slot>,
    pub(crate) init: Vec<i16>,
    pub(crate) procs: Vec<Proc>,
    pub(crate) rules: Vec<Rule>,
    pub(crate) laws: Vec<Law>,
    pub(crate) names: BTreeMap<String, Ref>,
    /// D-93 completeness: states where a role reports outcomes, each of which must be answered.
    pub(crate) expect: Vec<Expect>,
}

/// A process state in which a role can report `outcomes`; exactly one rule must answer each one.
#[derive(Debug, Clone)]
pub struct Expect {
    pub proc: usize,
    pub state: i16,
    pub outcomes: Vec<String>,
}

impl Model {
    /// Add the completeness expectations (see [`drive::Drive::expectations`]).
    pub fn with_expect(mut self, expect: Vec<Expect>) -> Model {
        self.expect = expect;
        self
    }
}

fn int16(v: i64, what: &str) -> Result<i16, String> {
    i16::try_from(v).map_err(|_| format!("{what}: {v} is outside -32768..32767"))
}

fn range_dom(r: [i64; 2], what: &str) -> Result<Dom, String> {
    if r[0] > r[1] {
        return Err(format!("{what}: range [{}, {}] is empty", r[0], r[1]));
    }
    int16(r[0], what)?;
    int16(r[1], what)?;
    if r[1] - r[0] > 1000 {
        return Err(format!("{what}: range [{}, {}] is wider than 1000 values", r[0], r[1]));
    }
    Ok(Dom::Range(r[0], r[1]))
}

/// A literal from the file, as a slot value of `dom`.
fn literal(dom: &Dom, v: &toml::Value, what: &str) -> Result<i16, String> {
    match (dom, v) {
        (Dom::Enum(names), toml::Value::String(s)) => {
            dom.index_of(s).ok_or_else(|| format!("{what}: \"{s}\" is not one of {}", names.join(", ")))
        }
        (Dom::Range(lo, hi), toml::Value::Integer(n)) => {
            if dom.holds(*n) {
                int16(*n, what)
            } else {
                Err(format!("{what}: {n} is outside {lo}..{hi}"))
            }
        }
        (Dom::Enum(names), other) => Err(format!("{what}: {other} is not one of {}", names.join(", "))),
        (Dom::Range(lo, hi), other) => Err(format!("{what}: {other} is not a whole number in {lo}..{hi}")),
    }
}

impl Model {
    /// Compile a flow file. Every error names the rule, law or variable it is in.
    pub fn compile(file: &FlowsFile) -> Result<Model, Vec<String>> {
        let mut errs: Vec<String> = Vec::new();
        let mut slots: Vec<Slot> = Vec::new();
        let mut init: Vec<i16> = Vec::new();
        let mut names: BTreeMap<String, Ref> = BTreeMap::new();
        let mut procs: Vec<Proc> = Vec::new();

        for v in &file.var {
            let what = format!("var `{}`", v.name);
            if v.name.is_empty() || v.name.contains('.') || matches!(v.name.as_str(), "self" | "count") {
                errs.push(format!("{what}: a variable needs a name with no dot that is not `self` or `count`"));
                continue;
            }
            let dom = match (&v.range, v.values.is_empty()) {
                (Some(r), true) => match range_dom(*r, &what) {
                    Ok(d) => d,
                    Err(e) => {
                        errs.push(e);
                        continue;
                    }
                },
                (None, false) => Dom::Enum(v.values.clone()),
                _ => {
                    errs.push(format!("{what}: give either `values` or `range`"));
                    continue;
                }
            };
            let start = match &v.init {
                Some(lit) => match literal(&dom, lit, &format!("{what} init")) {
                    Ok(x) => x,
                    Err(e) => {
                        errs.push(e);
                        continue;
                    }
                },
                None => match &dom {
                    Dom::Enum(_) => 0,
                    Dom::Range(lo, _) => *lo as i16,
                },
            };
            if names.insert(v.name.clone(), Ref::Slot(slots.len())).is_some() {
                errs.push(format!("{what}: the name is used twice"));
            }
            slots.push(Slot { name: v.name.clone(), dom });
            init.push(start);
        }

        for p in &file.process {
            let what = format!("process `{}`", p.name);
            if p.name.is_empty() || p.name.contains('.') || matches!(p.name.as_str(), "self" | "count") {
                errs.push(format!("{what}: a process needs a name with no dot that is not `self` or `count`"));
                continue;
            }
            if names.contains_key(&p.name) || procs.iter().any(|q| q.name == p.name) {
                errs.push(format!("{what}: the name is used twice"));
                continue;
            }
            if p.states.is_empty() {
                errs.push(format!("{what}: `states` is empty"));
                continue;
            }
            let count = p.count.unwrap_or(1);
            if count == 0 || count > 8 {
                errs.push(format!("{what}: count {count} is not in 1..8"));
                continue;
            }
            let dom = Dom::Enum(p.states.clone());
            let start = match &p.init {
                Some(s) => match dom.index_of(s) {
                    Some(i) => i,
                    None => {
                        errs.push(format!("{what}: init \"{s}\" is not one of its states"));
                        continue;
                    }
                },
                None => 0,
            };
            let mut rest = Vec::new();
            for r in &p.rest {
                match dom.index_of(r) {
                    Some(i) => rest.push(i),
                    None => errs.push(format!("{what}: rest \"{r}\" is not one of its states")),
                }
            }
            if rest.is_empty() {
                errs.push(format!("{what}: `rest` is empty; name the states an instance may stay in for ever"));
            }
            let mut vars = BTreeMap::new();
            let mut var_doms = Vec::new();
            for (i, (vn, r)) in p.vars.iter().enumerate() {
                if vn == "state" {
                    errs.push(format!("{what}: a counter cannot be called `state`"));
                }
                match range_dom(*r, &format!("{what} counter `{vn}`")) {
                    Ok(d) => {
                        vars.insert(vn.clone(), i + 1);
                        var_doms.push((vn.clone(), d));
                    }
                    Err(e) => errs.push(e),
                }
            }
            let base = slots.len();
            let width = 1 + var_doms.len();
            let idx = procs.len();
            for i in 0..count {
                let tag = if count == 1 { p.name.clone() } else { format!("{}.{}", p.name, i + 1) };
                names.insert(format!("{tag}.state"), Ref::Slot(slots.len()));
                slots.push(Slot { name: tag.clone(), dom: dom.clone() });
                init.push(start);
                for (vn, d) in &var_doms {
                    names.insert(format!("{tag}.{vn}"), Ref::Slot(slots.len()));
                    slots.push(Slot { name: format!("{tag}.{vn}"), dom: d.clone() });
                    init.push(match d {
                        Dom::Range(lo, _) => *lo as i16,
                        Dom::Enum(_) => 0,
                    });
                }
            }
            for (si, s) in p.states.iter().enumerate() {
                names.insert(format!("count.{}.{s}", p.name), Ref::Count(idx, si as i16));
            }
            procs.push(Proc { name: p.name.clone(), count, base, width, states: p.states.clone(), rest, vars });
        }

        let mut model = Model {
            name: file.flow.name.clone(),
            max_states: if file.flow.max_states == 0 { DEFAULT_MAX_STATES } else { file.flow.max_states },
            slots,
            init,
            procs,
            rules: Vec::new(),
            laws: Vec::new(),
            names,
            expect: Vec::new(),
        };

        let mut seen: BTreeMap<&str, ()> = BTreeMap::new();
        for r in &file.rule {
            let what = format!("rule `{}`", r.name);
            if r.name.is_empty() {
                errs.push("a rule has no name".to_string());
                continue;
            }
            if seen.insert(r.name.as_str(), ()).is_some() {
                errs.push(format!("{what}: the name is used twice"));
            }
            let proc = match &r.process {
                Some(n) => match model.procs.iter().position(|p| &p.name == n) {
                    Some(i) => Some(i),
                    None => {
                        errs.push(format!("{what}: no process `{n}`"));
                        continue;
                    }
                },
                None => None,
            };
            let mut from = Vec::new();
            let mut to = None;
            match proc {
                Some(pi) => {
                    let p = &model.procs[pi];
                    let state = |s: &str| p.states.iter().position(|x| x == s).map(|i| i as i16);
                    if let Some(f) = &r.from {
                        for s in f.list() {
                            match state(s) {
                                Some(i) => from.push(i),
                                None => errs.push(format!("{what}: from \"{s}\" is not a state of `{}`", p.name)),
                            }
                        }
                    }
                    if let Some(t) = &r.to {
                        match state(t) {
                            Some(i) => to = Some(i),
                            None => errs.push(format!("{what}: to \"{t}\" is not a state of `{}`", p.name)),
                        }
                    }
                }
                None => {
                    if r.from.is_some() || r.to.is_some() || r.on.is_some() {
                        errs.push(format!("{what}: `from`, `to` and `on` need a `process`"));
                    }
                }
            }
            let when = match model.expr(&r.when, proc, &what) {
                Ok(e) => e,
                Err(e) => {
                    errs.extend(e);
                    continue;
                }
            };
            let mut set = Vec::new();
            for (target, value) in &r.set {
                let tw = format!("{what} set `{target}`");
                let Some(tref) = model.resolve(target, proc) else {
                    errs.push(format!("{tw}: unknown name"));
                    continue;
                };
                let dom = match &tref {
                    Ref::Slot(i) => model.slots[*i].dom.clone(),
                    Ref::SelfOff(off) => model.slots[model.procs[proc.unwrap_or(0)].base + off].dom.clone(),
                    Ref::Count(..) => {
                        errs.push(format!("{tw}: a count cannot be set"));
                        continue;
                    }
                };
                let val = match value {
                    toml::Value::String(s) if s.starts_with('=') => match model.resolve(&s[1..], proc) {
                        Some(Ref::Count(..)) | None => {
                            errs.push(format!("{tw}: \"{s}\" does not name a variable"));
                            continue;
                        }
                        // A copy moves the raw value, so both sides must mean the same thing by it.
                        Some(src) => match model.ref_dom(&src, proc) {
                            Some(sd) if sd.same_kind(&dom) => Val::Copy(src),
                            _ => {
                                errs.push(format!("{tw}: \"{s}\" holds different values (copy between two counters, or two variables with the same named values)"));
                                continue;
                            }
                        },
                    },
                    toml::Value::String(s)
                        if matches!(dom, Dom::Range(..))
                            && (s.starts_with('+') || s.starts_with('-'))
                            && s[1..].parse::<i16>().is_ok() =>
                    {
                        let n: i16 = s[1..].parse().unwrap_or(0);
                        Val::Delta(if s.starts_with('-') { -n } else { n })
                    }
                    other => match literal(&dom, other, &tw) {
                        Ok(x) => Val::Const(x),
                        Err(e) => {
                            errs.push(e);
                            continue;
                        }
                    },
                };
                set.push((tref, val));
            }
            let mut moves = Vec::new();
            for m in &r.moves {
                let Some(pi) = model.procs.iter().position(|p| p.name == m.process) else {
                    errs.push(format!("{what} move: no process `{}`", m.process));
                    continue;
                };
                let p = &model.procs[pi];
                let state = |s: &str| p.states.iter().position(|x| x == s).map(|i| i as i16);
                match (state(&m.from), state(&m.to)) {
                    (Some(a), Some(b)) => moves.push((pi, a, b)),
                    _ => errs.push(format!("{what} move: \"{}\" or \"{}\" is not a state of `{}`", m.from, m.to, p.name)),
                }
            }
            if to.is_none() && set.is_empty() && moves.is_empty() {
                errs.push(format!("{what}: it changes nothing (no `to`, `set` or `move`)"));
            }
            model.rules.push(Rule {
                name: r.name.clone(),
                proc,
                from,
                to,
                when,
                on: r.on.clone(),
                set,
                moves,
                fair: r.fair.unwrap_or(true),
            });
        }

        for l in &file.law {
            let what = format!("law `{}`", l.name);
            let given = usize::from(l.never.is_some()) + usize::from(l.always_possible.is_some()) + usize::from(l.leads_to.is_some());
            if l.name.is_empty() || given != 1 {
                errs.push(format!("{what}: a law needs a name and exactly one of `never`, `always_possible`, `leads_to`"));
                continue;
            }
            let ex = |src: &str| model.expr(src, None, &what);
            let kind = if let Some(s) = &l.never {
                ex(s).map(LawKind::Never)
            } else if let Some(s) = &l.always_possible {
                ex(s).map(LawKind::AlwaysPossible)
            } else if let Some(lt) = &l.leads_to {
                match (ex(&lt.when), ex(&lt.then)) {
                    (Ok(a), Ok(b)) => Ok(LawKind::LeadsTo(a, b)),
                    (Err(a), Err(b)) => Err([a, b].concat()),
                    (Err(e), _) | (_, Err(e)) => Err(e),
                }
            } else {
                continue;
            };
            match kind {
                Ok(kind) => model.laws.push(Law { name: l.name.clone(), kind }),
                Err(e) => errs.extend(e),
            }
        }

        if model.procs.is_empty() && errs.is_empty() {
            errs.push("the flow has no `[[process]]`".to_string());
        }
        if errs.is_empty() {
            Ok(model)
        } else {
            Err(errs)
        }
    }

    /// What `name` reads, for a rule that moves an instance of `proc` (or none).
    pub(crate) fn resolve(&self, name: &str, proc: Option<usize>) -> Option<Ref> {
        if let Some(rest) = name.strip_prefix("self.") {
            let p = &self.procs[proc?];
            return if rest == "state" { Some(Ref::SelfOff(0)) } else { p.vars.get(rest).map(|o| Ref::SelfOff(*o)) };
        }
        self.names.get(name).cloned()
    }

    /// Parse a condition and check every name and every named value it compares against.
    fn expr(&self, src: &str, proc: Option<usize>, what: &str) -> Result<Expr, Vec<String>> {
        let e = Expr::parse(src).map_err(|e| vec![format!("{what}: {e}")])?;
        let mut errs = Vec::new();
        for n in e.names() {
            if self.resolve(&n, proc).is_none() {
                let hint = if n.starts_with("self.") && proc.is_none() {
                    " (`self` needs a rule with a `process`)"
                } else if self.procs.iter().any(|p| p.count > 1 && n.starts_with(&format!("{}.", p.name))) {
                    " (the process has several instances: use `self.`, `count.<process>.<state>` or `<process>.<n>.`)"
                } else {
                    ""
                };
                errs.push(format!("{what}: unknown name `{n}` in `{src}`{hint}"));
            }
        }
        self.literals(&e, proc, what, src, &mut errs);
        if errs.is_empty() {
            Ok(e)
        } else {
            Err(errs)
        }
    }

    /// The domain a name reads, or None for a count.
    fn ref_dom(&self, r: &Ref, proc: Option<usize>) -> Option<&Dom> {
        match r {
            Ref::Slot(i) => Some(&self.slots[*i].dom),
            Ref::SelfOff(off) => Some(&self.slots[self.procs[proc?].base + off].dom),
            Ref::Count(..) => None,
        }
    }

    fn dom_of(&self, e: &Expr, proc: Option<usize>) -> Option<&Dom> {
        let Expr::Name(n) = e else { return None };
        match self.resolve(n, proc)? {
            Ref::Slot(i) => Some(&self.slots[i].dom),
            Ref::SelfOff(off) => Some(&self.slots[self.procs[proc?].base + off].dom),
            Ref::Count(..) => None,
        }
    }

    /// A misspelt state name would make a comparison silently false, so every string compared with
    /// a named variable must be one of that variable's values.
    fn literals(&self, e: &Expr, proc: Option<usize>, what: &str, src: &str, errs: &mut Vec<String>) {
        match e {
            Expr::Not(a) => self.literals(a, proc, what, src, errs),
            Expr::And(a, b) | Expr::Or(a, b) => {
                self.literals(a, proc, what, src, errs);
                self.literals(b, proc, what, src, errs);
            }
            Expr::Cmp(a, op, b) => {
                for (name, lit) in [(a, b), (b, a)] {
                    let Some(Dom::Enum(values)) = self.dom_of(name, proc) else { continue };
                    let mut strings: Vec<&str> = Vec::new();
                    match (&**lit, op) {
                        (Expr::Lit(Value::Str(s)), CmpOp::Eq | CmpOp::Ne) => strings.push(s),
                        (Expr::List(items), CmpOp::In) => {
                            for i in items {
                                if let Expr::Lit(Value::Str(s)) = i {
                                    strings.push(s);
                                }
                            }
                        }
                        _ => {}
                    }
                    for s in strings {
                        if !values.iter().any(|v| v == s) {
                            errs.push(format!("{what}: \"{s}\" in `{src}` is not one of {}", values.join(", ")));
                        }
                    }
                }
            }
            Expr::Lit(_) | Expr::Name(_) | Expr::List(_) => {}
        }
    }

    pub(crate) fn read(&self, r: &Ref, state: &[i16], inst_base: usize) -> Value {
        match r {
            Ref::Slot(i) => self.slots[*i].dom.value(state[*i]),
            Ref::SelfOff(off) => self.slots[inst_base + off].dom.value(state[inst_base + off]),
            Ref::Count(p, s) => {
                let p = &self.procs[*p];
                let n = (0..p.count).filter(|i| state[p.base + i * p.width] == *s).count();
                Value::Num(n as f64)
            }
        }
    }

    pub(crate) fn holds(&self, e: &Expr, state: &[i16], proc: Option<usize>, inst_base: usize) -> bool {
        let ctx = |name: &str| self.resolve(name, proc).map(|r| self.read(&r, state, inst_base));
        e.eval_bool(&ctx)
    }
}

/// Parse and compile flow text.
pub fn parse(text: &str) -> Result<Model, Vec<String>> {
    let file: FlowsFile = toml::from_str(text).map_err(|e| vec![e.to_string()])?;
    Model::compile(&file)
}
