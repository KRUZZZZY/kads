//! `[train.handoff]` configure options (D-70): `configure_args` inline, or the legacy `configure_file`,
//! never both, and every inline entry is a `-D` option.

use kads_core::config::{from_sources, ConfigError, ConfigSet};
use std::collections::BTreeMap;
use std::path::Path;

fn load(handoff: &str) -> Result<ConfigSet, Vec<ConfigError>> {
    let mut sources = BTreeMap::new();
    sources.insert(
        "repo.toml".to_string(),
        format!("[repo]\nname = \"t\"\npath = \"/tmp/t\"\n[train.handoff]\n{handoff}"),
    );
    from_sources(Path::new("."), &sources)
}

#[test]
fn inline_args_load_in_order_and_absent_means_empty() {
    let set = load("configure_args = [\"-DWANT_QT6=ON\", \"-DCMAKE_BUILD_TYPE:STRING=RelWithDebInfo\"]\n").unwrap();
    assert_eq!(
        set.repo.train.handoff.configure_args,
        vec!["-DWANT_QT6=ON".to_string(), "-DCMAKE_BUILD_TYPE:STRING=RelWithDebInfo".to_string()]
    );
    let none = load("enabled = false\n").unwrap();
    assert!(none.repo.train.handoff.configure_args.is_empty());
    assert!(none.repo.train.handoff.configure_file.is_empty());
}

#[test]
fn configure_file_alone_still_loads() {
    let set = load("configure_file = \"/x/FIX-CMAKE-ARGS\"\n").unwrap();
    assert_eq!(set.repo.train.handoff.configure_file, "/x/FIX-CMAKE-ARGS");
    assert!(set.repo.train.handoff.configure_args.is_empty());
}

#[test]
fn configure_file_and_configure_args_together_are_refused() {
    let errs = load("configure_file = \"/x/FIX-CMAKE-ARGS\"\nconfigure_args = [\"-DWANT_QT6=ON\"]\n").unwrap_err();
    assert!(
        errs.iter().any(|e| e.message.contains("set configure_file or configure_args, not both")),
        "errors: {errs:?}"
    );
}

#[test]
fn an_inline_entry_that_is_not_a_d_option_is_refused() {
    let errs = load("configure_args = [\"-DWANT_QT6=ON\", \"--build\"]\n").unwrap_err();
    assert!(
        errs.iter().any(|e| e.message.contains("'--build' must be a -D option")),
        "errors: {errs:?}"
    );
}
