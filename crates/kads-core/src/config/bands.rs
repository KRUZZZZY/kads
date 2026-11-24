//! policy.toml `[bands]` and `[[band]]` (D-95): difficulty bands for the fix lanes and the share of
//! the global slots each band gets. With no `[[band]]` table nothing here is read and dispatch is
//! exactly what it was.

use serde::{Deserialize, Serialize};

use crate::records::Unit;

/// `[[band]]`: one difficulty band. The tables are written easiest first; a unit falls in the first
/// band that claims it by `kinds` (`ci` first, D-151), then by `tiers`, then by difficulty (`below`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Band {
    pub name: String,
    /// A unit whose difficulty percentile (`pct`, 0 = easiest) is below this is in the band, unless
    /// an earlier band claimed it. Every band but the last needs one; the last takes the rest.
    #[serde(default)]
    pub below: Option<f64>,
    /// Unit tiers that put a unit in this band whatever its difficulty (a tier is a stronger signal).
    #[serde(default)]
    pub tiers: Vec<String>,
    /// Unit kinds that put a unit in this band: a unit kind name (`port`) or `ci` (a CI regression).
    #[serde(default)]
    pub kinds: Vec<String>,
    /// Fix sessions this band is entitled to run at once when every band has work.
    #[serde(default = "one")]
    pub share: u32,
    /// Bands this one lends its unused share to, nearest first. Empty: the nearest band first (a tie
    /// goes to the harder band), then the next.
    #[serde(default)]
    pub lend_to: Vec<String>,
}

fn one() -> u32 {
    1
}

/// `[bands]`: how the bands behave together.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct BandsCfg {
    /// The band of a unit no band claims (no tier, no difficulty). Empty: the middle band.
    pub default: String,
    /// A band with no work, or none its lanes can start, lends its unused share (D-95).
    pub lend: bool,
    /// A lane of a harder band may take a unit of an easier band once the easier band has had work
    /// and no way to start for this long ("30m"). Empty: never.
    pub takeover_after: String,
}

impl Default for BandsCfg {
    fn default() -> Self {
        BandsCfg { default: String::new(), lend: true, takeover_after: String::new() }
    }
}

/// Where a unit goes: the band index in `[[band]]` order (easiest first), and which signal decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BandBy {
    Kind,
    Tier,
    Difficulty,
    Default,
}

impl BandBy {
    pub fn as_str(self) -> &'static str {
        match self {
            BandBy::Kind => "kind",
            BandBy::Tier => "tier",
            BandBy::Difficulty => "difficulty",
            BandBy::Default => "default",
        }
    }
}

/// The band a unit belongs to. `bands` must be non-empty. Pure: only the unit's own fields are read.
///
/// A CI regression goes to the band whose `kinds` name `ci` before any band that names its unit kind
/// (D-151): a CI fix's port is a `port` unit with `ci` set, and it belongs with the CI work, not in
/// the band that holds ordinary ports.
pub fn assign(bands: &[Band], default: &str, u: &Unit) -> (usize, BandBy) {
    if u.ci {
        if let Some(i) = bands.iter().position(|b| b.kinds.iter().any(|k| k == "ci")) {
            return (i, BandBy::Kind);
        }
    }
    for (i, b) in bands.iter().enumerate() {
        if b.kinds.iter().any(|k| k == u.kind.as_str()) {
            return (i, BandBy::Kind);
        }
    }
    if let Some(t) = u.tier.as_deref() {
        if let Some(i) = bands.iter().position(|b| b.tiers.iter().any(|x| x == t)) {
            return (i, BandBy::Tier);
        }
    }
    if let Some(p) = u.pct {
        let last = bands.len() - 1;
        let i = bands.iter().position(|b| b.below.is_some_and(|c| p < c)).unwrap_or(last);
        return (i, BandBy::Difficulty);
    }
    (default_index(bands, default), BandBy::Default)
}

/// Index of the default band: the named one, else the middle band.
pub fn default_index(bands: &[Band], default: &str) -> usize {
    bands.iter().position(|b| b.name == default).unwrap_or(bands.len() / 2)
}

/// The order band `from` offers its spare share in: its `lend_to` list when written, else nearest
/// first with a tie going to the harder (later) band.
pub fn lend_order(bands: &[Band], from: usize) -> Vec<usize> {
    let named: Vec<usize> =
        bands[from].lend_to.iter().filter_map(|n| bands.iter().position(|b| &b.name == n)).filter(|&i| i != from).collect();
    if !named.is_empty() {
        return named;
    }
    let mut order: Vec<usize> = (0..bands.len()).filter(|&i| i != from).collect();
    order.sort_by_key(|&i| (i.abs_diff(from), std::cmp::Reverse(i)));
    order
}
