//! The flow checker (D-86) on tiny hand-written flows, each small enough that the right answer was
//! worked out by hand before the test was written: how many states, which checks hold, and which run
//! is the shortest.

use kads_core::prove::{check, parse, Finding, Report};

fn prove(text: &str) -> Report {
    check(&parse(text).unwrap_or_else(|e| panic!("flow does not compile: {e:#?}")))
}

fn errors(text: &str) -> Vec<String> {
    parse(text).expect_err("expected the flow not to compile")
}

fn finding<'r>(r: &'r Report, check: &str) -> &'r Finding {
    r.findings.iter().find(|f| f.check == check).unwrap_or_else(|| panic!("no {check} finding in\n{}", r.render()))
}

fn rules(f: &Finding) -> Vec<&str> {
    f.trace.iter().map(|s| s.rule.as_str()).collect()
}

fn has_error(errs: &[String], needle: &str) -> bool {
    errs.iter().any(|e| e.contains(needle))
}

/// The six checks every flow gets with no law written.
const BUILT_IN: [&str; 6] = [
    "no counter leaves its range",
    "no two rules contradict",
    "nothing gets stuck",
    "everything can always come to rest",
    "every rule can fire",
    "every state can be reached",
];

const TOGGLE: &str = r#"
[flow]
name = "toggle"

[[process]]
name = "light"
states = ["off", "on"]
rest = ["off", "on"]

[[rule]]
name = "switch on"
process = "light"
from = "off"
to = "on"

[[rule]]
name = "switch off"
process = "light"
from = "on"
to = "off"
"#;

/// Two states, one move out of each, everything at rest: nothing to report.
#[test]
fn a_two_state_toggle_has_no_findings() {
    let r = prove(TOGGLE);
    assert!(r.ok(), "{}", r.render());
    assert_eq!((r.states, r.moves), (2, 2));
    assert_eq!(r.proved, BUILT_IN.to_vec());
    assert!(r.render().contains("all 6 checks hold"), "{}", r.render());
}

/// a -> b, and nothing leaves b, which is not a resting state.
#[test]
fn a_state_nothing_leaves_is_a_deadlock() {
    let r = prove(
        r#"
[[process]]
name = "p"
states = ["a", "b", "c"]
rest = ["c"]

[[rule]]
name = "go"
process = "p"
from = "a"
to = "b"
"#,
    );
    let f = finding(&r, "deadlock");
    assert_eq!(rules(f), ["go"]);
    assert!(f.message.contains("p is in `b`"), "{}", f.message);
    assert_eq!(f.then, "nothing can ever happen again");
    // `c` is never reached; settle is not judged once something is stuck.
    assert_eq!(finding(&r, "dead-state").message, "no `p` ever reaches state `c`");
    assert!(!r.proved.iter().any(|p| p == "everything can always come to rest"));
    assert!(!r.findings.iter().any(|f| f.check == "settle"), "{}", r.render());
}

/// x reaches 3 by inc, inc, inc or by jump (0 -> 2), inc: the trace is the two-step run.
#[test]
fn a_never_law_gives_the_shortest_run() {
    let r = prove(
        r#"
[[var]]
name = "x"
range = [0, 3]

[[process]]
name = "p"
states = ["idle"]
rest = ["idle"]

[[rule]]
name = "inc"
when = "x < 3"
set = { x = "+1" }

[[rule]]
name = "jump"
when = "x == 0"
set = { x = 2 }

[[law]]
name = "x stays small"
never = "x == 3"
"#,
    );
    assert_eq!(r.states, 4);
    let f = finding(&r, "never");
    assert_eq!(f.law, "x stays small");
    assert_eq!(rules(f), ["jump", "inc"]);
    assert_eq!(f.trace[0].changes, ["x: 0 -> 2"]);
    assert_eq!(f.trace[0].who, "", "a rule with no process moves nobody");
    assert_eq!(r.findings.len(), 1, "{}", r.render());
}

