//! Memory-budget admission (WP-A, D-135): what each session is expected to use at its peak (its
//! reserve), and how much the sessions slice and the host can hold. Pure: the engine passes the
//! world, the config and the starts it has planned this tick.
//!
//! The rule: `Σ reserve(running) + Σ reserve(planned) + reserve(new) <= budget`, where
//! `budget = min(slice MemoryHigh − build pool − train (while one runs),
//!               MemAvailable − floor + resident)`.
//! `resident` is the part of the running sessions' reserves they already hold (the slice's
//! anonymous memory, at most their reserves; page cache is left out, `MemAvailable` counts it as
//! available): `MemAvailable` already excludes it, so counting it
//! twice would refuse a session the host has room for. With the slice's use unreadable it is 0 (the
//! stricter reading). The host bound alone is the design's `MemAvailable − floor` plus that.

use kads_core::config::lanes::Lane;
use kads_core::config::ConfigSet;
use kads_core::model::LaneRole;
use kads_core::records::SessionRecord;

use crate::position::lane_role;
use crate::world::World;

/// A session's memory reserve and where it came from.
#[derive(Debug, Clone, PartialEq)]
pub struct Reserve {
    pub gb: f64,
    /// "p95 of 7 peaks of lane x", "p95 of 4 peaks of model m (fix)", "default fix 1.5 + 2 subagents x 0.5".
    pub source: String,
}

/// Nearest-rank percentile of `v` (non-empty), `p` in (0, 100].
pub fn percentile(v: &[f64], p: f64) -> f64 {
    let mut s: Vec<f64> = v.to_vec();
    s.sort_by(f64::total_cmp);
    let rank = ((p / 100.0) * s.len() as f64).ceil() as usize;
    s[rank.clamp(1, s.len()) - 1]
}

/// The reserve of a session of `lane_name` running `model` in `role`. `subagents` is the number of
/// subagents its lane declares (added only to a default: a learned peak already holds them).
pub fn reserve_for(cfg: &ConfigSet, w: &World, lane_name: &str, model: Option<&str>, role: LaneRole, subagents: usize) -> Reserve {
    let a = &cfg.policy.admission;
    if a.learn {
        let since = w.now - chrono::Duration::days(i64::from(a.learn_days));
        let recent = || w.mem_peaks.iter().filter(move |p| p.started >= since && p.started <= w.now);
        let lane: Vec<f64> = recent().filter(|p| p.lane == lane_name).map(|p| p.peak_gb).collect();
        if lane.len() >= a.min_samples as usize {
            return Reserve {
                gb: percentile(&lane, a.percentile),
                source: format!("p{} of {} peaks of lane {lane_name}", fmt_pct(a.percentile), lane.len()),
            };
        }
        if let Some(m) = model {
            let by_model: Vec<f64> = recent().filter(|p| p.model == m && p.role == role).map(|p| p.peak_gb).collect();
            if by_model.len() >= a.min_samples as usize {
                return Reserve {
                    gb: percentile(&by_model, a.percentile),
                    source: format!("p{} of {} {role} peaks of model {m}", fmt_pct(a.percentile), by_model.len()),
                };
            }
        }
    }
    let (base, what) = if role == LaneRole::Review { (a.review_gb, "review") } else { (a.fix_gb, "fix") };
    if subagents == 0 || a.subagent_gb == 0.0 {
        return Reserve { gb: base, source: format!("default {what} {}", gb(base)) };
    }
    Reserve {
        gb: base + subagents as f64 * a.subagent_gb,
        source: format!("default {what} {} + {subagents} subagent(s) x {}", gb(base), gb(a.subagent_gb)),
    }
}

/// The driver model a lane's sessions record (the first model it runs).
fn lane_model(cfg: &ConfigSet, lane: &Lane) -> Option<String> {
    cfg.lane_models(lane).into_iter().next().map(|(_, m, _)| m)
}

/// The reserve of a new session of `lane`.
pub fn lane_reserve(cfg: &ConfigSet, w: &World, lane: &Lane) -> Reserve {
    let model = lane_model(cfg, lane);
    reserve_for(cfg, w, &lane.name, model.as_deref(), lane_role(cfg, lane), lane.subagent.len())
}

