//! The build-slot pool (D-66). The three TokenTests are ported from `bunny/test_build_limits.py`
//! with the same inputs. The Python FIFO is replaced by the counter in `TokenPool`; the make FIFO
//! and the real recursive-make tests stay external (TRACEABILITY F-041).

use kads_core::buildpool::{build_env, fallback_jobs, token_target, TokenPool};
use kads_core::config::{from_sources, BuildPoolCfg, ConfigError, ConfigSet};
use std::collections::BTreeMap;
use std::path::Path;

fn load(build_pool: &str) -> Result<ConfigSet, Vec<ConfigError>> {
    let mut sources = BTreeMap::new();
    sources.insert(
        "repo.toml".to_string(),
        format!("[repo]\nname = \"t\"\npath = \"/tmp/t\"\n{build_pool}"),
    );
    from_sources(Path::new("."), &sources)
}

#[test]
fn test_borrowing_never_causes_refill() {
    let mut pool = TokenPool::new();
    pool.update(4, true);
    assert_eq!(pool.borrow(4), 4);
    for _ in 0..50 {
        pool.update(4, false);
    }
    assert_eq!(pool.available(), 0);
    pool.give_back(4);
    assert_eq!(pool.available(), 4);
}

#[test]
fn test_pressure_retires_returning_tokens_and_waits_until_idle_to_grow() {
    let mut pool = TokenPool::new();
    pool.update(4, true);
    pool.borrow(4);
    pool.update(1, false);
    assert_eq!(pool.budget(), 4);
    pool.give_back(4);
    pool.update(1, false);
    assert_eq!(pool.available(), 1);
    pool.update(4, false);
    assert_eq!(pool.available(), 1);
    pool.update(4, true);
    assert_eq!(pool.available(), 4);
}

#[test]
fn test_restart_drains_legacy_surplus_until_idle() {
    let mut pool = TokenPool::with_legacy(25);
    pool.update(4, false);
    assert!(!pool.is_ready());
    assert_eq!(pool.available(), 0);
    pool.give_back(3); // old jobs return more tokens later
    pool.update(4, false);
    assert_eq!(pool.available(), 0);
    pool.update(4, true);
    assert!(pool.is_ready());
    assert_eq!(pool.available(), 4);
}

#[test]
fn a_pool_that_is_not_ready_lends_nothing() {
    let mut pool = TokenPool::with_legacy(3);
    assert_eq!(pool.borrow(2), 0);
    assert_eq!(pool.available(), 3);
}

#[test]
fn the_default_pool_gives_each_build_three_jobs_under_no_pressure() {
    let cfg = BuildPoolCfg::default();
    assert_eq!(token_target(&cfg, 49.0), 4);
    assert_eq!(fallback_jobs(&cfg), 3);
    assert_eq!(build_env(3)["MAKEFLAGS"], "-j3");
    assert_eq!(build_env(3)["CMAKE_BUILD_PARALLEL_LEVEL"], "3");
}

#[test]
fn absent_build_pool_table_is_none_and_loads() {
    let set = load("").expect("config without [build_pool] loads");
    assert!(set.repo.build_pool.is_none());
}

#[test]
fn build_pool_table_loads_with_its_values() {
    let set = load("[build_pool]\ntokens = 4\nmax_builds = 2\nmax_jobs = 6\nmin_free_gb = 4.0\nreserve_gb_per_token = 1.0\nnice = 10\n")
        .expect("valid build_pool loads");
    assert_eq!(set.repo.build_pool, Some(BuildPoolCfg::default()));
}

#[test]
fn build_pool_bounds_are_validation_errors() {
    for (table, needle) in [
        ("max_builds = 0", "max_builds must be at least 1"),
        ("max_builds = 3\nmax_jobs = 2", "max_jobs (2) must be at least max_builds (3)"),
        ("tokens = 5", "tokens (5) must not exceed max_jobs - max_builds (4)"),
        ("reserve_gb_per_token = 0.0", "reserve_gb_per_token must be above zero"),
        ("nice = 20", "nice (20) must be 0 to 19"),
    ] {
        let errs = load(&format!("[build_pool]\n{table}\n")).expect_err("bad bound must be refused");
        assert!(
            errs.iter().any(|e| e.message.contains(needle)),
            "expected '{needle}' in {:?}",
            errs.iter().map(|e| e.message.clone()).collect::<Vec<_>>()
        );
    }
}