const DOOR: &str = r#"
[[process]]
name = "door"
states = ["closed", "open", "locked"]
rest = ["closed", "open", "locked"]

[[rule]]
name = "open"
process = "door"
from = "closed"
to = "open"

[[rule]]
name = "close"
process = "door"
from = "open"
to = "closed"

[[rule]]
name = "lock"
process = "door"
from = "closed"
to = "locked"
"#;

/// Once locked, the door can never open again.
#[test]
fn an_always_possible_law_fails_after_a_one_way_move() {
    let r = prove(&format!("{DOOR}\n[[law]]\nname = \"the door can open\"\nalways_possible = 'door.state == \"open\"'\n"));
    let f = finding(&r, "always-possible");
    assert_eq!(f.law, "the door can open");
    assert_eq!(rules(f), ["lock"]);
    assert_eq!(f.trace[0].changes, ["door: closed -> locked"]);
    // Every door state is a resting state, so settle still holds.
    assert!(r.proved.iter().any(|p| p == "everything can always come to rest"), "{}", r.render());
    // The same for a law that is broken only by the lock itself.
    let r = prove(&format!("{DOOR}\n[[law]]\nname = \"not locked\"\nalways_possible = 'door.state != \"locked\"'\n"));
    assert_eq!(rules(finding(&r, "always-possible")), ["lock"]);
    // Without the lock, both laws hold.
    let unlocked = DOOR.replace("states = [\"closed\", \"open\", \"locked\"]\nrest = [\"closed\", \"open\", \"locked\"]", "states = [\"closed\", \"open\"]\nrest = [\"closed\", \"open\"]");
    let unlocked = &unlocked[..unlocked.find("[[rule]]\nname = \"lock\"").expect("lock rule")];
    let r = prove(&format!("{unlocked}\n[[law]]\nname = \"the door can open\"\nalways_possible = 'door.state == \"open\"'\n"));
    assert!(r.ok(), "{}", r.render());
}

/// `noise` flips for ever beside a job waiting to finish. With `finish` fair, it is enabled in both
/// waiting states and never taken inside them, so no fair run waits for ever. Marked `fair = false`,
/// the flips may go round for ever instead.
fn waiting_job(fair: &str) -> String {
    format!(
        r#"
[[var]]
name = "noise"
values = ["a", "b"]

[[process]]
name = "job"
states = ["waiting", "done"]
rest = ["done"]

[[rule]]
name = "flip a"
when = 'noise == "a"'
set = {{ noise = "b" }}

[[rule]]
name = "flip b"
when = 'noise == "b"'
set = {{ noise = "a" }}

[[rule]]
name = "finish"
process = "job"
from = "waiting"
to = "done"
{fair}

[[law]]
name = "the job finishes"
leads_to = {{ when = 'job.state == "waiting"', then = 'job.state == "done"' }}
"#
    )
}

#[test]
fn leads_to_holds_only_because_of_fairness() {
    let r = prove(&waiting_job(""));
    assert!(r.ok(), "{}", r.render());
    assert_eq!(r.states, 4);
    assert!(r.proved.iter().any(|p| p == "law `the job finishes`"));

    let r = prove(&waiting_job("fair = false"));
    let f = finding(&r, "leads-to");
    assert_eq!(f.law, "the job finishes");
    assert!(f.trace.is_empty(), "the start state already waits: {:?}", f.trace);
    assert_eq!(f.then, "the run can go round for ever: flip a -> flip b");
    assert_eq!(r.findings.len(), 1, "{}", r.render());
}

