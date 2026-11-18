//! The exhaustive search behind [`check`]: visit every reachable state, then prove each law on the
//! finished graph or return the shortest run that breaks it.

use super::{LawKind, Model, Ref, Val};
use crate::expr::Expr;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::fmt::Write as _;

/// Instances per process are capped at 8, so a label is `rule * 16 + instance`.
const INST: u32 = 16;

/// One move in a counterexample.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Step {
    pub rule: String,
    /// The instance that moved, e.g. `bug.2`. Empty for a rule with no process.
    pub who: String,
    /// What changed, e.g. `bug.2: queued -> fixing`.
    pub changes: Vec<String>,
}

/// One broken law, with the shortest run that reaches it.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Finding {
    /// deadlock | contradiction | settle | dead-rule | dead-state | overflow | never |
    /// always-possible | leads-to | too-large
    pub check: String,
    /// The law's name, or the built-in check's name.
    pub law: String,
    pub message: String,
    pub trace: Vec<Step>,
    /// What happens after the trace (a loop, or nothing), when that is the point.
    pub then: String,
}

#[derive(Debug, Clone, Serialize, PartialEq, Default)]
pub struct Report {
    pub name: String,
    pub states: usize,
    pub moves: usize,
    /// Names of the checks and laws that hold.
    pub proved: Vec<String>,
    pub findings: Vec<Finding>,
}

impl Report {
    pub fn ok(&self) -> bool {
        self.findings.is_empty()
    }

    /// Plain text: one line per proved law, then each broken law with its run.
    pub fn render(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "flow `{}`: {} states, {} moves, every one visited", self.name, self.states, self.moves);
        for p in &self.proved {
            let _ = writeln!(out, "  proved  {p}");
        }
        for f in &self.findings {
            let _ = writeln!(out, "  BROKEN  {} [{}]: {}", f.law, f.check, f.message);
            if f.trace.is_empty() && f.then.is_empty() {
                continue;
            }
            let _ = writeln!(out, "          shortest run, from the start:");
            for (i, s) in f.trace.iter().enumerate() {
                let who = if s.who.is_empty() { String::new() } else { format!(" ({})", s.who) };
                let _ = writeln!(out, "          {:>2}. {}{who}: {}", i + 1, s.rule, s.changes.join("; "));
            }
            if f.trace.is_empty() {
                let _ = writeln!(out, "           (the starting state itself)");
            }
            if !f.then.is_empty() {
                let _ = writeln!(out, "          then: {}", f.then);
            }
        }
        if self.ok() {
            let _ = writeln!(out, "  all {} checks hold", self.proved.len());
        } else {
            let _ = writeln!(out, "  {} broken, {} proved", self.findings.len(), self.proved.len());
        }
        out
    }
}

/// The rules that answered one event in one state: (rule, the state each produced).
type Answers = Vec<(usize, Vec<i16>)>;

struct Graph {
    states: Vec<Box<[i16]>>,
    /// (previous state, label) on a shortest path from the start. The start points at itself.
    parent: Vec<(u32, u32)>,
    /// (label, target) for every rule that applies, self-loops included.
    edges: Vec<Vec<(u32, u32)>>,
}

enum Next {
    State(Vec<i16>),
    Overflow(String),
}

impl Model {
    fn raw(&self, r: &Ref, state: &[i16], inst_base: usize) -> i16 {
        match r {
            Ref::Slot(i) => state[*i],
            Ref::SelfOff(off) => state[inst_base + off],
            Ref::Count(..) => 0,
        }
    }

