//! The sample instance in `examples/zene/` must load and validate. It is also the `kads init`
//! template, so a silent break here would break new installs.

use std::path::Path;

use kads_core::config::ConfigSet;
use kads_core::model::LaneRole;

#[test]
fn zene_example_loads() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/zene");
    let set = match ConfigSet::load(&dir) {
        Ok(set) => set,
        Err(errs) => {
            for e in &errs {
                eprintln!("{e}");
            }
            panic!("examples/zene failed to load: {} error(s)", errs.len());
        }
    };

    println!("warnings ({}):", set.warnings.len());
    for w in &set.warnings {
        println!("  {w}");
    }

    assert_eq!(set.lanes.lane.len(), 21, "lane count");
    // No roles.toml or pipeline.toml yet: the example runs the embedded classic pipeline (D-26).
    assert!(set.classic_default, "examples/zene must run the classic pipeline");
    assert_eq!(set.pipeline.step.len(), 3, "classic steps");

    // The brief said 6 here, but its own lane list gives 5: duet-features, duet-opus-deepseek,
    // duet-deepseek-haiku, duet-sonnet-deepseek and duet-sonnet-haiku. luna-qa is a review lane.
    let enabled_fix = set.lanes.lane.iter().filter(|l| l.role == LaneRole::Fix && l.enabled).count();
    assert_eq!(enabled_fix, 5, "enabled fix lanes");

    let a = set.lane("duet-sonnet-deepseek").expect("duet-sonnet-deepseek present");
    let b = set.lane("duet-sonnet-haiku").expect("duet-sonnet-haiku present");
    assert_eq!(a.slot_group, "medium");
    assert_eq!(b.slot_group, "medium");
    assert!(!a.holds_slot_in_review, "duet-sonnet-deepseek holds_slot_in_review");
    assert!(!b.holds_slot_in_review, "duet-sonnet-haiku holds_slot_in_review");
}

/// The train confirms a culprit by rerunning its focused command. A pattern that matches no test
/// must fail there, or the reversal would pass by running nothing (ctest exits 0 on no match
/// unless told otherwise).
#[test]
fn zene_example_focused_run_fails_when_no_test_matches() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/zene");
    let set = ConfigSet::load(&dir).unwrap_or_else(|errs| panic!("examples/zene failed to load: {errs:?}"));
    let focused = set.repo.commands.test_focused.as_str();
    assert!(focused.contains("{tests}"), "focused command takes the test pattern: {focused}");
    assert!(focused.contains("--no-tests=error"), "focused command: {focused}");
}

#[test]
fn code_review_example_loads() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/pipelines/code-review");
    let set = match ConfigSet::load(&dir) {
        Ok(set) => set,
        Err(errs) => {
            for e in &errs {
                eprintln!("{e}");
            }
            panic!("examples/pipelines/code-review failed to load: {} error(s)", errs.len());
        }
    };

    println!("warnings ({}):", set.warnings.len());
    for w in &set.warnings {
        println!("  {w}");
    }

    assert!(!set.classic_default, "the code-review example has its own roles and pipeline");
    assert_eq!(set.roles.role.len(), 6, "roles");
    assert_eq!(set.agents.agent.len(), 6, "agents");
    assert_eq!(set.pipeline.step.len(), 6, "steps");
    for role in &set.roles.role {
        let served = set.lanes.lane.iter().any(|l| l.enabled && set.lane_roles(l).contains(&role.name));
        assert!(served, "role {} is served by no enabled lane", role.name);
    }
    // The example's lanes name their roles and carry no runner (DESIGN-ROLES D-39).
    assert!(set.lanes.lane.iter().all(|l| l.runner.is_none()), "every lane of the example has no runner");
}
