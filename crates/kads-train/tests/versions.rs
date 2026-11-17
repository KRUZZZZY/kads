//! Version ledger of promoted trains (PY test_train_versions.py, same cases).

use chrono::{TimeZone, Utc};
use kads_core::config::repo::{VersionSeed, VersionsCfg};
use kads_store::Store;
use kads_train::versions::{current, promote};

fn cfg() -> VersionsCfg {
    VersionsCfg {
        milestone: [0, 4],
        stage: "alpha".into(),
        feature_cluster_prefixes: vec!["Q050-".into()],
        feature_branch_prefixes: vec!["feat/050-".into()],
        seed: Some(VersionSeed { train: "train-30".into(), sha: "base-sha".into(), feature_train: 21, revision: 1 }),
    }
}

fn store() -> Store {
    Store::open_in_memory().unwrap()
}

fn now() -> chrono::DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 17, 9, 0, 0).unwrap()
}

fn pairs(v: &[(&str, &str)]) -> Vec<(String, String)> {
    v.iter().map(|(c, b)| (c.to_string(), b.to_string())).collect()
}

#[test]
fn test_repairs_advance_revision_only() {
    let s = store();
    let row = promote(&s, &cfg(), "train-31", "train-30", "new-sha", &pairs(&[("ci-bug", "fix/ci")]), now()).unwrap();
    assert_eq!(row.id.display_version, "0.4.21.2-alpha");
    assert_eq!(row.id.version, "0.4.21-alpha.2");
    assert_eq!(row.kind, "maintenance");
}

#[test]
fn test_feature_delivery_starts_next_train_and_resets_revision() {
    let s = store();
    let row = promote(&s, &cfg(), "train-31", "train-30", "new-sha", &pairs(&[("Q050-123", "integration/Q050-123")]), now())
        .unwrap();
    assert_eq!(row.id.display_version, "0.4.22.0-alpha");
    assert_eq!(row.feature_items, vec!["Q050-123".to_string()]);
}

#[test]
fn test_manual_feature_lanes_are_counted() {
    let s = store();
    let row = promote(&s, &cfg(), "train-31", "train-30", "new-sha", &pairs(&[("L02", "feat/050-L02")]), now()).unwrap();
    assert_eq!(row.id.train_label, "22.0");
}

#[test]
fn test_repeated_promotion_is_idempotent() {
    let s = store();
    let first = promote(&s, &cfg(), "train-31", "train-30", "new-sha", &[], now()).unwrap();
    let again = promote(&s, &cfg(), "train-31", "train-30", "new-sha", &[], now()).unwrap();
    assert_eq!(again, first);
    let ledger: serde_json::Value = serde_json::from_str(&s.kv_get("train.versions").unwrap().unwrap()).unwrap();
    assert_eq!(ledger["history"].as_array().unwrap().len(), 2);
}

#[test]
fn test_cannot_relabel_existing_commit_or_skip_a_promoted_base() {
    let s = store();
    promote(&s, &cfg(), "train-31", "train-30", "new-sha", &[], now()).unwrap();
    let before = s.kv_get("train.versions").unwrap();
    let refused = [("train-30", "train-29", "changed-sha"), ("train-32", "missing-base", "new-sha")];
    for (train, base, sha) in refused {
        assert!(promote(&s, &cfg(), train, base, sha, &[], now()).is_err(), "{train} on {base} at {sha}");
    }
    assert_eq!(s.kv_get("train.versions").unwrap(), before);
}

#[test]
fn test_unpromoted_or_wrong_sha_has_no_version() {
    let s = store();
    assert!(current(&s, &cfg(), Some("train-31"), None).is_err());
    assert!(current(&s, &cfg(), Some("train-30"), Some("other-sha")).is_err());
    assert_eq!(current(&s, &cfg(), Some("train-30"), Some("base-sha")).unwrap().id.display_version, "0.4.21.1-alpha");
}

#[test]
fn test_no_seed_refuses_the_first_promotion() {
    let s = store();
    let mut c = cfg();
    c.seed = None;
    assert!(promote(&s, &c, "train-31", "train-30", "new-sha", &[], now()).is_err());
}

/// The legacy-import cases: a ledger seeded from a legacy history needs no `[train.versions.seed]`.
mod legacy_import {
    use super::{now, pairs, store};
    use kads_core::config::repo::VersionsCfg;
    use kads_train::versions::{current, has_history, history, identity, import, promote, LedgerImport, VersionRow};

    fn no_seed() -> VersionsCfg {
        VersionsCfg {
            milestone: [0, 4],
            stage: "alpha".into(),
            feature_cluster_prefixes: vec!["Q050-".into()],
            feature_branch_prefixes: vec!["feat/050-".into()],
            seed: None,
        }
    }

    fn row(train: &str, base: &str, feature: u32, revision: u32) -> VersionRow {
        VersionRow {
            id: identity((0, 4), feature, revision, "alpha"),
            train: train.into(),
            base: base.into(),
            sha: format!("sha-{train}"),
            kind: "maintenance".into(),
            feature_items: Vec::new(),
            evidence: None,
            feature_merge_evidence: None,
        }
    }

    /// A seed row for the baseline, then two promoted trains on it.
    fn chain() -> Vec<VersionRow> {
        vec![row("baseline", "seed", 0, 0), row("train-1", "baseline", 0, 1), row("train-2", "train-1", 0, 2)]
    }

    #[test]
    fn an_empty_ledger_takes_the_legacy_rows_and_the_next_promotion_follows_them() {
        let s = store();
        let outcome = import(&s, chain(), now(), false).unwrap();
        assert_eq!(outcome, LedgerImport::Written { rows: 3, current: "0.4.0.2-alpha".into() });
        assert_eq!(current(&s, &no_seed(), None, None).unwrap().train, "train-2");
        let next = promote(&s, &no_seed(), "train-3", "train-2", "new-sha", &pairs(&[]), now()).unwrap();
        assert_eq!(next.id.display_version, "0.4.0.3-alpha");
    }

    #[test]
    fn a_ledger_that_holds_history_is_never_replaced() {
        let s = store();
        import(&s, chain(), now(), false).unwrap();
        let mut other = chain();
        other.push(row("train-9", "train-2", 1, 0));
        let outcome = import(&s, other, now(), false).unwrap();
        assert_eq!(outcome, LedgerImport::Kept { rows: 3, current: "0.4.0.2-alpha".into() });
        assert_eq!(history(&s, &no_seed()).unwrap().len(), 3);
    }

    #[test]
    fn a_dry_run_reports_the_write_and_writes_nothing() {
        let s = store();
        let outcome = import(&s, chain(), now(), true).unwrap();
        assert_eq!(outcome, LedgerImport::Written { rows: 3, current: "0.4.0.2-alpha".into() });
        assert!(!has_history(&s, &no_seed()).unwrap());
    }

    #[test]
    fn rows_that_do_not_chain_are_refused_and_nothing_is_written() {
        let s = store();
        let mut broken = chain();
        broken[2].base = "train-0".into();
        let err = import(&s, broken, now(), false).unwrap_err();
        assert!(format!("{err:#}").contains("has base train-0"), "{err:#}");
        assert!(!has_history(&s, &no_seed()).unwrap());
        assert!(import(&s, Vec::new(), now(), false).is_err());
    }
}