    /// Every rule that applies in `state`, as (label, result).
    fn successors(&self, state: &[i16]) -> Vec<(u32, Next)> {
        let mut out = Vec::new();
        for (ri, rule) in self.rules.iter().enumerate() {
            let insts = rule.proc.map_or(1, |p| self.procs[p].count);
            for inst in 0..insts {
                let base = rule.proc.map_or(0, |p| self.procs[p].base + inst * self.procs[p].width);
                if rule.proc.is_some() && !rule.from.is_empty() && !rule.from.contains(&state[base]) {
                    continue;
                }
                if !self.holds(&rule.when, state, rule.proc, base) {
                    continue;
                }
                let label = ri as u32 * INST + inst as u32;
                let mut next = state.to_vec();
                for (pi, from, to) in &rule.moves {
                    let p = &self.procs[*pi];
                    for i in 0..p.count {
                        let slot = p.base + i * p.width;
                        if state[slot] == *from {
                            next[slot] = *to;
                        }
                    }
                }
                if let Some(to) = rule.to {
                    next[base] = to;
                }
                let mut overflow = None;
                for (target, val) in &rule.set {
                    let slot = match target {
                        Ref::Slot(i) => *i,
                        Ref::SelfOff(off) => base + off,
                        Ref::Count(..) => continue,
                    };
                    let new = match val {
                        Val::Const(c) => i64::from(*c),
                        Val::Delta(d) => i64::from(state[slot]) + i64::from(*d),
                        Val::Copy(src) => i64::from(self.raw(src, state, base)),
                    };
                    if self.slots[slot].dom.holds(new) {
                        next[slot] = new as i16;
                    } else {
                        overflow = Some(format!(
                            "rule `{}` sets {} to {new}, outside its range; add a `when` that stops it",
                            rule.name, self.slots[slot].name
                        ));
                    }
                }
                out.push((label, overflow.map_or(Next::State(next), Next::Overflow)));
            }
        }
        out
    }

    fn all_rest(&self, state: &[i16]) -> bool {
        self.procs.iter().all(|p| (0..p.count).all(|i| p.rest.contains(&state[p.base + i * p.width])))
    }

    fn who(&self, label: u32) -> String {
        let rule = &self.rules[(label / INST) as usize];
        match rule.proc {
            Some(p) if self.procs[p].count > 1 => format!("{}.{}", self.procs[p].name, label % INST + 1),
            Some(p) => self.procs[p].name.clone(),
            None => String::new(),
        }
    }

    fn step(&self, label: u32, before: &[i16], after: &[i16]) -> Step {
        let mut changes = Vec::new();
        for (i, slot) in self.slots.iter().enumerate() {
            if before[i] != after[i] {
                changes.push(format!("{}: {} -> {}", slot.name, slot.dom.show(before[i]), slot.dom.show(after[i])));
            }
        }
        if changes.is_empty() {
            changes.push("nothing changes".to_string());
        }
        Step { rule: self.rules[(label / INST) as usize].name.clone(), who: self.who(label), changes }
    }
}

impl Graph {
    fn trace(&self, m: &Model, to: u32) -> Vec<Step> {
        let mut path = Vec::new();
        let mut at = to;
        while at != 0 {
            let (prev, label) = self.parent[at as usize];
            path.push(m.step(label, &self.states[prev as usize], &self.states[at as usize]));
            at = prev;
        }
        path.reverse();
        path
    }

    /// The first state (shortest run) from which no state in `goal` can be reached.
    fn cannot_reach(&self, goal: &[bool]) -> Option<u32> {
        let n = self.states.len();
        let mut back: Vec<Vec<u32>> = vec![Vec::new(); n];
        for (s, es) in self.edges.iter().enumerate() {
            for (_, t) in es {
                back[*t as usize].push(s as u32);
            }
        }
        let mut can = goal.to_vec();
        let mut queue: VecDeque<u32> = (0..n as u32).filter(|s| goal[*s as usize]).collect();
        while let Some(s) = queue.pop_front() {
            for p in &back[s as usize] {
                if !can[*p as usize] {
                    can[*p as usize] = true;
                    queue.push_back(*p);
                }
            }
        }
        (0..n as u32).find(|s| !can[*s as usize])
    }

