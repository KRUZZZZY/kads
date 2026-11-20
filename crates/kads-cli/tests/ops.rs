//! End-to-end tests for the operator commands and `kads doctor`. Each test runs the built `kads`
//! binary against a temporary home, with `HOME` pointed at a temporary directory too, so no test
//! reads or writes the owner's real config, probes or repositories. The clock is fixed with
//! `--now`.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use kads_core::model::{BlockKind, UnitStatus};
use kads_core::records::AccountBlock;
use kads_store::Store;
use serde_json::Value;

const NOW: &str = "2026-11-16T12:00:00Z";

struct Home {
    _tmp: tempfile::TempDir,
    home: PathBuf,
    user_home: PathBuf,
}

fn code(out: &Output) -> i32 {
    out.status.code().expect("exit code")
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

/// A fresh home with the example config written by `kads init`.
fn setup() -> Home {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let user_home = tmp.path().join("userhome");
    std::fs::create_dir_all(&user_home).unwrap();
    let h = Home { _tmp: tmp, home, user_home };
    let out = h.run(&["init"]);
    assert_eq!(code(&out), 0, "init failed: {}{}", stdout(&out), stderr(&out));
    h
}

impl Home {
    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_kads"))
            .arg("--home")
            .arg(&self.home)
            .arg("--now")
            .arg(NOW)
            .args(args)
            .env("HOME", &self.user_home)
            .output()
            .expect("run kads")
    }

    fn read(&self, file: &str) -> String {
        std::fs::read_to_string(self.home.join(file)).unwrap()
    }

    fn write(&self, file: &str, text: &str) {
        std::fs::write(self.home.join(file), text).unwrap();
    }

    fn db(&self) -> PathBuf {
        self.home.join("state").join("kads.db")
    }

    fn store(&self) -> Store {
        Store::open(&self.db()).unwrap()
    }

    /// Point `repo.toml` at a temporary git repository with a fix base branch, so the train and
    /// autopilot commands never touch a real checkout.
    fn use_temp_repo(&self) {
        let repo = self.user_home.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["-c", "user.email=t@example.invalid", "-c", "user.name=t", "commit", "-q", "--allow-empty", "-m", "base"]);
        git(&repo, &["branch", "fix-base"]);
        let text = format!(
            "[repo]\nname = \"test-repo\"\npath = \"{}\"\nbase_branch = \"main\"\nfix_base = \"fix-base\"\nworktree_root = \"{}\"\n",
            repo.display(),
            self.user_home.join("worktrees").display()
        );
        self.write("repo.toml", &text);
    }
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git").arg("-C").arg(dir).args(args).output().expect("run git");
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
}

// ---------------------------------------------------------------------------------------------
// quota
// ---------------------------------------------------------------------------------------------

#[test]
fn quota_sample_then_show_shows_the_pct() {
    let h = setup();
    let out = h.run(&["quota", "sample", "personal", "five_hour", "42.5"]);
    assert_eq!(code(&out), 0, "{}{}", stdout(&out), stderr(&out));

    let text = h.run(&["quota", "show"]);
    assert_eq!(code(&text), 0, "{}{}", stdout(&text), stderr(&text));
    let shown = stdout(&text);
    assert!(shown.contains("personal"), "{shown}");
    assert!(shown.contains("42.5%"), "{shown}");
    assert!(shown.contains("source operator"), "{shown}");

    let json = h.run(&["quota", "show", "--json"]);
    assert_eq!(code(&json), 0);
    let v: Value = serde_json::from_str(&stdout(&json)).unwrap();
    let personal = v.as_array().unwrap().iter().find(|a| a["account"] == "personal").unwrap();
    let five = personal["samples"].as_array().unwrap().iter().find(|s| s["window"] == "five_hour").unwrap();
    assert_eq!(five["used_pct"], 42.5);
    assert_eq!(five["stale"], false);

    let events = h.run(&["log", "--kind", "operator", "--limit", "0"]);
    assert!(stdout(&events).contains("quota sample personal five_hour"), "{}", stdout(&events));
}

