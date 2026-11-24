//! D-163 / D-164 config keys: defaults, and finite non-negative values only.

use kads_core::config::{from_sources, ConfigError, ConfigSet};
use std::collections::BTreeMap;
use std::path::Path;

fn load(extra: &str) -> Result<ConfigSet, Vec<ConfigError>> {
    let mut sources = BTreeMap::new();
    sources.insert("repo.toml".to_string(), format!("[repo]\nname = \"t\"\npath = \"/tmp/t\"\n{extra}"));
    from_sources(Path::new("."), &sources)
}

fn rejected(extra: &str, needle: &str) {
    let errs = load(extra).expect_err(extra);
    assert!(errs.iter().any(|e| format!("{e:?}").contains(needle)), "{needle} not in {errs:?}");
}

#[test]
fn btrfs_floors_and_runs_keep_days_default_and_validate() {
    let set = load("").unwrap();
    assert_eq!(set.repo.resources.btrfs_metadata_floor_gb, 2.0);
    assert_eq!(set.repo.resources.btrfs_unallocated_floor_gb, 5.0);
    assert_eq!(set.repo.worktree_gc.runs_keep_days, 14.0);
    let off = load("[resources]\nbtrfs_metadata_floor_gb = 0.0\nbtrfs_unallocated_floor_gb = 0\n\n[worktree_gc]\nruns_keep_days = 0.0\n").unwrap();
    assert_eq!(off.repo.resources.btrfs_unallocated_floor_gb, 0.0);
    rejected("[resources]\nbtrfs_metadata_floor_gb = -1.0\n", "resources.btrfs_metadata_floor_gb");
    rejected("[resources]\nbtrfs_unallocated_floor_gb = nan\n", "resources.btrfs_unallocated_floor_gb");
    rejected("[worktree_gc]\nruns_keep_days = -3.0\n", "worktree_gc.runs_keep_days");
}