/// The reserve of a running session: by its lane when the lane still exists, else by what it recorded.
pub fn session_reserve(cfg: &ConfigSet, w: &World, s: &SessionRecord) -> Reserve {
    match cfg.lane(&s.lane) {
        Some(lane) => reserve_for(cfg, w, &s.lane, Some(&s.model), lane_role(cfg, lane), lane.subagent.len()),
        None => reserve_for(cfg, w, &s.lane, Some(&s.model), s.role, 0),
    }
}

/// The memory budget at one point of a tick.
#[derive(Debug, Clone, PartialEq)]
pub struct Budget {
    pub slice_high_gb: Option<f64>,
    /// `slice_high_gb` came from `[admission] slice_high_gb` (else from the cgroup or systemd).
    pub slice_high_configured: bool,
    pub build_pool_gb: f64,
    /// The train reserve applied now (0 when no train runs). Taken from the host bound only: the
    /// train builds in the supervisor's own cgroup (kads-zene.service), never in kads-sessions.slice,
    /// so it does not count against the slice's MemoryHigh (D-142).
    pub train_gb: f64,
    /// `slice_high − build_pool`; None when the slice limit is unknown.
    pub cgroup_gb: Option<f64>,
    pub ram_avail_gb: Option<f64>,
    pub floor_gb: f64,
    pub gaming: bool,
    pub slice_anon_gb: Option<f64>,
    /// The running sessions' reserves they already hold: min(Σ reserve(running), slice current).
    pub resident_gb: f64,
    /// `MemAvailable − floor − train + resident`; None when MemAvailable is unknown.
    pub host_gb: Option<f64>,
    /// min of the two bounds; None when MemAvailable is unknown (admission fails closed).
    pub budget_gb: Option<f64>,
    /// Σ reserve of the sessions running now.
    pub running_gb: f64,
    pub running: usize,
    /// Σ reserve of the starts planned earlier in this tick.
    pub planned_gb: f64,
    pub planned: usize,
}

impl Budget {
    /// What is left for new sessions: budget − running − planned.
    pub fn headroom_gb(&self) -> Option<f64> {
        self.budget_gb.map(|b| b - self.running_gb - self.planned_gb)
    }

    /// `min(slice 16.0 − build pool 9.0 = 7.0, MemAvailable 22.0 − floor 6.0 − train 6.0 + resident 4.5 = 14.5) = 7.0 GB`.
    pub fn math(&self) -> String {
        let cg = match (self.slice_high_gb, self.cgroup_gb) {
            (Some(h), Some(c)) => format!(
                "slice MemoryHigh {}{} − build pool {} = {}",
                gb(h),
                if self.slice_high_configured { " (configured)" } else { "" },
                gb(self.build_pool_gb),
                gb(c)
            ),
            _ => "slice MemoryHigh unknown (host bound only)".to_string(),
        };
        let floor = if self.gaming { format!("gaming floor {}", gb(self.floor_gb)) } else { format!("floor {}", gb(self.floor_gb)) };
        let host = match (self.ram_avail_gb, self.host_gb) {
            (Some(a), Some(h)) => {
                let train = if self.train_gb > 0.0 { format!(" − train {}", gb(self.train_gb)) } else { String::new() };
                format!("MemAvailable {} − {floor}{train} + resident {} = {}", gb(a), gb(self.resident_gb), gb(h))
            }
            _ => "MemAvailable unreadable".to_string(),
        };
        match self.budget_gb {
            Some(b) => format!("min({cg}, {host}) = {}", gb(b)),
            None => format!("no budget: {host} (fails closed)"),
        }
    }
}