#[test]
fn quota_sample_rejects_unknown_account_and_window() {
    let h = setup();
    let out = h.run(&["quota", "sample", "nobody", "five_hour", "10"]);
    assert_eq!(code(&out), 1);
    assert!(stderr(&out).contains("no account named 'nobody'"), "{}", stderr(&out));

    let out = h.run(&["quota", "sample", "personal", "fortnight", "10"]);
    assert_eq!(code(&out), 1);
}

// ---------------------------------------------------------------------------------------------
// account
// ---------------------------------------------------------------------------------------------

#[test]
fn account_block_unblock_round_trip_records_events() {
    let h = setup();
    let out = h.run(&["account", "block", "work", "--until", "6h", "--reason", "owner pause"]);
    assert_eq!(code(&out), 0, "{}{}", stdout(&out), stderr(&out));
    assert!(stdout(&out).contains("blocked work (manual)"), "{}", stdout(&out));

    let shown = h.run(&["quota", "show"]);
    assert!(stdout(&shown).contains("manual"), "{}", stdout(&shown));
    assert!(stdout(&shown).contains("owner pause"), "{}", stdout(&shown));

    let out = h.run(&["account", "unblock", "work"]);
    assert_eq!(code(&out), 0, "{}{}", stdout(&out), stderr(&out));
    assert!(stdout(&out).contains("cleared work manual block"), "{}", stdout(&out));

    // Nothing left to clear: exit 1.
    let again = h.run(&["account", "unblock", "work"]);
    assert_eq!(code(&again), 1);

    let events = h.run(&["log", "--kind", "operator", "--limit", "0"]);
    let text = stdout(&events);
    assert!(text.contains("account work blocked (manual)"), "{text}");
    assert!(text.contains("account work unblocked: manual"), "{text}");
}

#[test]
fn identity_block_is_cleared_only_with_kind_identity() {
    let h = setup();
    h.store()
        .set_block(&AccountBlock {
            account: "work".into(),
            kind: BlockKind::Identity,
            window: None,
            until: None,
            reason: "expected x, got y".into(),
            source: "test".into(),
            set_at: "2026-11-16T11:00:00Z".parse().unwrap(),
        })
        .unwrap();

    let plain = h.run(&["account", "unblock", "work"]);
    assert_eq!(code(&plain), 1, "identity must not clear without --kind");
    assert_eq!(h.store().blocks().unwrap().len(), 1);

    let explicit = h.run(&["account", "unblock", "work", "--kind", "identity"]);
    assert_eq!(code(&explicit), 0, "{}{}", stdout(&explicit), stderr(&explicit));
    assert!(h.store().blocks().unwrap().is_empty());
}

#[test]
fn account_verify_on_missing_config_dir_prints_a_mismatch() {
    let h = setup();
    // The example "work" account keeps its profile under ~/.local/share/ccam, which does not exist
    // under the temporary HOME.
    let out = h.run(&["account", "verify", "work"]);
    assert_eq!(code(&out), 1);
    let text = stdout(&out);
    assert!(text.contains("MISMATCH"), "{text}");
    assert!(text.contains("does not exist"), "{text}");
}

#[test]
fn account_list_shows_the_example_accounts() {
    let h = setup();
    let out = h.run(&["account", "list"]);
    assert_eq!(code(&out), 0);
    let text = stdout(&out);
    for name in ["personal", "work", "opencode-go", "codex"] {
        assert!(text.contains(name), "{text}");
    }
}

// ---------------------------------------------------------------------------------------------
// autopilot
// ---------------------------------------------------------------------------------------------

#[test]
fn autopilot_on_off_toggles_the_kv_switch() {
    let h = setup();
    let off = h.run(&["autopilot", "off"]);
    assert_eq!(code(&off), 0, "{}{}", stdout(&off), stderr(&off));
    assert_eq!(h.store().kv_get("autopilot.off").unwrap().as_deref(), Some("true"));

    let on = h.run(&["autopilot", "on"]);
    assert_eq!(code(&on), 0, "{}{}", stdout(&on), stderr(&on));
    assert_eq!(h.store().kv_get("autopilot.off").unwrap(), None);
}