/// A job that may sit for ever where only an unfair rule applies.
#[test]
fn leads_to_fails_where_only_unfair_rules_apply() {
    let r = prove(
        r#"
[[process]]
name = "job"
states = ["waiting", "done"]
rest = ["waiting", "done"]

[[rule]]
name = "owner finishes it"
process = "job"
from = "waiting"
to = "done"
fair = false

[[law]]
name = "the job finishes"
leads_to = { when = 'job.state == "waiting"', then = 'job.state == "done"' }
"#,
    );
    let f = finding(&r, "leads-to");
    assert_eq!(f.then, "nothing more is certain to happen; only rules marked `fair = false` apply: owner finishes it");
}

/// The shortest run to a stuck place may never pass a state where `when` holds; the counterexample
/// must still show `when` holding first. Here `s` reaches `stuck` directly or by way of `asked`,
/// and only `asked` is a `when` state.
#[test]
fn a_leads_to_trace_passes_a_state_where_when_holds() {
    let r = prove(
        r#"
[[process]]
name = "s"
states = ["start", "asked", "stuck", "answered"]
rest = ["stuck", "answered"]

[[rule]]
name = "ask"
process = "s"
from = "start"
to = "asked"

[[rule]]
name = "wander off"
process = "s"
from = "start"
to = "stuck"

[[rule]]
name = "get lost"
process = "s"
from = "asked"
to = "stuck"

[[rule]]
name = "answer"
process = "s"
from = "asked"
to = "answered"
fair = false

[[law]]
name = "a question is answered"
leads_to = { when = 's.state == "asked"', then = 's.state == "answered"' }
"#,
    );
    let f = finding(&r, "leads-to");
    assert_eq!(rules(f), ["ask", "get lost"], "{}", r.render());
    assert_eq!(f.then, "nothing more can happen");
}

/// Two workers share one lock. Worker 1 can acquire only while the lock is free, so its acquire is
/// not enabled in every state of the loop "worker 2 acquires, worker 2 releases": weak fairness does
/// not rescue it, and worker 1 can starve.
#[test]
fn two_instances_can_starve_one_of_them() {
    let r = prove(
        r#"
[[var]]
name = "lock"
values = ["free", "held"]

[[process]]
name = "worker"
count = 2
states = ["idle", "busy"]
rest = ["idle"]

[[rule]]
name = "acquire"
process = "worker"
from = "idle"
to = "busy"
when = 'lock == "free"'
set = { lock = "held" }

[[rule]]
name = "release"
process = "worker"
from = "busy"
to = "idle"
set = { lock = "free" }

[[law]]
name = "worker 1 gets the lock"
leads_to = { when = 'worker.1.state == "idle"', then = 'worker.1.state == "busy"' }

[[law]]
name = "one holder"
never = 'worker.1.state == "busy" and worker.2.state == "busy"'
"#,
    );
    assert_eq!(r.states, 3, "{}", r.render());
    let f = finding(&r, "leads-to");
    assert_eq!(f.law, "worker 1 gets the lock");
    assert!(f.trace.is_empty(), "{:?}", f.trace);
    assert_eq!(f.then, "the run can go round for ever: acquire (worker.2) -> release (worker.2)");
    assert!(r.proved.iter().any(|p| p == "law `one holder`"), "{}", r.render());
    assert_eq!(r.findings.len(), 1, "{}", r.render());
}

/// The loop printed after a broken `leads_to` must be one a fair run can repeat. Here `p` can go
/// round s0 -> s1 -> s0 or s0 -> s2 -> s0, and the fair rule `finish` applies everywhere except s2.
/// The shortest loop, `a -> b`, leaves `finish` applicable all the way round and never takes it, so
/// no fair run does that; the loop shown must pass s2.
#[test]
fn a_leads_to_loop_is_one_a_fair_run_can_repeat() {
    let r = prove(
        r#"
[[var]]
name = "done"
values = ["no", "yes"]

[[process]]
name = "p"
states = ["s0", "s1", "s2"]
rest = ["s0", "s1", "s2"]

[[rule]]
name = "a"
process = "p"
from = "s0"
to = "s1"

[[rule]]
name = "b"
process = "p"
from = "s1"
to = "s0"

[[rule]]
name = "c"
process = "p"
from = "s0"
to = "s2"

[[rule]]
name = "d"
process = "p"
from = "s2"
to = "s0"

[[rule]]
name = "finish"
when = 'done == "no" and p.state != "s2"'
set = { done = "yes" }

[[law]]
name = "it finishes"
leads_to = { when = 'done == "no"', then = 'done == "yes"' }
"#,
    );
    let f = finding(&r, "leads-to");
    assert!(f.trace.is_empty(), "{:?}", f.trace);
    assert!(f.then.starts_with("the run can go round for ever: "), "{}", f.then);
    assert!(f.then.contains("c (p) -> d (p)"), "the loop must pass s2: {}", f.then);
    assert!(!f.then.contains("finish"), "{}", f.then);
}

