//! Difficulty bands (D-95): which band a lane works for, and how the global slots are shared
//! between the bands. Everything here is pure; the engine feeds it what it measured (which bands
//! have work, which can start, how many sessions each runs). No `[[band]]` table: none of it runs.

use chrono::{DateTime, Duration, Utc};
use kads_core::config::bands::lend_order;
use kads_core::config::ConfigSet;
use kads_core::timeutil::parse_duration;

use crate::world::World;

/// What the engine measured about one band at the start of a tick.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BandProbe {
    /// A lane of the band found a unit it may take.
    pub has_work: bool,
    /// A lane of the band could start that unit now (every gate but the global cap and the band cap).
    pub startable: bool,
}

/// The slots of every band after lending, with who lent what to whom.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Allowance {
    /// Sessions each band may run now: its share, less what it lent, plus what it borrowed.
    pub allow: Vec<usize>,
    /// `lent[from][to]` = slots band `from` lends to band `to`.
    pub lent: Vec<Vec<usize>>,
}

impl Allowance {
    pub fn borrowed(&self, band: usize) -> Vec<(usize, usize)> {
        self.lent.iter().enumerate().filter_map(|(from, row)| (row[band] > 0).then_some((from, row[band]))).collect()
    }

    pub fn lent_by(&self, band: usize) -> Vec<(usize, usize)> {
        self.lent[band].iter().enumerate().filter_map(|(to, &n)| (n > 0).then_some((to, n))).collect()
    }
}

/// Share out the slots. A band that can start nothing (`!startable`: no work, or none of its lanes
/// can start for a real reason) keeps only what it already runs and lends the rest of its share,
/// one slot at a time, to the first band in its lend order that can start something. Capacity moves;
/// a session already running is never touched, so a band's share comes back as sessions finish.
pub fn allowances(
    shares: &[u32],
    running: &[usize],
    probes: &[BandProbe],
    orders: &[Vec<usize>],
    lend: bool,
) -> Allowance {
    let n = shares.len();
    let mut allow: Vec<usize> = shares.iter().map(|&s| s as usize).collect();
    let mut lent = vec![vec![0usize; n]; n];
    if !lend {
        return Allowance { allow, lent };
    }
    for from in 0..n {
        if probes[from].startable {
            continue;
        }
        let spare = allow[from].saturating_sub(running[from]);
        let Some(&to) = orders[from].iter().find(|&&i| probes[i].startable) else {
            continue;
        };
        allow[from] -= spare;
        allow[to] += spare;
        lent[from][to] += spare;
    }
    Allowance { allow, lent }
}

/// The lend order of every band.
pub fn orders(cfg: &ConfigSet) -> Vec<Vec<usize>> {
    (0..cfg.policy.band.len()).map(|i| lend_order(&cfg.policy.band, i)).collect()
}

/// The configured wait before a harder band's lane may take an easier band's unit; None: never.
pub fn takeover_wait(cfg: &ConfigSet) -> Option<Duration> {
    let s = cfg.policy.bands.takeover_after.trim();
    if s.is_empty() {
        return None;
    }
    parse_duration(s).ok()
}

/// Bands whose units a harder band's lane may take now: the band has work, none of its lanes can
/// start, it runs nothing, and none of its enabled lanes has started a session for the whole wait.
/// A lane that never started anything has no evidence of a wait, so it does not count as stuck.
pub fn stuck(cfg: &ConfigSet, w: &World, probes: &[BandProbe], running: &[usize]) -> Vec<bool> {
    let n = probes.len();
    let Some(wait) = takeover_wait(cfg) else {
        return vec![false; n];
    };
    (0..n)
        .map(|i| {
            if !probes[i].has_work || probes[i].startable || running[i] > 0 {
                return false;
            }
            let lanes: Vec<_> = cfg
                .lanes
                .lane
                .iter()
                .filter(|l| l.enabled && cfg.lane_band(l) == Some(i) && !is_exempt(l))
                .collect();
            !lanes.is_empty()
                && lanes.iter().all(|l| {
                    let last: Option<DateTime<Utc>> = w.lane_runtime.get(&l.name).and_then(|(t, _)| *t);
                    last.is_some_and(|t| w.now - t >= wait)
                })
        })
        .collect()
}