#[test]
fn autopilot_run_prints_a_report_against_a_temp_repo() {
    let h = setup();
    h.use_temp_repo();
    let out = h.run(&["autopilot", "run"]);
    assert_eq!(code(&out), 0, "{}{}", stdout(&out), stderr(&out));
    let v: Value = serde_json::from_str(&stdout(&out)).expect("report is JSON");
    assert!(v.get("alerts").is_some(), "{v}");
}

// ---------------------------------------------------------------------------------------------
// stage
// ---------------------------------------------------------------------------------------------

#[test]
fn stage_list_shows_the_example_stages() {
    let h = setup();
    let out = h.run(&["stage", "list"]);
    assert_eq!(code(&out), 0, "{}{}", stdout(&out), stderr(&out));
    let text = stdout(&out);
    for name in ["patrol-finder", "terra-snapshot", "submit-check", "benchmark"] {
        assert!(text.contains(name), "{text}");
    }
}

#[test]
fn stage_run_benchmark_runs_the_built_in_stage() {
    let h = setup();
    let out = h.run(&["stage", "run", "benchmark"]);
    assert_eq!(code(&out), 0, "{}{}", stdout(&out), stderr(&out));
    assert!(stdout(&out).contains("stage benchmark: ok"), "{}", stdout(&out));
    assert!(h.store().kv_get("stage.benchmark.last_run").unwrap().is_some());
}

#[test]
fn stage_run_refuses_a_disabled_stage() {
    let h = setup();
    let out = h.run(&["stage", "run", "patrol-finder"]);
    assert_eq!(code(&out), 1);
    assert!(stdout(&out).contains("disabled"), "{}", stdout(&out));
}

// ---------------------------------------------------------------------------------------------
// notify
// ---------------------------------------------------------------------------------------------

#[test]
fn notify_check_without_a_command_exits_one() {
    let h = setup();
    let policy = h.read("policy.toml").replace("command = [\"notify-me\"]", "command = []");
    h.write("policy.toml", &policy);
    let out = h.run(&["notify", "--check"]);
    assert_eq!(code(&out), 1);
    assert!(stdout(&out).contains("no notify command configured"), "{}{}", stdout(&out), stderr(&out));
}

#[test]
fn notify_check_runs_the_command_with_the_text_as_last_argument() {
    let h = setup();
    // `true` ignores its arguments, so this only proves the command ran and reported its code.
    let policy = h.read("policy.toml").replace("command = [\"notify-me\"]", "command = [\"true\"]");
    h.write("policy.toml", &policy);
    let out = h.run(&["notify", "--check", "hello"]);
    assert_eq!(code(&out), 0, "{}{}", stdout(&out), stderr(&out));
    assert!(stdout(&out).contains("rc=0"), "{}", stdout(&out));
}

// Python: test_notify.py::test_custom_command. The configured command runs as [command..., text]:
// its own arguments first, the notice text last.
#[test]
fn notify_command_arguments_come_before_the_text() {
    use std::os::unix::fs::PermissionsExt;
    let h = setup();
    let argv = h.home.join("argv.txt");
    let script = h.home.join("record-argv.sh");
    std::fs::write(&script, format!("#!/bin/sh\nprintf '%s\\n' \"$@\" > {}\n", argv.display())).unwrap();
    let mut perms = std::fs::metadata(&script).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script, perms).unwrap();
    let policy = h
        .read("policy.toml")
        .replace("command = [\"notify-me\"]", &format!("command = [\"{}\", \"--to\", \"ops\"]", script.display()));
    h.write("policy.toml", &policy);
    let out = h.run(&["notify", "--check", "hello"]);
    assert_eq!(code(&out), 0, "{}{}", stdout(&out), stderr(&out));
    assert_eq!(std::fs::read_to_string(&argv).unwrap(), "--to\nops\nhello\n");
}