/// The budget with `planned` (lane, reserve) starts already taken this tick.
pub fn budget(cfg: &ConfigSet, w: &World, planned: &[f64]) -> Budget {
    let a = &cfg.policy.admission;
    let res = &cfg.repo.resources;
    let (slice_high_gb, slice_high_configured) =
        if a.slice_high_gb > 0.0 { (Some(a.slice_high_gb), true) } else { (w.resources.slice_high_gb, false) };
    let train_gb = if w.build_trains > 0 { a.train_gb } else { 0.0 };
    let cgroup_gb = slice_high_gb.map(|h| h - a.build_pool_gb);
    let gaming = w.resources.gaming;
    let floor_gb = if gaming {
        a.ram_floor_gaming_gb.unwrap_or(res.ram_floor_gaming_gb)
    } else {
        a.ram_floor_gb.unwrap_or(res.ram_floor_gb)
    };
    let running_gb: f64 = w.running.iter().map(|s| session_reserve(cfg, w, s).gb).sum();
    let resident_gb = w.resources.slice_anon_gb.map_or(0.0, |c| c.min(running_gb).max(0.0));
    let host_gb = w.resources.ram_avail_gb.map(|av| av - floor_gb - train_gb + resident_gb);
    let budget_gb = host_gb.map(|h| cgroup_gb.map_or(h, |c| c.min(h)));
    Budget {
        slice_high_gb,
        slice_high_configured,
        build_pool_gb: a.build_pool_gb,
        train_gb,
        cgroup_gb,
        ram_avail_gb: w.resources.ram_avail_gb,
        floor_gb,
        gaming,
        slice_anon_gb: w.resources.slice_anon_gb,
        resident_gb,
        host_gb,
        budget_gb,
        running_gb,
        running: w.running.len(),
        // `+ 0.0`: an empty f64 sum is -0.0, which would print as "-0.0 GB".
        planned_gb: planned.iter().sum::<f64>() + 0.0,
        planned: planned.len(),
    }
}

/// The disk reserve of one session of a lane of `role` (`needs.disk_gb` when set above 0).
pub fn disk_reserve(cfg: &ConfigSet, lane: Option<&Lane>, role: LaneRole) -> f64 {
    let a = &cfg.policy.admission;
    match lane {
        Some(l) if l.needs.disk_gb > 0.0 => l.needs.disk_gb,
        _ if role == LaneRole::Review => a.disk_review_gb,
        _ => a.disk_fix_gb,
    }
}

/// The disk floor admission keeps.
pub fn disk_floor(cfg: &ConfigSet) -> f64 {
    cfg.policy.admission.disk_floor_gb.unwrap_or(cfg.repo.resources.disk_floor_gb)
}

/// The fix-session ceiling: `[admission] ceiling` while admission is on and it is set, else
/// `[global] max_concurrent`.
pub fn fix_ceiling(cfg: &ConfigSet) -> u32 {
    let a = &cfg.policy.admission;
    if a.enabled && a.ceiling > 0 {
        a.ceiling
    } else {
        cfg.policy.global.max_concurrent
    }
}

/// How many more sessions of `each` GB fit in `headroom` GB.
pub fn fits(headroom: f64, each: f64) -> usize {
    if each <= 0.0 || headroom < each {
        return 0;
    }
    (headroom / each + 1e-9).floor() as usize
}

/// `1.5 GB`; two decimals for a value set in hundredths (`0.25 GB`, `1.75 GB`), one for a measured one.
pub fn gb(v: f64) -> String {
    let exact = |x: f64| ((x).round() - x).abs() < 1e-6;
    if !exact(v * 10.0) && exact(v * 100.0) {
        format!("{v:.2} GB")
    } else {
        format!("{v:.1} GB")
    }
}

fn fmt_pct(p: f64) -> String {
    if p.fract() == 0.0 {
        format!("{p:.0}")
    } else {
        format!("{p}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nearest_rank_percentile() {
        let v = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0];
        assert_eq!(percentile(&v, 95.0), 10.0);
        assert_eq!(percentile(&v, 50.0), 5.0);
        assert_eq!(percentile(&[2.3, 1.5, 1.7], 95.0), 2.3);
        assert_eq!(percentile(&[4.0], 1.0), 4.0);
    }

    #[test]
    fn sizes_keep_a_second_decimal_only_when_needed() {
        assert_eq!(gb(1.5), "1.5 GB");
        assert_eq!(gb(0.25), "0.25 GB");
        assert_eq!(gb(7.0), "7.0 GB");
        assert_eq!(gb(17.6034), "17.6 GB");
    }

    #[test]
    fn fits_counts_whole_sessions() {
        assert_eq!(fits(7.0, 1.5), 4);
        assert_eq!(fits(1.4, 1.5), 0);
        assert_eq!(fits(3.0, 1.5), 2);
        assert_eq!(fits(-1.0, 1.5), 0);
    }
}