#[test]
fn instance_names_need_the_instance_number() {
    let flow = |cond: &str| {
        format!(
            "[[process]]\nname = \"worker\"\ncount = 2\nstates = [\"idle\", \"busy\"]\nrest = [\"idle\", \"busy\"]\n\n[[rule]]\nname = \"start\"\nprocess = \"worker\"\nfrom = \"idle\"\nto = \"busy\"\n\n[[law]]\nname = \"l\"\nnever = '{cond}'\n"
        )
    };
    let r = prove(&flow("worker.2.state == \"busy\" and worker.1.state == \"idle\""));
    let f = finding(&r, "never");
    assert_eq!(rules(f), ["start"]);
    assert_eq!(f.trace[0].who, "worker.2");
    assert_eq!(f.trace[0].changes, ["worker.2: idle -> busy"]);
    let errs = errors(&flow("worker.state == \"busy\""));
    assert!(has_error(&errs, "unknown name `worker.state`") && has_error(&errs, "<process>.<n>."), "{errs:#?}");
    let errs = errors(&flow("worker.3.state == \"busy\""));
    assert!(has_error(&errs, "unknown name `worker.3.state`"), "{errs:#?}");
}

/// `p` in `a` answers `go` by going to `b`, and also to `other` when the flag is up: a contradiction
/// appears only once both rules apply, after `raise`.
fn two_answers(other: &str) -> String {
    format!(
        r#"
[[var]]
name = "flag"
values = ["down", "up"]

[[process]]
name = "p"
states = ["a", "b", "c"]
rest = ["a", "b", "c"]

[[rule]]
name = "raise"
when = 'flag == "down"'
set = {{ flag = "up" }}

[[rule]]
name = "plain"
process = "p"
from = "a"
to = "b"
on = "go"

[[rule]]
name = "flagged"
process = "p"
from = "a"
to = "{other}"
on = "go"
when = 'flag == "up"'

[[rule]]
name = "reach c"
process = "p"
from = "b"
to = "c"
"#
    )
}

#[test]
fn a_contradiction_needs_both_rules_to_apply_with_different_results() {
    let r = prove(&two_answers("c"));
    let f = finding(&r, "contradiction");
    assert!(f.message.contains("`plain` and `flagged` both answer event `go` on p"), "{}", f.message);
    assert_eq!(rules(f), ["raise"]);
    assert_eq!(r.findings.len(), 1, "{}", r.render());

    // Both rules give the same result: no contradiction.
    let r = prove(&two_answers("b"));
    assert!(r.ok(), "{}", r.render());

    // Different results, but not answering one event: no contradiction either.
    let r = prove(&two_answers("c").replacen("on = \"go\"\nwhen", "on = \"other\"\nwhen", 1));
    assert!(r.ok(), "{}", r.render());
}

const COUNTERS: &str = r#"
[[var]]
name = "a"
range = [0, 2]

[[var]]
name = "b"
range = [0, 2]

[[process]]
name = "p"
states = ["idle"]
rest = ["idle"]

[[rule]]
name = "inc"
set = { a = "+1" }