// ---------------------------------------------------------------------------------------------
// unit
// ---------------------------------------------------------------------------------------------

#[test]
fn unit_add_list_set_status_round_trip() {
    let h = setup();
    let add = h.run(&[
        "unit", "add", "OP-001", "--kind", "bug", "--title", "Fix the thing", "--tier", "bug-easy", "--pct", "0.2",
    ]);
    assert_eq!(code(&add), 0, "{}{}", stdout(&add), stderr(&add));

    let list = h.run(&["unit", "list"]);
    assert_eq!(code(&list), 0);
    assert!(stdout(&list).contains("OP-001"), "{}", stdout(&list));
    assert!(stdout(&list).contains("queued"), "{}", stdout(&list));

    let json = h.run(&["unit", "list", "--status", "queued", "--json"]);
    let v: Value = serde_json::from_str(&stdout(&json)).unwrap();
    assert_eq!(v.as_array().unwrap()[0]["id"], "OP-001");

    let set = h.run(&["unit", "set-status", "OP-001", "held", "--reason", "owner hold"]);
    assert_eq!(code(&set), 0, "{}{}", stdout(&set), stderr(&set));
    assert_eq!(h.store().get_unit("OP-001").unwrap().unwrap().status, UnitStatus::Held);

    let show = h.run(&["unit", "show", "OP-001"]);
    assert_eq!(code(&show), 0, "{}{}", stdout(&show), stderr(&show));

    // Adding the same id twice, an unknown tier and an unknown status are all refused.
    assert_eq!(code(&h.run(&["unit", "add", "OP-001", "--kind", "bug", "--title", "again"])), 1);
    assert_eq!(code(&h.run(&["unit", "add", "OP-002", "--kind", "bug", "--title", "x", "--tier", "nope"])), 1);
    assert_eq!(code(&h.run(&["unit", "set-status", "OP-001", "bogus", "--reason", "x"])), 1);
}

// ---------------------------------------------------------------------------------------------
// train, bench, digest, backup
// ---------------------------------------------------------------------------------------------

#[test]
fn train_run_dry_run_prints_a_verdict_on_a_temp_repo() {
    let h = setup();
    h.use_temp_repo();
    let out = h.run(&["train", "run", "--dry-run"]);
    let text = stdout(&out);
    let v: Value = serde_json::from_str(&text).unwrap_or_else(|e| panic!("not JSON ({e}): {text}{}", stderr(&out)));
    assert!(v.get("verdict").is_some(), "{text}");
    // A dry run changes nothing: no train lock is left behind.
    assert_eq!(h.store().kv_get("train.lock").unwrap(), None);
}

#[test]
fn why_train_replaces_the_placeholder() {
    let h = setup();
    let out = h.run(&["why", "--train"]);
    assert_eq!(code(&out), 0, "{}{}", stdout(&out), stderr(&out));
    assert!(!stdout(&out).contains("not built yet"), "{}", stdout(&out));
    assert!(stdout(&out).contains("last train"), "{}", stdout(&out));
}

#[test]
fn bench_and_digest_run_on_an_empty_store() {
    let h = setup();
    let bench = h.run(&["bench"]);
    assert_eq!(code(&bench), 0, "{}{}", stdout(&bench), stderr(&bench));
    assert!(serde_json::from_str::<Value>(&stdout(&bench)).is_ok());

    let md = h.run(&["bench", "--markdown", "--since", "7d"]);
    assert_eq!(code(&md), 0, "{}{}", stdout(&md), stderr(&md));
    assert!(stdout(&md).contains("# Model benchmark"), "{}", stdout(&md));

    let digest = h.run(&["digest"]);
    assert_eq!(code(&digest), 0, "{}{}", stdout(&digest), stderr(&digest));
    assert!(stdout(&digest).contains("KADS digest"), "{}", stdout(&digest));

    let weekly = h.run(&["digest", "--weekly"]);
    assert_eq!(code(&weekly), 0, "{}{}", stdout(&weekly), stderr(&weekly));
}

