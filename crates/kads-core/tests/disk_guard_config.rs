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

/// D-176: the network gate is on by default with two probe hosts; hosts must be `host:port`, the
/// interval at least 10 s, and an empty host list is refused unless the gate is off.
#[test]
fn network_probe_defaults_and_validates() {
    let set = load("").unwrap();
    let r = &set.repo.resources;
    assert!(r.network_gate);
    assert_eq!(r.network_probe_hosts, vec!["api.anthropic.com:443".to_string(), "api.openai.com:443".to_string()]);
    assert_eq!(r.network_probe_every_s, 60);
    assert!(load("[resources]\nnetwork_gate = false\nnetwork_probe_hosts = []\n").is_ok());
    assert!(load("[resources]\nnetwork_probe_hosts = [\"1.1.1.1:443\", \"example.org:80\"]\n").is_ok());
    rejected("[resources]\nnetwork_probe_hosts = []\n", "network_probe_hosts is empty");
    rejected("[resources]\nnetwork_probe_hosts = [\"api.anthropic.com\"]\n", "'api.anthropic.com' is not host:port");
    rejected("[resources]\nnetwork_probe_hosts = [\"x:0\"]\n", "'x:0' is not host:port");
    rejected("[resources]\nnetwork_probe_every_s = 5\n", "network_probe_every_s must be at least 10");
}
