//! `[train] full_build_command` (D-103): absent is empty (the train's build step runs
//! `[commands] build` as before), and a set value loads verbatim with `{jobs}` unreplaced.

use kads_core::config::{from_sources, ConfigError, ConfigSet};
use std::collections::BTreeMap;
use std::path::Path;

fn load(train: &str) -> Result<ConfigSet, Vec<ConfigError>> {
    let mut sources = BTreeMap::new();
    sources.insert("repo.toml".to_string(), format!("[repo]\nname = \"t\"\npath = \"/tmp/t\"\n[train]\n{train}"));
    from_sources(Path::new("."), &sources)
}

#[test]
fn absent_means_empty() {
    let set = load("max_reverts = 6\n").unwrap();
    assert_eq!(set.repo.train.full_build_command, "");
    assert_eq!(kads_core::config::repo::TrainCfg::default().full_build_command, "");
}

#[test]
fn a_set_value_loads_verbatim() {
    let set = load("full_build_command = \"cmake --build build -j{jobs}\"\n").unwrap();
    assert_eq!(set.repo.train.full_build_command, "cmake --build build -j{jobs}");
}