/// A banded lane that takes its band's units but is not counted in, or held by, the band's slots
/// (CI fixes and ports: `flags = ["band_exempt"]`). The global cap still applies to it.
pub fn is_exempt(lane: &kads_core::config::Lane) -> bool {
    lane.has_flag("band_exempt")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(has_work: bool, startable: bool) -> BandProbe {
        BandProbe { has_work, startable }
    }
    fn orders3() -> Vec<Vec<usize>> {
        vec![vec![1, 2], vec![2, 0], vec![1, 0]] // bottom, medium, top
    }
    fn run(running: [usize; 3], probes: [BandProbe; 3]) -> Vec<usize> {
        allowances(&[1, 1, 1], &running, &probes, &orders3(), true).allow
    }

    #[test]
    fn every_band_with_work_gets_its_own_share() {
        assert_eq!(run([0, 0, 0], [p(true, true), p(true, true), p(true, true)]), vec![1, 1, 1]);
    }

    #[test]
    fn bottom_empty_lends_to_medium_first() {
        assert_eq!(run([0, 0, 0], [p(false, false), p(true, true), p(true, true)]), vec![0, 2, 1]);
    }

    #[test]
    fn medium_empty_lends_to_top_first() {
        assert_eq!(run([0, 0, 0], [p(true, true), p(false, false), p(true, true)]), vec![1, 0, 2]);
    }

    #[test]
    fn top_empty_lends_to_medium_first() {
        assert_eq!(run([0, 0, 0], [p(true, true), p(true, true), p(false, false)]), vec![1, 2, 0]);
    }

    #[test]
    fn a_band_blocked_for_a_real_reason_lends_too() {
        // top has work but its lanes sit at quota: not startable
        assert_eq!(run([0, 0, 0], [p(true, true), p(true, true), p(true, false)]), vec![1, 2, 0]);
    }

    #[test]
    fn nearest_startable_band_gets_it_when_the_first_choice_cannot_start() {
        // bottom idle, medium blocked, top ready: bottom's slot goes past medium to top
        let a = allowances(&[1, 1, 1], &[0, 0, 0], &[p(false, false), p(true, false), p(true, true)], &orders3(), true);
        assert_eq!(a.allow, vec![0, 0, 3]);
        assert_eq!(a.lent_by(0), vec![(2, 1)]);
        assert_eq!(a.borrowed(2), vec![(0, 1), (1, 1)]);
    }

    #[test]
    fn a_running_session_is_not_lent_and_the_share_returns_without_preempting() {
        // bottom lent its slot, then work returned while medium runs 2: bottom's allowance is back
        // at 1 and medium's falls to 1, but nothing is stopped; medium simply cannot start a third.
        let a = allowances(&[1, 1, 1], &[0, 2, 1], &[p(true, true), p(true, true), p(true, true)], &orders3(), true);
        assert_eq!(a.allow, vec![1, 1, 1]);
        // while the lender still runs its own session, only the unused part is lent
        let b = allowances(&[2, 1, 1], &[1, 0, 0], &[p(false, false), p(true, true), p(true, true)], &orders3(), true);
        assert_eq!(b.allow, vec![1, 2, 1]);
    }

    #[test]
    fn nobody_can_start_nothing_moves() {
        assert_eq!(run([0, 0, 0], [p(false, false); 3]), vec![1, 1, 1]);
    }

    #[test]
    fn lending_off_keeps_every_share() {
        let a = allowances(&[1, 1, 1], &[0, 0, 0], &[p(false, false), p(true, true), p(true, true)], &orders3(), false);
        assert_eq!(a.allow, vec![1, 1, 1]);
    }
}
