//! Fixer autoscaling: shrink the fixer slot count as the unit backlog grows.

use kads_core::config::quotas::AutoscaleCfg;

/// 1.0 normally; 0.5 from `backlog_slow`; 0.0 from `backlog_hold`. Always 1.0 when disabled.
pub fn fixer_factor(backlog: u32, cfg: &AutoscaleCfg) -> f64 {
    if !cfg.enabled {
        return 1.0;
    }
    if backlog >= cfg.backlog_hold {
        0.0
    } else if backlog >= cfg.backlog_slow {
        0.5
    } else {
        1.0
    }
}

/// `cap` scaled by `factor`, floored, but never below 1 while `cap` and `factor` are both non-zero.
pub fn scale(cap: u32, factor: f64) -> u32 {
    if cap == 0 || factor.is_nan() || factor <= 0.0 {
        return 0;
    }
    let scaled = (f64::from(cap) * factor).floor() as u32;
    scaled.max(1)
}
