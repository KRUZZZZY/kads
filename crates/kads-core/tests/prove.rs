//! The flow checker (D-86), driven through the worked example `examples/flows/terra-train.toml`:
//! the example is proved as written, and each test breaks one rule and expects the checker to name
//! the law that no longer holds.

use kads_core::prove::{check, parse, Report};

fn example() -> String {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../examples/flows/terra-train.toml");
    std::fs::read_to_string(path).expect("example flow")
}

fn prove(text: &str) -> Report {
    check(&parse(text).unwrap_or_else(|e| panic!("flow does not compile: {e:#?}")))
}

/// The example with `old` replaced by `new`. Panics when `old` is not there, so a test cannot
/// pass because its edit silently missed.
fn changed(old: &str, new: &str) -> String {
    let text = example();
    assert!(text.contains(old), "the example no longer contains `{old}`");
    text.replacen(old, new, 1)
}

fn broken(r: &Report, check: &str) -> bool {
    r.findings.iter().any(|f| f.check == check)
}

#[test]
fn the_example_is_proved() {
    let r = prove(&example());
    assert!(r.ok(), "{}", r.render());
    assert!(r.states > 1000, "the search visited only {} states", r.states);
    assert_eq!(r.proved.len(), 10, "{}", r.render());
}

/// The contradiction in the owner's wording: the train waits for every finding to be fixed, and a
/// fix can only be reviewed against the next train. Nothing can move.
#[test]
fn a_review_that_waits_for_the_next_train_is_a_deadlock() {
    let r = prove(&changed(
        "when = \"reviewing < 1\"\nset = { reviewing = \"+1\" }\n\n[[rule]]\nname = \"finding: accepted\"",
        "when = 'reviewing < 1 and train.state == \"sweeping\"'\nset = { reviewing = \"+1\" }\n\n[[rule]]\nname = \"finding: accepted\"",
    ));
    let f = r.findings.iter().find(|f| f.check == "deadlock").unwrap_or_else(|| panic!("{}", r.render()));
    assert!(f.message.contains("in-review"), "{}", f.message);
    assert!(!f.trace.is_empty());
    // The shorter run is under the train's own law: one finding, and no train ever again.
    let t = r.findings.iter().find(|f| f.law == "the train can always run again").unwrap_or_else(|| panic!("{}", r.render()));
    assert_eq!(t.trace.last().map(|s| s.rule.as_str()), Some("sweep ends"), "{}", r.render());
}

/// Two rules for the same event that can both apply.
#[test]
fn overlapping_fail_rules_are_a_contradiction() {
    let r = prove(&changed("to = \"held\"\non = \"review fails\"\nwhen = \"self.fails >= 1\"\nset = { reviewing = \"-1\", \"self.fails\" = 2 }\n\n[[rule]]\nname = \"owner", "to = \"held\"\non = \"review fails\"\nwhen = \"self.fails >= 0\"\nset = { reviewing = \"-1\", \"self.fails\" = 2 }\n\n[[rule]]\nname = \"owner"));
    let f = r.findings.iter().find(|f| f.check == "contradiction").unwrap_or_else(|| panic!("{}", r.render()));
    assert!(f.message.contains("finding: sent back") && f.message.contains("finding: failed too often"), "{}", f.message);
}

/// Without "findings go first", ordinary bugs can keep both lanes busy for ever.
#[test]
fn without_priority_a_finding_can_starve() {
    let r = prove(&changed("when = \"fixing < 2 and count.finding.open == 0\"", "when = \"fixing < 2\""));
    let f = r.findings.iter().find(|f| f.check == "leads-to").unwrap_or_else(|| panic!("{}", r.render()));
    assert_eq!(f.law, "an open finding is always picked up");
    assert!(f.then.contains("for ever"), "{}", f.then);
}

/// A held finding that nobody can release blocks every later train.
#[test]
fn a_hold_with_no_way_out_stops_the_train_for_good() {
    let text = example();
    let start = text.find("[[rule]]\nname = \"owner releases a held finding\"").expect("release rule");
    let end = text[start..].find("# ---- ordinary bugs").expect("next section") + start;
    let r = prove(&format!("{}{}", &text[..start], &text[end..]));
    assert!(r.findings.iter().any(|f| f.law == "the train can always run again"), "{}", r.render());
}

#[test]
fn a_counter_pushed_out_of_range_is_reported() {
    let r = prove(&changed("when = \"fixing < 2\"\nset = { fixing = \"+1\" }", "set = { fixing = \"+1\" }"));
    assert!(broken(&r, "overflow"), "{}", r.render());
}

#[test]
fn a_rule_that_can_never_fire_is_reported() {
    let r = prove(&changed("when = \"self.fails >= 1\"\nset = { reviewing = \"-1\", \"self.fails\" = 2 }\n\n[[rule]]\nname = \"owner", "when = \"self.fails > 5\"\nset = { reviewing = \"-1\", \"self.fails\" = 2 }\n\n[[rule]]\nname = \"owner"));
    assert!(broken(&r, "dead-rule"), "{}", r.render());
    assert!(broken(&r, "dead-state"), "{}", r.render());
}

#[test]
fn a_misspelt_state_or_name_does_not_compile() {
    let errs = parse(&changed("when = 'train.state == \"sweeping\"'\nset = { \"self.fails\" = 0 }", "when = 'train.state == \"sweping\"'\nset = { \"self.fails\" = 0 }")).expect_err("typo");
    assert!(errs.iter().any(|e| e.contains("sweping") && e.contains("idle, sweeping")), "{errs:#?}");
    let errs = parse(&changed("when = \"fixing < 2 and count.finding.open == 0\"", "when = \"fixing < 2 and count.findings.open == 0\"")).expect_err("unknown name");
    assert!(errs.iter().any(|e| e.contains("unknown name `count.findings.open`")), "{errs:#?}");
}

#[test]
fn a_flow_too_large_proves_nothing() {
    let r = prove(&changed("name = \"terra-train\"", "name = \"terra-train\"\nmax_states = 500"));
    assert!(broken(&r, "too-large"), "{}", r.render());
    assert!(r.proved.is_empty());
}
