//! Port jobs, the train doctor, the CI gate and the backup. Store-level tests use an
//! in-memory store. The CI and backup tests use tempfile directories. No test pushes
//! anything: CI commands are `touch`, `printf` or `true`.

use chrono::{Duration, Utc};
use kads_core::config::policy::PolicyFile;
use kads_core::config::repo::RepoFile;
use kads_core::model::{EventKind, UnitKind, UnitStatus};
use kads_core::records::{EventRecord, Unit};
use kads_store::{EventFilter, Store};
use kads_train::backup::{backup, secret_scan};
use kads_train::ci::{ci_allowed, submit_ci};
use kads_train::doctor::{
    apply_diagnosis, doctor_brief, ladder_next, note_failure, note_promoted, signature,
    verify_diagnosis, DoctorRequest,
};
use kads_train::port::{port_id, queue_port};
use std::fs;
use std::path::Path;
use tempfile::TempDir;

fn unit(store: &Store, id: &str, branch: &str) {
    let mut u = Unit::new(id, UnitKind::Bug, format!("fix {id}"), Utc::now());
    u.branch = Some(branch.into());
    store.upsert_unit(&u).unwrap();
}

fn status(store: &Store, id: &str) -> UnitStatus {
    store.get_unit(id).unwrap().expect("unit exists").status
}

fn kv(store: &Store, key: &str) -> Option<String> {
    store.kv_get(key).unwrap()
}

fn doctor_req(merged: &[&str]) -> DoctorRequest {
    DoctorRequest {
        signature: "unpinned new failure test_x at".into(),
        reasons: vec!["unpinned new failure test_x at 3f9a2b1c4".into()],
        merged: merged.iter().map(|s| s.to_string()).collect(),
        max_branches: 2,
    }
}

fn answer(body: &str) -> String {
    format!("I read the merges.\n```json\n{body}\n```\n")
}

fn policy(enabled: bool, push_policy: &str, command: &[&str]) -> PolicyFile {
    let mut p = PolicyFile::default();
    p.ci.enabled = enabled;
    p.ci.push_policy = push_policy.into();
    p.ci.command = command.iter().map(|s| s.to_string()).collect();
    p
}

fn insert_train(store: &Store, verdict: &str, members: &[(&str, &str)]) {
    store
        .conn()
        .execute(
            "INSERT INTO trains (name, base, branch, started, finished, verdict, reason, sha, json) \
             VALUES ('t', 'fix', 't', '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:01.000Z', ?1, 'r', NULL, 'null')",
            [verdict],
        )
        .unwrap();
    let id = store.conn().last_insert_rowid();
    for (branch, outcome) in members {
        store
            .conn()
            .execute(
                "INSERT INTO train_members (train_id, unit, branch, sha, outcome) VALUES (?1, 'u', ?2, 's', ?3)",
                (id, branch, outcome),
            )
            .unwrap();
    }
}

// ----- signature (F-205) -----------------------------------------------------------------

#[test]
fn signature_strips_shas_numbers_and_paths() {
    let a = signature("Unpinned new failure test_x at 3f9a2b1c4 line 12 in /home/a/build/x.cpp");
    let b = signature("unpinned new failure test_x at 7d1e0a9b2  line 98 in /tmp/q/y.cpp");
    assert_eq!(a, b);
    assert_eq!(a, "unpinned new failure test_x at line in");
    assert_ne!(signature("bad thing alpha"), signature("bad thing beta"));
}

// ----- streak, request, promotion (F-205, F-210) ------------------------------------------

#[test]
fn streak_two_triggers_request_postponed_does_not_count_promotion_clears() {
    let repo = RepoFile::default();
    assert_eq!(repo.train.doctor_streak, 2);
    let store = Store::open_in_memory().unwrap();
    insert_train(&store, "failed", &[("feat-a", "merged"), ("feat-b", "merged"), ("feat-c", "excluded")]);
    let now = Utc::now();

    assert!(note_failure(&store, &repo, "unpinned new failure test_x at abc1234", now).unwrap().is_none());
    // A postponed reason does not count, so the streak stays at one.
    assert!(note_failure(&store, &repo, "postponed: only 2.0 GB free", now).unwrap().is_none());
    let req = note_failure(&store, &repo, "unpinned new failure test_x at def5678", now)
        .unwrap()
        .expect("second failure with the same signature requests a diagnosis");
    assert_eq!(req.signature, "unpinned new failure test_x at");
    assert_eq!(req.merged, vec!["feat-a".to_string(), "feat-b".to_string()]);
    assert_eq!(req.max_branches, repo.train.doctor_max_exclusions);
    let events = store
        .events(&EventFilter { kind: Some(EventKind::Train), ..Default::default() })
        .unwrap();
    assert!(events.iter().any(|e| e.summary.starts_with("doctor requested")));

    note_promoted(&store).unwrap();
    assert_eq!(kv(&store, "doctor.streak"), None, "promotion clears the streak");
    assert!(note_failure(&store, &repo, "unpinned new failure test_x at 1234567", now).unwrap().is_none());
}

