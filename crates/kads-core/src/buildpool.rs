//! The build-slot pool (D-66): the pure token arithmetic of the Python `bunny/jobserver.py`.
//!
//! A build runs with one implicit job plus any tokens it borrows from the pool. The pool holds the
//! tokens that no running build holds, so `in_pool` plays the part of the make FIFO. Under memory
//! pressure the pool retires tokens as they come back, and it grows back only while no build runs.
//! After a restart, tokens left by builds that predate the pool are drained until the pool is idle.
//!
//! This is a model. KADS does not create a make FIFO and does not run make, so nothing outside
//! this process draws from the pool. The FIFO jobserver itself stays external (TRACEABILITY F-041).

use std::collections::BTreeMap;

use crate::config::BuildPoolCfg;

/// Tokens the pool should hold given the memory available now (the Python `target` formula):
/// `tokens` minus one token per `reserve_gb_per_token` of shortfall below `min_free_gb`.
pub fn token_target(cfg: &BuildPoolCfg, mem_available_gb: f64) -> u32 {
    let short = (cfg.min_free_gb - mem_available_gb).max(0.0);
    let retire = (short / cfg.reserve_gb_per_token).ceil() as u32;
    cfg.tokens.saturating_sub(retire)
}

/// Jobs per build when the pool is not used: `max_jobs / max_builds`, never below one. This is the
/// Python no-server fallback (build_guard.py), so `max_jobs` 6 and `max_builds` 2 give 3.
pub fn fallback_jobs(cfg: &BuildPoolCfg) -> u32 {
    (cfg.max_jobs / cfg.max_builds.max(1)).max(1)
}

/// The make environment a build session gets for `jobs` parallel jobs.
pub fn build_env(jobs: u32) -> BTreeMap<String, String> {
    BTreeMap::from([
        ("MAKEFLAGS".to_string(), format!("-j{jobs}")),
        ("CMAKE_BUILD_PARALLEL_LEVEL".to_string(), jobs.to_string()),
    ])
}

/// The token pool. `budget` is the number of tokens the pool currently owns (in the pool or on
/// loan); `in_pool` is how many are free to lend now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenPool {
    in_pool: u32,
    budget: u32,
    ready: bool,
}

impl Default for TokenPool {
    fn default() -> Self {
        Self::new()
    }
}

impl TokenPool {
    /// An empty pool that is not ready. It becomes ready at the first idle update.
    pub fn new() -> Self {
        TokenPool { in_pool: 0, budget: 0, ready: false }
    }

    /// A pool that starts with `surplus` tokens left by builds from before a restart. Not ready.
    pub fn with_legacy(surplus: u32) -> Self {
        TokenPool { in_pool: surplus, budget: 0, ready: false }
    }

    /// One pass of the Python `TokenPool.update`. `idle` means no build is running.
    pub fn update(&mut self, target: u32, idle: bool) {
        if idle {
            // Every token is back. Drop whatever is there and seed the target.
            self.in_pool = target;
            self.budget = target;
            self.ready = true;
        } else if !self.ready {
            // Builds from before the restart may hold any number of tokens. Drain what is returned.
            self.in_pool = 0;
        } else if target < self.budget {
            // Pressure: retire returning tokens, never more than the excess.
            let retire = self.in_pool.min(self.budget - target);
            self.in_pool -= retire;
            self.budget -= retire;
        }
    }

    /// Lend up to `want` tokens to a build. Nothing is lent until the pool is ready.
    pub fn borrow(&mut self, want: u32) -> u32 {
        if !self.ready {
            return 0;
        }
        let lent = self.in_pool.min(want);
        self.in_pool -= lent;
        lent
    }

    /// A build hands `n` tokens back. They are only counted again; `update` decides whether they stay.
    pub fn give_back(&mut self, n: u32) {
        self.in_pool += n;
    }

    /// Tokens free to lend now.
    pub fn available(&self) -> u32 {
        self.in_pool
    }

    /// Tokens the pool owns, lent or free.
    pub fn budget(&self) -> u32 {
        self.budget
    }

    pub fn is_ready(&self) -> bool {
        self.ready
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_retires_one_token_per_gb_of_shortfall() {
        let cfg = BuildPoolCfg::default();
        assert_eq!(token_target(&cfg, 10.0), 4);
        assert_eq!(token_target(&cfg, 3.0), 3);
        assert_eq!(token_target(&cfg, 0.5), 0);
        assert_eq!(fallback_jobs(&cfg), 3);
        assert_eq!(build_env(3)["MAKEFLAGS"], "-j3");
        assert_eq!(build_env(3)["CMAKE_BUILD_PARALLEL_LEVEL"], "3");
    }
}
