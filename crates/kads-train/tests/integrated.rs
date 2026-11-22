//! D-118: accepted units whose head is already in the fix base are found and marked integrated.

use std::path::Path;
use std::process::Command;

use chrono::{TimeZone, Utc};
use kads_core::model::{UnitKind, UnitStatus};
use kads_core::records::Unit;
use kads_store::Store;
use kads_train::integrated::{mark, scan};

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false"])
        .args(args)
        .current_dir(dir)
        .output()
        .expect("spawn git");
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn accept(store: &Store, unit: &str, branch: &str, head: &str, at: &str) {
    let mut u = Unit::new(unit, UnitKind::Bug, unit, Utc.with_ymd_and_hms(2026, 11, 1, 0, 0, 0).unwrap());
    u.status = UnitStatus::Accepted;
    store.upsert_unit(&u).unwrap();
    let sql = format!(
        "INSERT INTO accepted (unit, branch, head, verdict, title, reviewer, kind, ci, at, batch_of) \
         VALUES ('{unit}', '{branch}', '{head}', 'ACCEPT', '{unit}', 'r', 'bug', 0, '{at}', NULL)"
    );
    store.conn().execute_batch(&sql).unwrap();
}

#[test]
fn heads_in_the_base_are_marked_open_and_missing_heads_are_not() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    git(d, &["init", "-q", "-b", "base"]);
    std::fs::write(d.join("a"), "a").unwrap();
    git(d, &["add", "a"]);
    git(d, &["commit", "-q", "-m", "a"]);
    let a = git(d, &["rev-parse", "HEAD"]);
    git(d, &["checkout", "-q", "-b", "topic"]);
    std::fs::write(d.join("b"), "b").unwrap();
    git(d, &["add", "b"]);
    git(d, &["commit", "-q", "-m", "b"]);
    let b = git(d, &["rev-parse", "HEAD"]);
    git(d, &["checkout", "-q", "base"]);

    let mut store = Store::open_in_memory().unwrap();
    // u1: abbreviated head in the base (Python rows are 12 characters); an older row of it on
    // another branch does not count, the latest does.
    accept(&store, "u1", "old", &b, "2026-11-01T00:00:00.000Z");
    accept(&store, "u1", "bugs/u1", &a[..12], "2026-11-02T00:00:00.000Z");
    accept(&store, "u2", "topic", &b, "2026-11-02T00:00:00.000Z");
    accept(&store, "u3", "gone", "0123456789ab", "2026-11-02T00:00:00.000Z");
    // u4 shares u1's branch (a batch companion): in the base too.
    accept(&store, "u4", "bugs/u1", &a, "2026-11-01T00:00:00.000Z");

    let s = scan(&store, d, "base", "base").unwrap();
    let names = |v: &[kads_train::integrated::InBase]| v.iter().map(|i| i.unit.clone()).collect::<Vec<_>>();
    assert_eq!(s.tip, a);
    assert_eq!(names(&s.in_base), ["u1", "u4"]);
    assert_eq!(names(&s.open), ["u2"]);
    assert_eq!(names(&s.missing), ["u3"]);

    let now = Utc.with_ymd_and_hms(2026, 11, 22, 0, 0, 0).unwrap();
    assert_eq!(mark(&mut store, None, &s, "migrate-stuck", now).unwrap(), ["u1", "u4"]);
    let u1 = store.get_unit("u1").unwrap().unwrap();
    assert_eq!(u1.status, UnitStatus::Integrated);
    assert!(u1.status_reason.contains(&format!("already in base ({})", &a[..12])), "{}", u1.status_reason);
    assert_eq!(store.get_unit("u2").unwrap().unwrap().status, UnitStatus::Accepted);
    assert_eq!(store.get_unit("u3").unwrap().unwrap().status, UnitStatus::Accepted);
    // Again: nothing left in the base.
    assert!(scan(&store, d, "base", "base").unwrap().in_base.is_empty());
}