    /// Strongly connected components of the states marked in `inside`, edges leaving it ignored.
    fn components(&self, inside: &[bool]) -> Vec<Vec<u32>> {
        let n = self.states.len();
        let mut index = vec![u32::MAX; n];
        let mut low = vec![0u32; n];
        let mut on_stack = vec![false; n];
        let mut stack: Vec<u32> = Vec::new();
        let mut out = Vec::new();
        let mut counter = 0u32;
        for root in 0..n as u32 {
            if !inside[root as usize] || index[root as usize] != u32::MAX {
                continue;
            }
            let mut work: Vec<(u32, usize)> = vec![(root, 0)];
            while let Some(&(v, i)) = work.last() {
                let vi = v as usize;
                if i == 0 {
                    index[vi] = counter;
                    low[vi] = counter;
                    counter += 1;
                    stack.push(v);
                    on_stack[vi] = true;
                }
                if let Some(&(_, w)) = self.edges[vi].get(i) {
                    if let Some(top) = work.last_mut() {
                        top.1 += 1;
                    }
                    let wi = w as usize;
                    if !inside[wi] {
                        continue;
                    }
                    if index[wi] == u32::MAX {
                        work.push((w, 0));
                    } else if on_stack[wi] {
                        low[vi] = low[vi].min(index[wi]);
                    }
                } else {
                    work.pop();
                    if let Some(&(p, _)) = work.last() {
                        low[p as usize] = low[p as usize].min(low[vi]);
                    }
                    if low[vi] == index[vi] {
                        let mut comp = Vec::new();
                        while let Some(w) = stack.pop() {
                            on_stack[w as usize] = false;
                            comp.push(w);
                            if w == v {
                                break;
                            }
                        }
                        out.push(comp);
                    }
                }
            }
        }
        out
    }

    /// A shortest path inside `comp` from `from` to `to`, as (label, state reached); at least one move,
    /// so `from == to` gives a loop.
    fn path(&self, from: u32, to: u32, comp: &BTreeSet<u32>) -> Vec<(u32, u32)> {
        let mut prev: HashMap<u32, (u32, u32)> = HashMap::new();
        let mut queue = VecDeque::from([from]);
        while let Some(s) = queue.pop_front() {
            for (label, t) in &self.edges[s as usize] {
                if !comp.contains(t) {
                    continue;
                }
                if *t == to {
                    let mut out = vec![(*label, *t)];
                    let mut at = s;
                    while at != from {
                        let (p, l) = prev[&at];
                        out.push((l, at));
                        at = p;
                    }
                    out.reverse();
                    return out;
                }
                if *t != from && !prev.contains_key(t) {
                    prev.insert(*t, (s, *label));
                    queue.push_back(*t);
                }
            }
        }
        Vec::new()
    }