#[test]
fn backup_writes_a_snapshot_directory() {
    let h = setup();
    let out_dir = h.user_home.join("backups");
    let out = h.run(&["backup", out_dir.to_str().unwrap()]);
    assert_eq!(code(&out), 0, "{}{}", stdout(&out), stderr(&out));
    assert!(stdout(&out).contains("snapshot"), "{}", stdout(&out));
    let entries: Vec<_> = std::fs::read_dir(&out_dir).unwrap().collect();
    assert_eq!(entries.len(), 1);
}

// ---------------------------------------------------------------------------------------------
// doctor
// ---------------------------------------------------------------------------------------------

#[test]
fn doctor_on_a_fresh_home_reports_the_terra_gap_and_stale_quota() {
    let h = setup();
    let out = h.run(&["doctor"]);
    let text = stdout(&out);
    println!("--- doctor on fresh example home (exit {}) ---\n{text}", code(&out));
    assert_eq!(code(&out), 1, "{text}{}", stderr(&out));
    assert!(text.contains("[bad] stage-graph"), "{text}");
    assert!(text.contains("terra_exclusive"), "{text}");
    assert!(text.contains("no producer"), "{text}");
    assert!(text.contains("[warn] quota-stale"), "{text}");
}

#[test]
fn doctor_terra_finding_disappears_when_the_policy_is_disabled() {
    let h = setup();
    let before = h.run(&["doctor"]);
    assert!(stdout(&before).contains("terra_exclusive"), "{}", stdout(&before));

    let disable = h.run(&["policy", "disable", "terra-priority"]);
    assert_eq!(code(&disable), 0, "{}{}", stdout(&disable), stderr(&disable));

    let after = h.run(&["doctor"]);
    assert!(!stdout(&after).contains("terra_exclusive"), "{}", stdout(&after));
    assert_eq!(code(&after), 0, "{}", stdout(&after));
}

#[test]
fn doctor_flags_a_far_future_limit_with_no_probe() {
    let h = setup();
    // The "codex" account has no quota window, so nothing could ever lift this limit.
    h.store()
        .set_block(&AccountBlock {
            account: "codex".into(),
            kind: BlockKind::Limit,
            window: None,
            until: Some("2027-03-01T00:00:00Z".parse().unwrap()),
            reason: "test".into(),
            source: "test".into(),
            set_at: "2026-11-16T11:00:00Z".parse().unwrap(),
        })
        .unwrap();
    let out = h.run(&["doctor"]);
    let text = stdout(&out);
    assert_eq!(code(&out), 1, "{text}");
    assert!(text.contains("[bad] limit-clearing"), "{text}");
    assert!(text.contains("limit on codex"), "{text}");
    assert!(text.contains("no clearing path"), "{text}");
}

#[test]
fn doctor_json_lists_findings_with_severity_rule_and_fix() {
    let h = setup();
    let out = h.run(&["doctor", "--json"]);
    assert_eq!(code(&out), 1);
    let v: Value = serde_json::from_str(&stdout(&out)).unwrap();
    let findings = v.as_array().unwrap();
    assert!(!findings.is_empty());
    for f in findings {
        assert!(["bad", "warn", "info"].contains(&f["severity"].as_str().unwrap()), "{f}");
        assert!(f["rule"].is_string() && f["message"].is_string() && f["fix"].is_string(), "{f}");
    }
    // Bad findings come first.
    assert_eq!(findings[0]["severity"], "bad");
}