[[rule]]
name = "copy"
when = "b != a"
set = { b = "=a" }

[[law]]
name = "b stays below 2"
never = "b == 2"
"#;

/// `inc` has no `when`, so at a = 2 it pushes a to 3; `copy` makes b follow a.
#[test]
fn a_copy_follows_and_an_increment_overflows() {
    let r = prove(COUNTERS);
    let f = finding(&r, "overflow");
    assert!(f.message.contains("rule `inc` sets a to 3, outside its range"), "{}", f.message);
    assert_eq!(rules(f), ["inc", "inc"]);
    let f = finding(&r, "never");
    assert_eq!(rules(f), ["inc", "inc", "copy"]);
    assert_eq!(f.trace[2].changes, ["b: 0 -> 2"]);
    // With a guard, the overflow is gone.
    let r = prove(&COUNTERS.replace("name = \"inc\"\n", "name = \"inc\"\nwhen = \"a < 2\"\n"));
    assert!(!r.findings.iter().any(|f| f.check == "overflow"), "{}", r.render());
}

/// Effects read the old state: a swap swaps, it does not copy one value into both.
#[test]
fn effects_are_computed_from_the_old_state() {
    let r = prove(
        r#"
[[var]]
name = "x"
range = [0, 1]

[[var]]
name = "y"
range = [0, 1]
init = 1

[[process]]
name = "p"
states = ["idle"]
rest = ["idle"]

[[rule]]
name = "swap"
set = { x = "=y", y = "=x" }

[[law]]
name = "x and y differ"
never = "x == y"
"#,
    );
    assert!(r.ok(), "{}", r.render());
    assert_eq!(r.states, 2);
}

/// `move` happens first, then `to`, then `set`: a later effect on the same slot wins.
#[test]
fn move_then_to_then_set() {
    let r = prove(
        r#"
[[process]]
name = "p"
states = ["a", "b", "c", "d"]
rest = ["a", "b", "c", "d"]

[[rule]]
name = "to beats move"
process = "p"
from = "a"
to = "b"
move = [{ process = "p", from = "a", to = "c" }]

[[rule]]
name = "set beats to"
process = "p"
from = "b"
to = "c"
set = { "self.state" = "d" }

[[law]]
name = "move lost"
never = 'p.state == "c"'
"#,
    );
    // a -> b (not c), b -> d (not c): c is never reached.
    assert_eq!(r.states, 3);
    assert!(r.proved.iter().any(|p| p == "law `move lost`"), "{}", r.render());
    assert_eq!(finding(&r, "dead-state").message, "no `p` ever reaches state `c`");
}

/// A train merges every accepted unit at once, so the merged count jumps from 0 to 2 or 3.
#[test]
fn a_move_moves_every_instance_in_the_state() {
    let flow = |law: &str| {
        format!(
            r#"
[[process]]
name = "unit"
count = 3
states = ["open", "accepted", "merged"]
rest = ["open", "accepted", "merged"]

[[rule]]
name = "accept"
process = "unit"
from = "open"
to = "accepted"

[[rule]]
name = "merge"
when = "count.unit.accepted >= 2"
move = [{{ process = "unit", from = "accepted", to = "merged" }}]

[[law]]
name = "l"
never = "{law}"
"#
        )
    };
    let r = prove(&flow("count.unit.merged == 1"));
    assert!(r.ok(), "{}", r.render());
    let r = prove(&flow("count.unit.merged >= 2"));
    let f = finding(&r, "never");
    assert_eq!(rules(f), ["accept", "accept", "merge"]);
    assert_eq!(f.trace[2].changes, ["unit.1: accepted -> merged", "unit.2: accepted -> merged"]);
}