    /// A loop from `start` back to itself inside `comp` that a fair run can repeat for ever: for every
    /// fair rule (and instance) that applies somewhere in `comp`, the loop either takes it or passes a
    /// state where it does not apply. The shortest loop is not enough: it may leave a fair rule
    /// applicable all the way round and never take it, which no fair run does. Built greedily, each
    /// leg going to the nearest place that settles a rule not yet settled.
    fn fair_loop(&self, m: &Model, start: u32, comp: &BTreeSet<u32>) -> Vec<String> {
        let fair = |l: u32| m.rules[(l / INST) as usize].fair;
        let enabled = |s: u32| -> BTreeSet<u32> { self.edges[s as usize].iter().map(|(l, _)| *l).filter(|l| fair(*l)).collect() };
        let mut todo: BTreeSet<u32> = comp.iter().flat_map(|s| enabled(*s)).collect();
        let visit = |s: u32, todo: &mut BTreeSet<u32>| {
            let here = enabled(s);
            todo.retain(|l| here.contains(l));
        };
        visit(start, &mut todo);
        let mut taken: Vec<u32> = Vec::new();
        let mut cur = start;
        while !todo.is_empty() {
            // Nearest state where an unsettled rule does not apply, or nearest move that takes one.
            let mut prev: HashMap<u32, (u32, u32)> = HashMap::from([(cur, (cur, 0))]);
            let mut queue = VecDeque::from([cur]);
            let mut goal: Option<(u32, Option<(u32, u32)>)> = None;
            'search: while let Some(s) = queue.pop_front() {
                if s != cur && todo.iter().any(|l| !enabled(s).contains(l)) {
                    goal = Some((s, None));
                    break;
                }
                for (label, t) in &self.edges[s as usize] {
                    if !comp.contains(t) {
                        continue;
                    }
                    if todo.contains(label) {
                        goal = Some((s, Some((*label, *t))));
                        break 'search;
                    }
                    if !prev.contains_key(t) {
                        prev.insert(*t, (s, *label));
                        queue.push_back(*t);
                    }
                }
            }
            // The component was judged to hold a fair run, so a goal always exists.
            let Some((s, edge)) = goal else { break };
            let mut leg = Vec::new();
            let mut at = s;
            while at != cur {
                let (p, l) = prev[&at];
                leg.push((l, at));
                at = p;
            }
            leg.reverse();
            leg.extend(edge);
            for (l, t) in leg {
                taken.push(l);
                todo.remove(&l);
                visit(t, &mut todo);
                cur = t;
            }
        }
        if cur != start || taken.is_empty() {
            taken.extend(self.path(cur, start, comp).into_iter().map(|(l, _)| l));
        }
        taken
            .into_iter()
            .map(|l| {
                let who = m.who(l);
                let name = &m.rules[(l / INST) as usize].name;
                if who.is_empty() {
                    name.clone()
                } else {
                    format!("{name} ({who})")
                }
            })
            .collect()
    }
}

