//! policy.toml `[admission]` (WP-A, D-135): admit a session by a memory budget instead of a fixed
//! count. Off by default; with the table absent or `enabled = false` dispatch is what it was.
//!
//! A session is admitted when the reserves of the sessions already running, plus its own, fit under
//! both the sessions slice's `MemoryHigh` (less the build pool and, while a train runs, the train)
//! and the host's `MemAvailable` (less a floor); when memory pressure is low; and when the disk keeps
//! its floor after every running session's disk reserve. `[global] max_concurrent` (or `ceiling`)
//! is then only a safety ceiling.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct AdmissionCfg {
    /// Admit by the memory, pressure and disk budget below (and the per-account caps, band floors
    /// and outside ceiling). Off: the fixed caps and the instantaneous `ram_floor` / `disk_floor`
    /// gates, as before.
    pub enabled: bool,
    /// Safety ceiling on fix sessions while admission is on. 0: `[global] max_concurrent`.
    pub ceiling: u32,
    /// RAM, in GB, `MemAvailable` must keep. Unset: repo.toml `[resources] ram_floor_gb`.
    pub ram_floor_gb: Option<f64>,
    /// The same while a gaming session is active. Unset: `[resources] ram_floor_gaming_gb`.
    pub ram_floor_gaming_gb: Option<f64>,
    /// Free disk, in GB, that must remain after every session's disk reserve. Unset:
    /// `[resources] disk_floor_gb`.
    pub disk_floor_gb: Option<f64>,
    /// Memory reserve of a fix (work) session with no learned peak, in GB.
    pub fix_gb: f64,
    /// Memory reserve of a review session with no learned peak, in GB.
    pub review_gb: f64,
    /// Added to a default reserve per `[[lane.subagent]]` of the lane (a learned peak already holds
    /// the subagents: they run in the session's unit).
    pub subagent_gb: f64,
    /// Learn reserves from `sessions.memory_peak`: the `percentile` of the lane's peaks, else of
    /// its driver model's peaks in the same role, once `min_samples` exist within `learn_days`.
    pub learn: bool,
    pub percentile: f64,
    pub min_samples: u32,
    pub learn_days: u32,
    /// Memory held back inside the slice for the machine build pool (zene-jobserver), in GB.
    pub build_pool_gb: f64,
    /// Memory held back while a merge train runs, in GB.
    pub train_gb: f64,
    /// The sessions slice's `MemoryHigh`, in GB. 0: read it from the cgroup of `[sessions] slice`
    /// (or `systemctl --user show`); when it cannot be read only the host bound applies.
    pub slice_high_gb: f64,
    /// Refuse new sessions while `/proc/pressure/memory` `some avg60` is at or above this percent.
    /// 0: off. An unreadable PSI file does not refuse (the RAM bounds still hold).
    pub psi_some_avg60_pct: f64,
    /// Disk reserve of a fix session, in GB (a lane's `needs.disk_gb`, when above 0, wins).
    pub disk_fix_gb: f64,
    /// Disk reserve of a review session, in GB.
    pub disk_review_gb: f64,
    /// Sessions running at once per account (all roles). An account not listed has no cap.
    pub account_caps: BTreeMap<String, u32>,
    /// Slots each band keeps while it has startable work (D-136): another band's start must leave
    /// room for them. 0: no floor.
    pub band_floor: u32,
    /// Review sessions kept room for while a review lane has work it can start. 0: none.
    pub review_floor: u32,
    /// Sessions at once of the band-exempt (`band_exempt`) lanes of one lane kind (CI fixes,
    /// ports). 0: no ceiling.
    pub outside_ceiling: u32,
}

impl Default for AdmissionCfg {
    fn default() -> Self {
        AdmissionCfg {
            enabled: false,
            ceiling: 0,
            ram_floor_gb: None,
            ram_floor_gaming_gb: None,
            disk_floor_gb: None,
            fix_gb: 1.5,
            review_gb: 0.7,
            subagent_gb: 0.5,
            learn: true,
            percentile: 95.0,
            min_samples: 3,
            learn_days: 14,
            build_pool_gb: 9.0,
            train_gb: 6.0,
            slice_high_gb: 0.0,
            psi_some_avg60_pct: 5.0,
            disk_fix_gb: 3.0,
            disk_review_gb: 1.0,
            account_caps: BTreeMap::new(),
            band_floor: 1,
            review_floor: 1,
            outside_ceiling: 1,
        }
    }
}

impl AdmissionCfg {
    /// Problems with the table, each as (key, message).
    pub fn problems(&self) -> Vec<(&'static str, String)> {
        let mut out = Vec::new();
        let non_neg = |v: f64| v.is_finite() && v >= 0.0;
        let opt = |v: Option<f64>| v.is_none_or(non_neg);
        let checks: [(&'static str, bool); 13] = [
            ("ram_floor_gb", opt(self.ram_floor_gb)),
            ("ram_floor_gaming_gb", opt(self.ram_floor_gaming_gb)),
            ("disk_floor_gb", opt(self.disk_floor_gb)),
            ("fix_gb", non_neg(self.fix_gb) && self.fix_gb > 0.0),
            ("review_gb", non_neg(self.review_gb) && self.review_gb > 0.0),
            ("subagent_gb", non_neg(self.subagent_gb)),
            ("build_pool_gb", non_neg(self.build_pool_gb)),
            ("train_gb", non_neg(self.train_gb)),
            ("slice_high_gb", non_neg(self.slice_high_gb)),
            ("psi_some_avg60_pct", non_neg(self.psi_some_avg60_pct) && self.psi_some_avg60_pct <= 100.0),
            ("disk_fix_gb", non_neg(self.disk_fix_gb)),
            ("disk_review_gb", non_neg(self.disk_review_gb)),
            ("percentile", self.percentile > 0.0 && self.percentile <= 100.0),
        ];
        for (key, ok) in checks {
            if !ok {
                out.push((key, format!("admission: {key} is out of range (sizes are GB >= 0, reserves > 0, percent in (0, 100])")));
            }
        }
        if self.min_samples == 0 {
            out.push(("min_samples", "admission: min_samples must be at least 1".to_string()));
        }
        if self.learn_days == 0 {
            out.push(("learn_days", "admission: learn_days must be at least 1".to_string()));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::parse_file;

    #[derive(Deserialize)]
    struct Doc {
        admission: AdmissionCfg,
    }

    #[test]
    fn defaults_are_off_and_valid() {
        let d = AdmissionCfg::default();
        assert!(!d.enabled);
        assert!(d.problems().is_empty());
        assert_eq!((d.fix_gb, d.review_gb, d.band_floor, d.outside_ceiling), (1.5, 0.7, 1, 1));
    }

    #[test]
    fn a_table_reads_and_bad_values_are_named() {
        let d: Doc = parse_file(
            "policy.toml",
            "[admission]\nenabled = true\nfix_gb = 0\npercentile = 120\naccount_caps = { personal = 4, work = 3 }\n",
        )
        .unwrap();
        assert!(d.admission.enabled);
        assert_eq!(d.admission.account_caps.get("work"), Some(&3));
        let keys: Vec<&str> = d.admission.problems().iter().map(|p| p.0).collect();
        assert_eq!(keys, vec!["fix_gb", "percentile"]);
    }
}