#[test]
fn a_different_signature_restarts_the_streak() {
    let repo = RepoFile::default();
    let store = Store::open_in_memory().unwrap();
    let now = Utc::now();
    assert!(note_failure(&store, &repo, "gate alpha failed", now).unwrap().is_none());
    assert!(note_failure(&store, &repo, "bar exited rc 3", now).unwrap().is_none());
    assert!(note_failure(&store, &repo, "bar exited rc 9", now).unwrap().is_some());
}

// ----- verification (F-207) ----------------------------------------------------------------

#[test]
fn verify_accepts_a_valid_answer() {
    let req = doctor_req(&["feat-a", "feat-b"]);
    let text = answer(r#"{"branches":[{"branch":"feat-a","evidence":"src/x.rs:42"}],"summary":"s"}"#);
    assert_eq!(verify_diagnosis(&text, &req, 2), Ok(vec!["feat-a".to_string()]));
}

#[test]
fn verify_rejects_a_branch_outside_the_merge_set() {
    let req = doctor_req(&["feat-a", "feat-b"]);
    let text = answer(r#"{"branches":[{"branch":"feat-z","evidence":"src/x.rs:42"}],"summary":"s"}"#);
    let err = verify_diagnosis(&text, &req, 2).unwrap_err();
    assert!(err.contains("not merged"), "{err}");
}

#[test]
fn verify_rejects_missing_evidence() {
    let req = doctor_req(&["feat-a"]);
    let no_line = answer(r#"{"branches":[{"branch":"feat-a","evidence":"src/x.rs"}],"summary":"s"}"#);
    assert!(verify_diagnosis(&no_line, &req, 2).is_err());
    let prose = answer(r#"{"branches":[{"branch":"feat-a","evidence":"it looks wrong"}],"summary":"s"}"#);
    assert!(verify_diagnosis(&prose, &req, 2).is_err());
}

#[test]
fn verify_rejects_too_many_branches_and_empty_answers() {
    let req = doctor_req(&["feat-a", "feat-b"]);
    let many = answer(
        r#"{"branches":[{"branch":"feat-a","evidence":"a.rs:1"},{"branch":"feat-b","evidence":"b.rs:2"},{"branch":"feat-a","evidence":"a.rs:3"}],"summary":"s"}"#,
    );
    let err = verify_diagnosis(&many, &req, 2).unwrap_err();
    assert!(err.contains("at most 2"), "{err}");
    assert!(verify_diagnosis(&answer(r#"{"branches":[],"summary":"s"}"#), &req, 2).is_err());
    assert!(verify_diagnosis("no block here", &req, 2).is_err());
}

#[test]
fn verify_uses_the_last_fenced_block() {
    let req = doctor_req(&["feat-b"]);
    let text = "draft:\n```json\n{not json\n```\nfinal:\n```json\n\
        {\"branches\":[{\"branch\":\"feat-b\",\"evidence\":\"src/y.rs:7\"}],\"summary\":\"s\"}\n```\n";
    assert_eq!(verify_diagnosis(text, &req, 2), Ok(vec!["feat-b".to_string()]));
}

#[test]
fn brief_is_self_contained() {
    let req = doctor_req(&["feat-a", "feat-b"]);
    let brief = doctor_brief(&req);
    assert!(brief.contains("DIAGNOSIS ONLY"));
    assert!(brief.contains("feat-a") && brief.contains("feat-b"));
    assert!(brief.contains("at most 2 branches"));
    assert!(brief.contains("unpinned new failure test_x at"));
}

// ----- port jobs (F-180, F-181, F-208) ----------------------------------------------------

#[test]
fn apply_diagnosis_queues_a_port_and_marks_the_original() {
    let mut store = Store::open_in_memory().unwrap();
    let now = Utc::now();
    unit(&store, "u-b", "feat-b");
    let ports = apply_diagnosis(&mut store, &["feat-b".to_string()], "doctor: feat-b", "fix", now).unwrap();
    assert_eq!(ports, vec!["u-b-port".to_string()]);
    let port = store.get_unit("u-b-port").unwrap().unwrap();
    assert_eq!(port.kind, UnitKind::Port);
    assert_eq!(port.status, UnitStatus::Queued);
    assert_eq!(port.data["original"], "u-b");
    assert_eq!(port.data["target_base"], "fix");
    assert_eq!(port.data["source_branch"], "feat-b");
    assert_eq!(status(&store, "u-b"), UnitStatus::PortPending);
    assert_eq!(kv(&store, "doctor.applied").as_deref(), Some(r#"[{"branch":"feat-b","port":"u-b-port"}]"#));

    // A branch with no unit changes nothing.
    assert!(apply_diagnosis(&mut store, &["feat-nope".to_string()], "x", "fix", now).is_err());
}

#[test]
fn queue_port_twice_keeps_one_port_unit() {
    let mut store = Store::open_in_memory().unwrap();
    let now = Utc::now();
    unit(&store, "u-c", "feat-c");
    let first = queue_port(&mut store, "u-c", "conflict one", "fix", now).unwrap();
    let second = queue_port(&mut store, "u-c", "conflict two", "fix-2", now + Duration::seconds(1)).unwrap();
    assert_eq!(first, "u-c-port");
    assert_eq!(first, second);
    let ports = store
        .list_units()
        .unwrap()
        .into_iter()
        .filter(|u| u.kind == UnitKind::Port)
        .count();
    assert_eq!(ports, 1, "one integration request per issue");
    let port = store.get_unit("u-c-port").unwrap().unwrap();
    assert_eq!(port.data["target_base"], "fix-2");
    assert_eq!(port.data["reason"], "conflict two");
    assert_eq!(port.status, UnitStatus::Queued);
    assert_eq!(status(&store, "u-c"), UnitStatus::PortPending);
}

#[test]
fn queue_port_reopens_a_final_port_unit_instead_of_adding_one() {
    let mut store = Store::open_in_memory().unwrap();
    let now = Utc::now();
    unit(&store, "u-d", "feat-d");
    queue_port(&mut store, "u-d", "first", "fix", now).unwrap();
    store.set_status("u-d-port", UnitStatus::Integrated, "done", "test", now).unwrap();
    queue_port(&mut store, "u-d", "again", "fix", now).unwrap();
    assert_eq!(status(&store, "u-d-port"), UnitStatus::Queued);
    assert_eq!(store.list_units().unwrap().iter().filter(|u| u.kind == UnitKind::Port).count(), 1);
}

/// Regression (live ids `5039-port-port-port-port-port`, `new-p9-348-port-port`): a port id is
/// built from the issue with every port alias stripped, so it never stacks another `-port`.
#[test]
fn port_ids_never_stack_port_suffixes() {
    assert_eq!(port_id("608"), "608-port");
    assert_eq!(port_id("5039-port-port"), "5039-port");
    assert_eq!(port_id("5039-port-port-port-port-port"), "5039-port");
    assert_eq!(port_id("new-p9-348-port-port"), "new-p9-348-port");
    assert_eq!(port_id("608-port3"), "608-port");
    // A non-port unit whose own id is the issue's port id takes a counter instead.
    assert_eq!(port_id("new-p9-348-port"), "new-p9-348-port2");
    assert_eq!(port_id("a b/c"), "a-b-c-port");
}

/// Regression: porting a port unit again (a second conflict) errored, so the issue sat in
/// port-pending with no job. It is now rebased in place: same id, rework onto the new base, its
/// round count kept, and no `-port-port` unit.
#[test]
fn a_port_unit_that_conflicts_again_is_rebased_under_its_own_id() {
    let mut store = Store::open_in_memory().unwrap();
    let now = Utc::now();
    let mut original = Unit::new("u-e", UnitKind::Bug, "fix u-e", now);
    original.branch = Some("feat-e".into());
    original.round = 2;
    store.upsert_unit(&original).unwrap();

    let pid = queue_port(&mut store, "u-e", "conflict one", "fix", now).unwrap();
    assert_eq!(pid, "u-e-port");
    let port = store.get_unit(&pid).unwrap().unwrap();
    assert_eq!(port.round, 2, "the port carries the issue's round count over");
    assert_eq!(port.round_base, 2);

    let mut worked = port.clone();
    worked.round = 3;
    store.upsert_unit(&worked).unwrap();
    store.set_status(&pid, UnitStatus::Accepted, "ACCEPT", "test", now).unwrap();

    let again = queue_port(&mut store, &pid, "conflict two", "fix-2", now + Duration::seconds(1)).unwrap();
    assert_eq!(again, "u-e-port", "the port keeps its id");
    let port = store.get_unit("u-e-port").unwrap().unwrap();
    assert_eq!(port.status, UnitStatus::Rework);
    assert_eq!(port.data["target_base"], "fix-2");
    assert_eq!(port.round, 3, "the port's round count is kept across the rebase");
    let ids: Vec<String> = store.list_units().unwrap().into_iter().map(|u| u.id).collect();
    assert_eq!(ids.iter().filter(|id| id.contains("-port-port")).count(), 0, "{ids:?}");
}

/// A non-port unit whose id already ends in `-port` (imported from the Python queue) gets a counted
/// port id instead of colliding with itself (it errored before and no port job was queued).
#[test]
fn a_unit_whose_id_ends_in_port_gets_a_counted_port_id() {
    let mut store = Store::open_in_memory().unwrap();
    let now = Utc::now();
    unit(&store, "u-f-port", "feat-f");
    let pid = queue_port(&mut store, "u-f-port", "conflict", "fix", now).unwrap();
    assert_eq!(pid, "u-f-port2");
    assert_eq!(store.get_unit("u-f-port2").unwrap().unwrap().kind, UnitKind::Port);
    assert_eq!(status(&store, "u-f-port"), UnitStatus::PortPending);
}

// ----- ladder (F-209) ---------------------------------------------------------------------

#[test]
fn ladder_skips_tried_and_unavailable_rungs() {
    let ladder: Vec<String> = ["strong", "mid", "weak", "human"].iter().map(|s| s.to_string()).collect();
    let avail = |m: &str| m != "mid";
    assert_eq!(ladder_next(&ladder, &[], &avail), Some("strong".to_string()));
    assert_eq!(ladder_next(&ladder, &["strong".to_string()], &avail), Some("weak".to_string()));
    let tried: Vec<String> = ["strong", "weak"].iter().map(|s| s.to_string()).collect();
    assert_eq!(ladder_next(&ladder, &tried, &avail), Some("human".to_string()));
    let all: Vec<String> = ["strong", "weak", "human"].iter().map(|s| s.to_string()).collect();
    assert_eq!(ladder_next(&ladder, &all, &avail), None, "all rungs failed: a human is told");
}

// ----- CI gate (DESIGN §9) ----------------------------------------------------------------

#[test]
fn ci_is_off_by_default_and_needs_an_active_policy() {
    let always = |_: &str| true;
    let err = ci_allowed(&PolicyFile::default(), &always).unwrap_err();
    assert_eq!(err, "CI is disabled (policy.toml [ci] enabled = false)");

    let no_policy = policy(true, "", &["true"]);
    assert!(ci_allowed(&no_policy, &always).unwrap_err().contains("push_policy"));

    let ok = policy(true, "ci-push", &["true"]);
    assert_eq!(ci_allowed(&ok, &always), Ok(()));
    let inactive = |_: &str| false;
    assert!(ci_allowed(&ok, &inactive).unwrap_err().contains("active"));
}

#[test]
fn submit_ci_with_disabled_config_never_runs_the_command() {
    let dir = TempDir::new().unwrap();
    let marker = dir.path().join("ran");
    let marker_s = marker.display().to_string();
    let p = policy(false, "ci-push", &["touch", &marker_s]);
    let r = submit_ci(&p, &|_| true, "feat-x", "abc123", &dir.path().join("logs"));
    assert!(r.is_err());
    assert!(!marker.exists(), "a disabled CI config must never run the command");
}

#[test]
fn submit_ci_enabled_runs_the_adapter_with_branch_and_sha() {
    let dir = TempDir::new().unwrap();
    let p = policy(true, "ci-push", &["sh", "-c", "printf '%s %s' \"$KADS_CI_BRANCH\" \"$KADS_CI_SHA\""]);
    let out = submit_ci(&p, &|_| true, "feat-x", "abc123", &dir.path().join("logs")).unwrap();
    assert_eq!(out, "feat-x abc123");
    assert!(dir.path().join("logs").join("ci-abc123.log").exists());
}

// ----- secret scan and backup (DESIGN §9) -------------------------------------------------

#[test]
fn secret_scan_reports_locations_not_secrets() {
    let dir = TempDir::new().unwrap();
    let f = dir.path().join("planted.json");
    let token = "ghp_abcdefghijklmnopqrstuvwxyz0123456789";
    fs::write(&f, format!("ok\n{{\"note\": \"{token}\"}}\n")).unwrap();
    let findings = secret_scan(std::slice::from_ref(&f));
    assert_eq!(findings.len(), 1, "{findings:?}");
    assert!(findings[0].ends_with(":2: github token (ghp_)"), "{}", findings[0]);
    assert!(!findings.join("\n").contains("abcdefghij"));

    let missing = dir.path().join("missing.json");
    assert_eq!(secret_scan(&[missing]).len(), 1, "an unreadable file fails closed");
}

#[test]
fn backup_with_a_planted_secret_is_refused_and_leaves_no_snapshot() {
    let dir = TempDir::new().unwrap();
    let store = Store::open_in_memory().unwrap();
    let now = Utc::now();
    store
        .append_event(
            &EventRecord::new(EventKind::Train, "train", "leaked key sk-abcdefghijklmnopqrstuvwx1234").at(now),
        )
        .unwrap();
    let err = backup(&store, dir.path(), now).unwrap_err().to_string();
    assert!(err.contains("secret-like content"), "{err}");
    assert!(!err.contains("abcdefghijklmnop"), "the secret text must not appear in the error");
    assert_eq!(snapshot_dirs(dir.path()), 0, "no snapshot dir is left behind");
}

#[test]
fn clean_backup_writes_and_scans_clean() {
    let dir = TempDir::new().unwrap();
    let store = Store::open_in_memory().unwrap();
    let now = Utc::now();
    store
        .append_event(&EventRecord::new(EventKind::Train, "train", "train fix promoted").at(now))
        .unwrap();
    insert_train(&store, "failed", &[("feat-a", "merged")]);
    let report = backup(&store, dir.path(), now).unwrap();
    assert!(report.dir.starts_with(dir.path()));
    assert!(report
        .dir
        .file_name()
        .unwrap()
        .to_string_lossy()
        .starts_with("kads-backup-"));
    assert_eq!(report.files.len(), 4);
    for f in &report.files {
        assert!(f.exists(), "{}", f.display());
    }
    assert_eq!(report.trains, 1);
    assert_eq!(report.members, 1);
    assert_eq!(report.events, 1);
    assert!(secret_scan(&report.files).is_empty());
    assert_eq!(snapshot_dirs(dir.path()), 1);
}

fn snapshot_dirs(dir: &Path) -> usize {
    fs::read_dir(dir)
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().starts_with("kads-backup-"))
        .count()
}

// Python: test_real_scanner_allows_only_proof_hashes_in_repair_records. A bare sha256 digest in a
// JSON field is not a secret shape, while a ghp_ token in the same tree still is.
#[test]
fn a_sha256_digest_in_a_json_field_is_not_a_finding() {
    let dir = TempDir::new().unwrap();
    let repair = dir.path().join("repairs.json");
    let digest = "ee08362e42e547e2bab1185839b34f5989bbe7cf9e1c42651f8681a040c6e068";
    fs::write(&repair, format!("{{\"proof_key\": \"{digest}\"}}\n")).unwrap();
    assert!(secret_scan(std::slice::from_ref(&repair)).is_empty());

    let leak = dir.path().join("credentials.txt");
    fs::write(&leak, "github_token=ghp_abcdefghijklmnopqrstuvwxyz0123456789\n").unwrap();
    let findings = secret_scan(&[repair, leak]);
    assert_eq!(findings.len(), 1, "{findings:?}");
    assert!(findings[0].ends_with(":1: github token (ghp_)"), "{}", findings[0]);
}