/// Visit every reachable state of `m` and check every law.
pub fn check(m: &Model) -> Report {
    let mut report = Report { name: m.name.clone(), ..Report::default() };
    let mut g = Graph { states: vec![m.init.clone().into_boxed_slice()], parent: vec![(0, 0)], edges: Vec::new() };
    let mut seen: HashMap<Box<[i16]>, u32> = HashMap::from([(g.states[0].clone(), 0)]);
    let mut fired = vec![false; m.rules.len()];
    let mut overflow: BTreeMap<String, u32> = BTreeMap::new();
    let mut clashes: BTreeMap<(String, String), (u32, String)> = BTreeMap::new();
    let mut incomplete: BTreeMap<String, u32> = BTreeMap::new();

    let mut at = 0usize;
    while at < g.states.len() {
        let state = g.states[at].clone();
        let mut edges = Vec::new();
        // (process instance, event) -> the rules that answered it here and what each produced.
        let mut answers: BTreeMap<(String, &str), Answers> = BTreeMap::new();
        for (label, next) in m.successors(&state) {
            let ri = (label / INST) as usize;
            fired[ri] = true;
            let next = match next {
                Next::State(n) => n,
                Next::Overflow(msg) => {
                    overflow.entry(msg).or_insert(at as u32);
                    continue;
                }
            };
            if let Some(on) = &m.rules[ri].on {
                answers.entry((m.who(label), on.as_str())).or_default().push((ri, next.clone()));
            }
            let target = match seen.get(next.as_slice()) {
                Some(t) => *t,
                None => {
                    let t = g.states.len() as u32;
                    let boxed = next.into_boxed_slice();
                    seen.insert(boxed.clone(), t);
                    g.states.push(boxed);
                    g.parent.push((at as u32, label));
                    t
                }
            };
            edges.push((label, target));
        }
        for ((who, on), list) in answers {
            for (i, (ra, na)) in list.iter().enumerate() {
                for (rb, nb) in &list[i + 1..] {
                    if na != nb {
                        let key = (m.rules[*ra].name.clone(), m.rules[*rb].name.clone());
                        clashes.entry(key).or_insert((at as u32, format!("event `{on}` on {who}")));
                    }
                }
            }
        }
        for ex in &m.expect {
            let p = &m.procs[ex.proc];
            for inst in 0..p.count {
                let base = p.base + inst * p.width;
                if state[base] != ex.state {
                    continue;
                }
                for outcome in &ex.outcomes {
                    let hits: Vec<usize> = (0..m.rules.len())
                        .filter(|ri| {
                            let r = &m.rules[*ri];
                            r.proc == Some(ex.proc)
                                && r.on.as_deref() == Some(outcome.as_str())
                                && (r.from.is_empty() || r.from.contains(&state[base]))
                                && m.holds(&r.when, &state, r.proc, base)
                        })
                        .collect();
                    if hits.len() != 1 {
                        let who = if p.count > 1 { format!("{}.{}", p.name, inst + 1) } else { p.name.clone() };
                        let msg = if hits.is_empty() {
                            format!("no rule answers outcome `{outcome}` for {who} in state `{}`", p.states[ex.state as usize])
                        } else {
                            let names: Vec<&str> = hits.iter().map(|h| m.rules[*h].name.as_str()).collect();
                            format!("{} rules answer outcome `{outcome}` for {who} in state `{}`: {}", hits.len(), p.states[ex.state as usize], names.join(", "))
                        };
                        incomplete.entry(msg).or_insert(at as u32);
                    }
                }
            }
        }
        g.edges.push(edges);
        at += 1;
        if g.states.len() > m.max_states {
            report.states = g.states.len();
            report.findings.push(Finding {
                check: "too-large".into(),
                law: "size".into(),
                message: format!(
                    "more than {} states; nothing is proved. Lower a `count` or a counter range, or raise [flow] max_states",
                    m.max_states
                ),
                trace: Vec::new(),
                then: String::new(),
            });
            return report;
        }
    }
    report.states = g.states.len();
    report.moves = g.edges.iter().map(Vec::len).sum();
    let n = g.states.len();

    let pass = |report: &mut Report, name: &str, found: Vec<Finding>| {
        if found.is_empty() {
            report.proved.push(name.to_string());
        } else {
            report.findings.extend(found);
        }
    };

    // Overflow.
    let found = overflow
        .iter()
        .map(|(msg, s)| Finding { check: "overflow".into(), law: "no counter leaves its range".into(), message: msg.clone(), trace: g.trace(m, *s), then: String::new() })
        .collect();
    pass(&mut report, "no counter leaves its range", found);

    // Contradiction.
    let found = clashes
        .iter()
        .map(|((a, b), (s, what))| Finding {
            check: "contradiction".into(),
            law: "no two rules contradict".into(),
            message: format!("rules `{a}` and `{b}` both answer {what} and give different results"),
            trace: g.trace(m, *s),
            then: String::new(),
        })
        .collect();
    pass(&mut report, "no two rules contradict", found);

    // Completeness (D-93): every outcome a role can report is answered by exactly one rule.
    if !m.expect.is_empty() {
        let found = incomplete
            .iter()
            .map(|(msg, s)| Finding {
                check: "completeness".into(),
                law: "every outcome has exactly one answer".into(),
                message: msg.clone(),
                trace: g.trace(m, *s),
                then: String::new(),
            })
            .collect();
        pass(&mut report, "every outcome has exactly one answer", found);
    }

    // Deadlock: nothing can change and something is not at rest.
    let stuck = (0..n).find(|s| g.edges[*s].iter().all(|(_, t)| *t as usize == *s) && !m.all_rest(&g.states[*s]));
    let mut found = Vec::new();
    if let Some(s) = stuck {
        let state = &g.states[s];
        let waiting: Vec<String> = m
            .procs
            .iter()
            .flat_map(|p| (0..p.count).map(move |i| (p, i)))
            .filter(|(p, i)| !p.rest.contains(&state[p.base + i * p.width]))
            .map(|(p, i)| {
                let slot = &m.slots[p.base + i * p.width];
                format!("{} is in `{}`", slot.name, slot.dom.show(state[p.base + i * p.width]))
            })
            .collect();
        found.push(Finding {
            check: "deadlock".into(),
            law: "nothing gets stuck".into(),
            message: format!("no rule applies and {}", waiting.join(", ")),
            trace: g.trace(m, s as u32),
            then: "nothing can ever happen again".into(),
        });
    }
    let deadlocked = !found.is_empty();
    pass(&mut report, "nothing gets stuck", found);

    // Settle: a state with everything at rest stays reachable.
    if !deadlocked {
        let goal: Vec<bool> = g.states.iter().map(|s| m.all_rest(s)).collect();
        let found = g
            .cannot_reach(&goal)
            .map(|s| Finding {
                check: "settle".into(),
                law: "everything can always come to rest".into(),
                message: "after this run no order of events brings every process to a resting state".into(),
                trace: g.trace(m, s),
                then: String::new(),
            })
            .into_iter()
            .collect();
        pass(&mut report, "everything can always come to rest", found);
    }

    // Dead rules and dead states.
    let found = m
        .rules
        .iter()
        .zip(&fired)
        .filter(|(_, f)| !**f)
        .map(|(r, _)| Finding {
            check: "dead-rule".into(),
            law: "every rule can fire".into(),
            message: format!("rule `{}` never applies in any reachable state", r.name),
            trace: Vec::new(),
            then: String::new(),
        })
        .collect();
    pass(&mut report, "every rule can fire", found);
    let mut found = Vec::new();
    for p in &m.procs {
        let mut hit = vec![false; p.states.len()];
        for s in &g.states {
            for i in 0..p.count {
                hit[s[p.base + i * p.width] as usize] = true;
            }
        }
        for (name, h) in p.states.iter().zip(hit) {
            if !h {
                found.push(Finding {
                    check: "dead-state".into(),
                    law: "every state can be reached".into(),
                    message: format!("no `{}` ever reaches state `{name}`", p.name),
                    trace: Vec::new(),
                    then: String::new(),
                });
            }
        }
    }
    pass(&mut report, "every state can be reached", found);

    // Written laws.
    let sat = |e: &Expr| -> Vec<bool> { g.states.iter().map(|s| m.holds(e, s, None, 0)).collect() };
    for law in &m.laws {
        let mut found = Vec::new();
        match &law.kind {
            LawKind::Never(e) => {
                if let Some(s) = sat(e).iter().position(|b| *b) {
                    found.push(Finding {
                        check: "never".into(),
                        law: law.name.clone(),
                        message: "the forbidden condition can happen".into(),
                        trace: g.trace(m, s as u32),
                        then: String::new(),
                    });
                }
            }
            LawKind::AlwaysPossible(e) => {
                if let Some(s) = g.cannot_reach(&sat(e)) {
                    found.push(Finding {
                        check: "always-possible".into(),
                        law: law.name.clone(),
                        message: "after this run the condition can never be reached again".into(),
                        trace: g.trace(m, s),
                        then: String::new(),
                    });
                }
            }
            LawKind::LeadsTo(a, b) => {
                if let Some((trace, then)) = leads_to(m, &g, &sat(a), &sat(b)) {
                    found.push(Finding {
                        check: "leads-to".into(),
                        law: law.name.clone(),
                        message: "the `when` condition holds and the `then` condition need never follow".into(),
                        trace,
                        then,
                    });
                }
            }
        }
        pass(&mut report, &format!("law `{}`", law.name), found);
    }
    report
}