#[test]
fn compile_errors_name_the_problem() {
    // A rule for a process that does not exist.
    let errs = errors(&TOGGLE.replacen("process = \"light\"", "process = \"lamp\"", 1));
    assert!(has_error(&errs, "rule `switch on`: no process `lamp`"), "{errs:#?}");

    // A process with nowhere to rest.
    let errs = errors(&TOGGLE.replace("rest = [\"off\", \"on\"]", "rest = []"));
    assert!(has_error(&errs, "process `light`: `rest` is empty"), "{errs:#?}");

    // A rule that changes nothing.
    let errs = errors(&format!("{TOGGLE}\n[[rule]]\nname = \"idle\"\nprocess = \"light\"\nfrom = \"on\"\n"));
    assert!(has_error(&errs, "rule `idle`: it changes nothing"), "{errs:#?}");

    // A law of two kinds at once.
    let errs = errors(&format!("{TOGGLE}\n[[law]]\nname = \"both\"\nnever = 'light.state == \"on\"'\nalways_possible = 'light.state == \"off\"'\n"));
    assert!(has_error(&errs, "law `both`: a law needs a name and exactly one of"), "{errs:#?}");

    // A law of no kind.
    let errs = errors(&format!("{TOGGLE}\n[[law]]\nname = \"none\"\n"));
    assert!(has_error(&errs, "law `none`: a law needs a name and exactly one of"), "{errs:#?}");

    // `self.` in a law: a law is about the whole state, not one instance.
    let errs = errors(&format!("{TOGGLE}\n[[law]]\nname = \"mine\"\nnever = 'self.state == \"on\"'\n"));
    assert!(has_error(&errs, "unknown name `self.state`") && has_error(&errs, "`self` needs a rule with a `process`"), "{errs:#?}");

    // Counts outside 1..8.
    for count in [0, 9] {
        let errs = errors(&TOGGLE.replace("name = \"light\"\n", &format!("name = \"light\"\ncount = {count}\n")));
        assert!(has_error(&errs, &format!("process `light`: count {count} is not in 1..8")), "{errs:#?}");
    }
    for count in [1, 8] {
        let text = TOGGLE.replace("name = \"light\"\n", &format!("name = \"light\"\ncount = {count}\n"));
        assert!(parse(&text).is_ok(), "count {count} should compile");
    }

    // No process at all.
    let errs = errors("[flow]\nname = \"empty\"\n[[var]]\nname = \"x\"\nrange = [0, 1]\n");
    assert!(has_error(&errs, "the flow has no `[[process]]`"), "{errs:#?}");
}

/// A copy moves the raw value, so it is refused between a counter and a named variable, or between
/// two named variables with different values: `phase = "=light"` would turn "on" into "late".
#[test]
fn a_copy_between_different_kinds_of_value_does_not_compile() {
    let base = r#"
[[var]]
name = "phase"
values = ["early", "late"]

[[var]]
name = "seen"
values = ["off", "on"]

[[var]]
name = "n"
range = [0, 1]

[[process]]
name = "light"
states = ["off", "on"]
rest = ["off", "on"]

[[rule]]
name = "switch"
process = "light"
from = "off"
to = "on"
"#;
    for (target, source) in [("phase", "light.state"), ("n", "phase"), ("phase", "n")] {
        let errs = errors(&format!("{base}\n[[rule]]\nname = \"copy\"\nset = {{ {target} = \"={source}\" }}\n"));
        assert!(has_error(&errs, &format!("rule `copy` set `{target}`: \"={source}\" holds different values")), "{errs:#?}");
    }
    // The same named values, in the same order, copy fine.
    let r = prove(&format!("{base}\n[[rule]]\nname = \"copy\"\nwhen = \"seen != light.state\"\nset = {{ seen = \"=light.state\" }}\n\n[[law]]\nname = \"l\"\nnever = 'seen == \"on\" and light.state == \"off\"'\n"));
    assert!(!r.findings.iter().any(|f| f.check == "never"), "{}", r.render());
    assert!(r.findings.iter().all(|f| f.check != "contradiction" && f.check != "overflow"), "{}", r.render());
}