#[test]
fn doctor_lists_appendix_keys_that_are_set_away_from_default() {
    let h = setup();
    let out = h.run(&["doctor", "--json"]);
    let v: Value = serde_json::from_str(&stdout(&out)).unwrap();
    let finding = v
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["rule"] == "unread-keys")
        .unwrap_or_else(|| panic!("no unread-keys finding: {}", stdout(&out)));
    assert_eq!(finding["severity"], "info", "{finding}");
    let msg = finding["message"].as_str().unwrap();
    assert!(msg.contains("config keys are parsed but not acted on yet (see CONFIG.md appendix)"), "{msg}");
    // The example config sets these away from their defaults, and nothing reads them.
    for key in [
        "[commands].test",
        "[product].language",
        "[product].realtime_rule",
        "[paths].legacy_dir",
        "[[stage]].needs.gpu",
        "[[tier]].below",
    ] {
        assert!(msg.contains(key), "{key} missing from: {msg}");
    }
    // The example sets poll_s to its default of 300, so it is not listed.
    assert!(!msg.contains("[defaults].poll_s"), "{msg}");
    // Keys that code reads are never listed.
    assert!(!msg.contains("long_notice_h") && !msg.contains("two_stage_features"), "{msg}");
}

#[test]
fn lane_note_shows_in_lane_show_and_why() {
    let h = setup();
    let set = h.run(&["lane", "set", "sonnet-1", "note=owner-note-test"]);
    assert_eq!(code(&set), 0, "{}{}", stdout(&set), stderr(&set));

    let show = h.run(&["lane", "show", "sonnet-1"]);
    assert_eq!(code(&show), 0, "{}", stderr(&show));
    assert!(stdout(&show).contains("\"note\": \"owner-note-test\""), "{}", stdout(&show));

    let why = h.run(&["why", "sonnet-1"]);
    assert!(stdout(&why).contains("note: owner-note-test"), "{}", stdout(&why));
}

// ---------------------------------------------------------------------------------------------
// worktree gc (D-104)
// ---------------------------------------------------------------------------------------------

#[test]
fn worktree_gc_dry_run_prints_then_real_run_removes_and_logs() {
    let h = setup();
    h.use_temp_repo();
    let repo = h.user_home.join("repo");
    let wt = h.user_home.join("worktrees/kads-done1");
    git(&repo, &["worktree", "add", "-q", "-b", "bugs/done1", wt.to_str().unwrap(), "fix-base"]);
    std::fs::create_dir_all(wt.join("build")).unwrap();
    std::fs::write(wt.join("build/obj.o"), vec![0u8; 8192]).unwrap();
    let now = chrono::DateTime::parse_from_rfc3339(NOW).unwrap().with_timezone(&chrono::Utc);
    let mut u = kads_core::records::Unit::new("done1", kads_core::model::UnitKind::Bug, "done", now);
    u.status = UnitStatus::Integrated;
    u.data = serde_json::json!({ "worktree": wt.display().to_string() });
    h.store().upsert_unit(&u).unwrap();

    let out = h.run(&["worktree", "gc", "--dry-run"]);
    assert_eq!(code(&out), 0, "{}{}", stdout(&out), stderr(&out));
    let text = stdout(&out);
    assert!(text.contains("kads-done1") && text.contains("remove") && text.contains("would free"), "{text}");
    assert!(wt.join("build/obj.o").exists(), "the dry run removes nothing");

    // Off by default: only the dry run runs.
    let out = h.run(&["worktree", "gc"]);
    assert_eq!(code(&out), 1, "{}{}", stdout(&out), stderr(&out));
    assert!(stderr(&out).contains("enabled = false"), "{}", stderr(&out));
    assert!(wt.exists());

    let repo_toml = h.read("repo.toml");
    h.write("repo.toml", &format!("{repo_toml}\n[worktree_gc]\nenabled = true\n"));
    let out = h.run(&["worktree", "gc", "--json"]);
    assert_eq!(code(&out), 0, "{}{}", stdout(&out), stderr(&out));
    let v: Value = serde_json::from_str(&stdout(&out)).unwrap();
    let item = v["items"].as_array().unwrap().iter().find(|i| i["units"][0] == "done1").unwrap();
    assert_eq!(item["outcome"], "removed", "{item:#}");
    assert!(!wt.exists());
    let log = h.run(&["log", "--kind", "housekeeping", "--limit", "0"]);
    assert!(stdout(&log).contains("removed worktree"), "{}", stdout(&log));
}