/// A run on which `a` holds and `b` never follows, allowing only runs that are fair: a fair rule that
/// stays applicable is taken in the end. Returns the shortest run that passes a state where `a` holds
/// and then, with `b` false all the way, reaches a place a fair run can stay in, and what it then does.
fn leads_to(m: &Model, g: &Graph, a: &[bool], b: &[bool]) -> Option<(Vec<Step>, String)> {
    let n = g.states.len();
    // The states a run can be in after `a` held and before `b` holds.
    let mut inside = vec![false; n];
    let mut queue: VecDeque<u32> = VecDeque::new();
    for s in 0..n {
        if a[s] && !b[s] {
            inside[s] = true;
            queue.push_back(s as u32);
        }
    }
    while let Some(s) = queue.pop_front() {
        for (_, t) in &g.edges[s as usize] {
            let ti = *t as usize;
            if !b[ti] && !inside[ti] {
                inside[ti] = true;
                queue.push_back(*t);
            }
        }
    }
    let fair = |label: u32| m.rules[(label / INST) as usize].fair;
    // Component of every state a fair run can stay in for ever (or stop in) without `b`.
    let mut bad: Vec<Option<usize>> = vec![None; n];
    let mut comps: Vec<BTreeSet<u32>> = Vec::new();
    for comp in g.components(&inside) {
        let set: BTreeSet<u32> = comp.iter().copied().collect();
        let mut internal: BTreeSet<u32> = BTreeSet::new();
        let mut everywhere: Option<BTreeSet<u32>> = None;
        for s in &comp {
            let mut here = BTreeSet::new();
            for (label, t) in &g.edges[*s as usize] {
                if fair(*label) {
                    here.insert(*label);
                    if set.contains(t) {
                        internal.insert(*label);
                    }
                }
            }
            everywhere = Some(match everywhere {
                None => here,
                Some(e) => e.intersection(&here).copied().collect(),
            });
        }
        // A fair rule that applies in every state of the component and never keeps the run inside
        // it must be taken in the end, and taking it leaves: no fair run stays here.
        if everywhere.unwrap_or_default().difference(&internal).next().is_some() {
            continue;
        }
        for s in &comp {
            bad[*s as usize] = Some(comps.len());
        }
        comps.push(set);
    }
    if comps.is_empty() {
        return None;
    }
    // Shortest run from the start that first passes a state where `a` holds and `b` does not, then
    // stays out of `b` until it reaches a bad component. A node is `state * 2 + phase`, phase 1
    // meaning `a` has held since `b` last did.
    let phase = |s: usize| usize::from(a[s] && !b[s]);
    let start = phase(0);
    let mut prev: Vec<Option<(usize, u32)>> = vec![None; n * 2];
    let mut visited = vec![false; n * 2];
    visited[start] = true;
    let mut queue: VecDeque<usize> = VecDeque::from([start]);
    let mut end = None;
    while let Some(node) = queue.pop_front() {
        let (s, ph) = (node / 2, node % 2);
        if ph == 1 && bad[s].is_some() {
            end = Some(node);
            break;
        }
        for (label, t) in &g.edges[s] {
            let ti = *t as usize;
            let next = if ph == 1 && !b[ti] { ti * 2 + 1 } else { ti * 2 + phase(ti) };
            if !visited[next] {
                visited[next] = true;
                prev[next] = Some((node, *label));
                queue.push_back(next);
            }
        }
    }
    // Every state of a bad component is inside, so it is reachable in phase 1.
    let end = end?;
    let mut trace = Vec::new();
    let mut at = end;
    while let Some((p, label)) = prev[at] {
        trace.push(m.step(label, &g.states[p / 2], &g.states[at / 2]));
        at = p;
    }
    trace.reverse();
    let first = (end / 2) as u32;
    let set = &comps[bad[end / 2].unwrap_or(0)];
    let stays = g.edges[first as usize].iter().any(|(_, t)| set.contains(t));
    let then = if stays {
        let names = g.fair_loop(m, first, set);
        format!("the run can go round for ever: {}", names.join(" -> "))
    } else {
        let unfair: Vec<&str> = g.edges[first as usize].iter().map(|(l, _)| m.rules[(*l / INST) as usize].name.as_str()).collect();
        if unfair.is_empty() {
            "nothing more can happen".to_string()
        } else {
            format!("nothing more is certain to happen; only rules marked `fair = false` apply: {}", unfair.join(", "))
        }
    };
    Some((trace, then))
}
