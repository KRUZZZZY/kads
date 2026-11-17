//! The tiers.toml suggestion rule of `kads stats` (DESIGN-ROLES §10.6): suggestions only, with n.

use std::collections::BTreeMap;

use kads_stages::analytics::{suggestions, TierRounds};

fn cuts(pairs: &[(&str, f64)]) -> BTreeMap<String, f64> {
    pairs.iter().map(|(t, b)| (t.to_string(), *b)).collect()
}

fn row(tier: &str, n: usize, mean: Option<f64>) -> TierRounds {
    TierRounds { tier: tier.to_string(), n, mean_rounds: mean }
}

#[test]
fn a_tier_above_one_and_a_half_rounds_moves_its_cut_down_by_005() {
    let out = suggestions(&[row("bug-easy", 4, Some(1.8))], &cuts(&[("bug-easy", 0.34)]));
    assert_eq!(out.len(), 1, "{out:?}");
    assert_eq!(out[0].suggested_below, 0.29);
    assert!(out[0].text.contains("n=4"), "{}", out[0].text);
    assert!(out[0].text.contains("suggestion only"), "{}", out[0].text);
}

#[test]
fn a_tier_under_one_point_one_with_ten_units_moves_its_cut_up() {
    let out = suggestions(&[row("bug-medium", 10, Some(1.0))], &cuts(&[("bug-medium", 0.67)]));
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].suggested_below, 0.72);
    assert!(out[0].text.contains("(up)"), "{}", out[0].text);
}

#[test]
fn a_fast_tier_with_fewer_than_ten_units_gets_no_suggestion() {
    assert!(suggestions(&[row("bug-medium", 9, Some(1.0))], &cuts(&[("bug-medium", 0.67)])).is_empty());
}

#[test]
fn the_middle_band_gets_no_suggestion_and_neither_does_a_tier_without_a_cut_or_a_mean() {
    assert!(suggestions(&[row("bug-easy", 30, Some(1.3))], &cuts(&[("bug-easy", 0.34)])).is_empty());
    assert!(suggestions(&[row("bug-easy", 30, None)], &cuts(&[("bug-easy", 0.34)])).is_empty());
    assert!(suggestions(&[row("bug-easy", 30, Some(2.0))], &cuts(&[])).is_empty());
}
