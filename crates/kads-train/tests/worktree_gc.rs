//! The worktree garbage collector (D-104) against scratch git repositories: the state -> action
//! table, the dirty, live, fenced and orphan rules, the dry run, disk pressure, and the submodule
//! alternates hazard with a real `git submodule update --reference`.

use chrono::{DateTime, Duration, Utc};
use kads_core::config::ConfigSet;
use kads_core::model::{EventKind, LaneRole, UnitKind, UnitStatus};
use kads_core::records::{SessionRecord, Unit};
use kads_store::{EventFilter, Store};
use kads_train::worktree_gc::{self, Action, Opts};
use serde_json::json;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempDir;

/// Git with a fixed identity and local file submodules allowed (scratch repos only).
fn git_cmd(dir: &Path) -> Command {
    let mut c = Command::new("git");
    c.current_dir(dir)
        .env("GIT_AUTHOR_NAME", "gc-test")
        .env("GIT_AUTHOR_EMAIL", "gc-test@example.invalid")
        .env("GIT_COMMITTER_NAME", "gc-test")
        .env("GIT_COMMITTER_EMAIL", "gc-test@example.invalid")
        .env("GIT_CONFIG_COUNT", "1")
        .env("GIT_CONFIG_KEY_0", "protocol.file.allow")
        .env("GIT_CONFIG_VALUE_0", "always");
    c
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = git_cmd(dir).args(args).output().expect("spawn git");
    assert!(out.status.success(), "git {args:?} in {} failed: {}", dir.display(), String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn git_ok(dir: &Path, args: &[&str]) -> bool {
    git_cmd(dir).args(args).output().is_ok_and(|o| o.status.success())
}

struct Fx {
    _tmp: TempDir,
    root: PathBuf,
    repo: PathBuf,
    store: Store,
    set: ConfigSet,
    now: DateTime<Utc>,
}

/// `<tmp>/root` is the worktree root; `<tmp>/root/repo` the repository (branch `fix` is the fix
/// base); `<tmp>/root/kads-train` the train worktree; `<tmp>/root/kads-repairs` the repair trees.
fn fixture() -> Fx {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    let repo = root.join("repo");
    fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    fs::write(repo.join("a.txt"), "a\n").unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "init"]);
    git(&repo, &["branch", "fix"]);
    let train = root.join("kads-train");
    git(&repo, &["worktree", "add", "-q", "--detach", train.to_str().unwrap(), "fix"]);
    fs::create_dir_all(train.join("build")).unwrap();
    fs::write(train.join("build/big"), vec![0u8; 4096]).unwrap();
    let repairs = root.join("kads-repairs");
    fs::create_dir_all(repairs.join("r1/build")).unwrap();

    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/zene");
    let mut set = ConfigSet::load(&dir).unwrap_or_else(|e| panic!("example config rejected: {e:?}"));
    set.repo.repo.path = repo.display().to_string();
    set.repo.repo.fix_base = "fix".into();
    set.repo.repo.worktree_root = root.display().to_string();
    set.repo.train.worktree = train.display().to_string();
    set.repo.repair.trees_dir = repairs.display().to_string();
    set.repo.worktree_gc.enabled = true;
    set.repo.worktree_gc.idle_hours = 24.0;
    let store = Store::open(&tmp.path().join("kads.db")).unwrap();
    Fx { _tmp: tmp, root, repo, store, set, now: Utc::now() }
}

impl Fx {
    /// A unit worktree `kads-<id>` on branch `bugs/<id>` from `fix`, with a build directory, and the
    /// unit itself (status since `idle_h` hours ago, `data.worktree` recorded).
    fn unit(&self, id: &str, status: UnitStatus, idle_h: i64) -> PathBuf {
        let wt = self.worktree(id);
        let mut u = Unit::new(id, UnitKind::Bug, format!("fix {id}"), self.now - Duration::hours(idle_h));
        u.status = status;
        u.status_since = self.now - Duration::hours(idle_h);
        u.branch = Some(format!("bugs/{id}"));
        u.data = json!({ "worktree": wt.display().to_string() });
        self.store.upsert_unit(&u).unwrap();
        wt
    }

    /// The worktree alone (no unit), with one commit on its branch and a build directory.
    fn worktree(&self, id: &str) -> PathBuf {
        let wt = self.root.join(format!("kads-{id}"));
        git(&self.repo, &["worktree", "add", "-q", "-b", &format!("bugs/{id}"), wt.to_str().unwrap(), "fix"]);
        fs::write(wt.join(format!("{id}.txt")), "work\n").unwrap();
        git(&wt, &["add", "-A"]);
        git(&wt, &["commit", "-q", "-m", id]);
        fs::create_dir_all(wt.join("build/sub")).unwrap();
        fs::write(wt.join("build/sub/obj.o"), vec![1u8; 64 * 1024]).unwrap();
        wt
    }

    fn opts(&self, dry_run: bool, pressure: bool) -> Opts {
        Opts { now: self.now, dry_run, pressure }
    }

    fn action(&self, report: &worktree_gc::Report, name: &str) -> (Action, String) {
        let item = report
            .items
            .iter()
            .find(|i| i.dir.file_name().unwrap() == name)
            .unwrap_or_else(|| panic!("no item for {name}: {:#?}", report.items));
        (item.action, item.reason.clone())
    }

    fn gc_events(&self) -> Vec<kads_core::records::EventRecord> {
        self.store
            .events(&EventFilter { kind: Some(EventKind::Housekeeping), ..Default::default() })
            .unwrap()
            .into_iter()
            .filter(|e| e.actor == worktree_gc::ACTOR)
            .collect()
    }
}

/// Backdate every timestamp the orphan rule reads.
fn age(dir: &Path, hours: i64) {
    let stamp = format!("{} hours ago", hours);
    let admin = worktree_gc::admin_dir(dir).unwrap();
    for p in [dir.to_path_buf(), dir.join(".git"), admin.join("HEAD"), admin.join("index"), admin.join("logs/HEAD")] {
        if p.exists() {
            assert!(Command::new("touch").args(["-h", "-d", &stamp]).arg(&p).status().unwrap().success());
        }
    }
}

#[test]
fn state_action_table_dry_run_then_real() {
    let f = fixture();
    let accepted = f.unit("acc", UnitStatus::Accepted, 1);
    let held = f.unit("held", UnitStatus::HumanQueue, 1);
    let idle = f.unit("idle", UnitStatus::Queued, 48);
    let fresh = f.unit("fresh", UnitStatus::Queued, 1);
    let inqa = f.unit("inqa", UnitStatus::InQa, 200);
    let done = f.unit("done", UnitStatus::Integrated, 1);
    let dropped_dirty = f.unit("dirty", UnitStatus::Dropped, 1);
    fs::write(dropped_dirty.join("notes.txt"), "uncommitted\n").unwrap();
    let fixing = f.unit("fixing", UnitStatus::Fixing, 200);
    let orphan_old = f.worktree("orphan-old");
    age(&orphan_old, 72);
    let orphan_new = f.worktree("orphan-new");
    // Not ours: a Python-era tree, a plain directory.
    let other = f.root.join("zene-old");
    git(&f.repo, &["worktree", "add", "-q", "--detach", other.to_str().unwrap(), "fix"]);
    fs::create_dir_all(other.join("build")).unwrap();

    let before = f.store.list_units().unwrap();
    let report = worktree_gc::run(&f.store, &f.set, f.opts(true, false)).unwrap();
    let table = [
        ("kads-acc", Action::StripBuild),
        ("kads-held", Action::StripBuild),
        ("kads-idle", Action::StripBuild),
        ("kads-fresh", Action::Keep),
        ("kads-inqa", Action::Keep),
        ("kads-done", Action::Remove),
        ("kads-dirty", Action::StripBuild),
        ("kads-fixing", Action::Keep),
        ("kads-orphan-old", Action::Remove),
        ("kads-orphan-new", Action::Keep),
        ("kads-train", Action::Keep),
        ("kads-repairs", Action::Keep),
    ];
    for (name, want) in table {
        let (got, why) = f.action(&report, name);
        assert_eq!(got, want, "{name}: {why}");
    }
    assert!(f.action(&report, "kads-dirty").1.contains("uncommitted changes"), "{}", f.action(&report, "kads-dirty").1);
    assert!(f.action(&report, "kads-train").1.contains("never touched"));
    assert!(f.action(&report, "kads-repairs").1.contains("never touched"));
    assert!(report.items.iter().all(|i| !i.dir.ends_with("zene-old") && !i.dir.ends_with("repo")), "only kads-* children");
    assert!(report.freed > 0);

    // The dry run wrote nothing.
    for wt in [&accepted, &held, &idle, &done, &dropped_dirty, &orphan_old] {
        assert!(wt.join("build/sub/obj.o").exists(), "{} untouched by the dry run", wt.display());
    }
    assert!(f.gc_events().is_empty(), "a dry run writes no event");
    assert_eq!(f.store.list_units().unwrap(), before);

    // The real run.
    let report = worktree_gc::run(&f.store, &f.set, f.opts(false, false)).unwrap();
    assert!(report.items.iter().all(|i| !i.outcome.starts_with("failed")), "{:#?}", report.items);
    for wt in [&accepted, &held, &idle, &dropped_dirty] {
        assert!(wt.is_dir() && !wt.join("build").exists(), "{} build stripped, tree kept", wt.display());
    }
    assert!(dropped_dirty.join("notes.txt").exists(), "the dirty tree keeps its change");
    for wt in [&fresh, &inqa, &fixing, &orphan_new, &other] {
        assert!(wt.join("build").is_dir(), "{} untouched", wt.display());
    }
    assert!(f.root.join("kads-train/build/big").exists());
    assert!(f.root.join("kads-repairs/r1/build").exists());
    for wt in [&done, &orphan_old] {
        assert!(!wt.exists(), "{} removed", wt.display());
    }
    let listed = git(&f.repo, &["worktree", "list", "--porcelain"]);
    assert!(!listed.contains("kads-done") && !listed.contains("kads-orphan-old"), "pruned: {listed}");
    assert!(git_ok(&f.repo, &["rev-parse", "--verify", "bugs/done"]), "the branch and its commits stay");
    assert!(git_ok(&f.repo, &["rev-parse", "--verify", "bugs/orphan-old"]));

    let events = f.gc_events();
    assert_eq!(events.len(), 6, "{:#?}", events.iter().map(|e| &e.summary).collect::<Vec<_>>());
    assert!(events.iter().all(|e| e.data["bytes_freed"].as_u64().unwrap() > 0));
    assert!(events.iter().any(|e| e.data["action"] == "remove" && e.unit.as_deref() == Some("done")));
}

#[test]
fn accepted_unit_whose_head_is_in_the_fix_base_is_removed() {
    let f = fixture();
    let wt = f.unit("merged", UnitStatus::Accepted, 1);
    git(&f.repo, &["branch", "-f", "fix", "bugs/merged"]);
    let report = worktree_gc::run(&f.store, &f.set, f.opts(true, false)).unwrap();
    let (a, why) = f.action(&report, "kads-merged");
    assert_eq!(a, Action::Remove, "{why}");
    assert!(why.contains("in the fix base"), "{why}");
    assert!(wt.exists());
}

#[test]
fn live_units_and_processes_are_never_touched() {
    let f = fixture();
    // Idle past the age, but a session row says it is running.
    let by_session = f.unit("sess", UnitStatus::Queued, 100);
    f.store
        .start_session(&SessionRecord {
            id: 0,
            unit: "sess".into(),
            lane: "lane-a".into(),
            role: LaneRole::Fix,
            purpose: "implementation".into(),
            account: None,
            model: "m".into(),
            adapter: "fake".into(),
            started: f.now - Duration::minutes(5),
            finished: None,
            state: "running".into(),
            rc: None,
            run_dir: None,
            cost_usd: None,
            input_tokens: None,
            output_tokens: None,
            pid: None,
            detail: String::new(),
        })
        .unwrap();
    // Final, but a process runs inside its build directory.
    let by_proc = f.unit("proc", UnitStatus::Integrated, 1);
    let mut child = Command::new("sleep").arg("30").current_dir(by_proc.join("build/sub")).spawn().unwrap();
    // Under pressure too.
    let report = worktree_gc::run(&f.store, &f.set, f.opts(false, true)).unwrap();
    let _ = child.kill();
    let _ = child.wait();
    let (a, why) = f.action(&report, "kads-sess");
    assert_eq!(a, Action::Keep, "{why}");
    assert!(why.contains("session"), "{why}");
    let (a, why) = f.action(&report, "kads-proc");
    assert_eq!(a, Action::Keep, "{why}");
    assert!(why.contains("process"), "{why}");
    assert!(by_session.join("build/sub/obj.o").exists());
    assert!(by_proc.join("build/sub/obj.o").exists());
    assert!(f.gc_events().is_empty());
}

#[test]
fn disk_pressure_drops_the_idle_age_for_builds_only() {
    let f = fixture();
    let fresh = f.unit("fresh", UnitStatus::Queued, 1);
    let inqa = f.unit("inqa", UnitStatus::InQa, 1);
    let orphan = f.worktree("orphan");
    let calm = worktree_gc::run(&f.store, &f.set, f.opts(true, false)).unwrap();
    assert_eq!(f.action(&calm, "kads-fresh").0, Action::Keep);
    assert_eq!(f.action(&calm, "kads-orphan").0, Action::Keep);

    let report = worktree_gc::run(&f.store, &f.set, f.opts(false, true)).unwrap();
    assert_eq!(f.action(&report, "kads-fresh").0, Action::StripBuild, "{}", f.action(&report, "kads-fresh").1);
    assert_eq!(f.action(&report, "kads-orphan").0, Action::StripBuild, "a young orphan is not removed whole under pressure");
    assert_eq!(f.action(&report, "kads-inqa").0, Action::Keep, "review keeps its tree");
    assert!(!fresh.join("build").exists());
    assert!(orphan.is_dir() && !orphan.join("build").exists());
    assert!(inqa.join("build").exists());

    assert!(worktree_gc::under_pressure(&f.set, Some(f.set.repo.resources.disk_floor_gb + 1.0)));
    assert!(!worktree_gc::under_pressure(
        &f.set,
        Some(f.set.repo.resources.disk_floor_gb + f.set.repo.worktree_gc.pressure_margin_gb + 1.0)
    ));
    assert!(!worktree_gc::under_pressure(&f.set, None), "unknown free space is not pressure");
}

#[test]
fn dirty_or_detached_trees_are_never_removed_whole() {
    let f = fixture();
    let untracked = f.unit("untracked", UnitStatus::Integrated, 1);
    fs::write(untracked.join("new.cpp"), "x\n").unwrap();
    let staged = f.unit("staged", UnitStatus::Integrated, 1);
    fs::write(staged.join("a.txt"), "changed\n").unwrap();
    git(&staged, &["add", "a.txt"]);
    let detached = f.unit("detached", UnitStatus::Integrated, 1);
    git(&detached, &["checkout", "-q", "--detach"]);
    fs::write(detached.join("lost.txt"), "x\n").unwrap();
    git(&detached, &["add", "lost.txt"]);
    git(&detached, &["commit", "-q", "-m", "on no branch"]);
    let report = worktree_gc::run(&f.store, &f.set, f.opts(false, false)).unwrap();
    for (name, wt, word) in [
        ("kads-untracked", &untracked, "uncommitted"),
        ("kads-staged", &staged, "uncommitted"),
        ("kads-detached", &detached, "detached"),
    ] {
        let (a, why) = f.action(&report, name);
        assert_eq!(a, Action::StripBuild, "{name}: {why}");
        assert!(why.contains(word), "{name}: {why}");
        let item = report.items.iter().find(|i| i.dir == **wt).unwrap();
        assert_eq!(item.outcome, "stripped", "{item:#?}");
        assert!(wt.is_dir() && !wt.join("build").exists(), "{name}: only the build goes");
    }
    // The train's D-85 removal goes through the same guard.
    assert!(worktree_gc::remove_worktree(&f.repo, &untracked, "build").unwrap_err().contains("uncommitted"));
    assert!(untracked.join("new.cpp").exists());
}

#[test]
fn a_build_dir_with_tracked_files_is_never_stripped() {
    let f = fixture();
    let wt = f.unit("tracked", UnitStatus::Accepted, 1);
    git(&wt, &["add", "-f", "build"]);
    git(&wt, &["commit", "-q", "-m", "tracked build"]);
    let report = worktree_gc::run(&f.store, &f.set, f.opts(false, false)).unwrap();
    let (a, why) = f.action(&report, "kads-tracked");
    assert_eq!(a, Action::Keep, "{why}");
    assert!(why.contains("tracked files"), "{why}");
    assert!(wt.join("build/sub/obj.o").exists());
}

#[test]
fn library_default_is_off() {
    let d = kads_core::config::repo::WorktreeGcCfg::default();
    assert!(!d.enabled);
    assert_eq!(d.idle_hours, 24.0);
    assert_eq!(d.build_dir, "build");
}

// ----- submodule alternates (the 2026-10-14 hazard) ------------------------------------------

/// `repo` with a submodule `sub`, initialised in the main checkout (so `<common>/modules/sub`
/// exists); `kads-a` initialised on its own; `kads-b` initialised with `--reference kads-a/sub`, so
/// its module store borrows kads-a's objects through an alternates file.
fn submodule_fixture() -> (Fx, PathBuf, PathBuf) {
    let f = fixture();
    let src = f.root.parent().unwrap().join("subsrc");
    fs::create_dir_all(&src).unwrap();
    git(&src, &["init", "-q", "-b", "main"]);
    fs::write(src.join("s.txt"), "s\n").unwrap();
    git(&src, &["add", "-A"]);
    git(&src, &["commit", "-q", "-m", "s"]);
    git(&f.repo, &["checkout", "-q", "fix"]);
    git(&f.repo, &["submodule", "add", "-q", src.to_str().unwrap(), "sub"]);
    git(&f.repo, &["commit", "-q", "-m", "add sub"]);
    git(&f.repo, &["checkout", "-q", "main"]);
    let a = f.root.join("kads-a");
    let b = f.root.join("kads-b");
    git(&f.repo, &["worktree", "add", "-q", "-b", "bugs/a", a.to_str().unwrap(), "fix"]);
    git(&a, &["submodule", "update", "-q", "--init"]);
    git(&f.repo, &["worktree", "add", "-q", "-b", "bugs/b", b.to_str().unwrap(), "fix"]);
    let reference = a.join("sub");
    git(&b, &["submodule", "update", "-q", "--init", "--reference", reference.to_str().unwrap()]);
    for (id, wt, status) in [("a", &a, UnitStatus::Integrated), ("b", &b, UnitStatus::Queued)] {
        fs::create_dir_all(wt.join("build")).unwrap();
        fs::write(wt.join("build/o"), "o").unwrap();
        let mut u = Unit::new(id, UnitKind::Bug, id, f.now);
        u.status = status;
        u.data = json!({ "worktree": wt.display().to_string() });
        f.store.upsert_unit(&u).unwrap();
    }
    (f, a, b)
}

fn common(f: &Fx) -> PathBuf {
    fs::canonicalize(f.repo.join(".git")).unwrap()
}

#[test]
fn alternates_into_the_victim_are_found_and_repointable() {
    let (f, a, _b) = submodule_fixture();
    let admin = worktree_gc::admin_dir(&a).unwrap();
    let refs = worktree_gc::alternates_into(&common(&f), &admin, &a);
    assert_eq!(refs.len(), 1, "{refs:#?}");
    let r = &refs[0];
    assert!(r.file.starts_with(common(&f).join("worktrees/kads-b/modules/sub")), "{}", r.file.display());
    assert_eq!(r.repoint.as_deref(), Some(common(&f).join("modules/sub/objects").as_path()));
}

#[test]
fn removing_a_referenced_worktree_repoints_the_borrower_first() {
    let (f, a, b) = submodule_fixture();
    let alt = common(&f).join("worktrees/kads-b/modules/sub/objects/info/alternates");
    assert!(fs::read_to_string(&alt).unwrap().contains("worktrees/kads-a/modules/sub"));

    // The dry run names the file it would repoint and changes nothing.
    let dry = worktree_gc::run(&f.store, &f.set, f.opts(true, false)).unwrap();
    let item = dry.items.iter().find(|i| i.dir == a).unwrap();
    assert_eq!(item.action, Action::Remove, "{}", item.reason);
    assert_eq!(item.repointed, vec![alt.display().to_string()]);
    assert!(fs::read_to_string(&alt).unwrap().contains("worktrees/kads-a/modules/sub"));

    let report = worktree_gc::run(&f.store, &f.set, f.opts(false, false)).unwrap();
    let item = report.items.iter().find(|i| i.dir == a).unwrap();
    assert_eq!(item.outcome, "removed", "{item:#?}");
    assert!(!a.exists());
    let text = fs::read_to_string(&alt).unwrap();
    assert_eq!(text.trim(), common(&f).join("modules/sub/objects").display().to_string());
    assert!(alt.with_file_name("alternates.kads-gc.bak").exists());
    // The borrower still works: its submodule reads HEAD and its status is clean.
    assert!(git_ok(&b.join("sub"), &["cat-file", "-e", "HEAD^{tree}"]));
    assert!(git_ok(&b.join("sub"), &["status", "--porcelain"]));
    assert!(worktree_gc::dirty_outside(&b, "build").unwrap().is_empty(), "nothing but build/ is untracked");
    let ev = f.gc_events().into_iter().find(|e| e.data["action"] == "remove").unwrap();
    assert_eq!(ev.data["repointed_alternates"][0], json!(alt.display().to_string()));
}

#[test]
fn an_alternates_line_that_cannot_be_repointed_keeps_the_worktree() {
    let (f, a, _b) = submodule_fixture();
    // Point another store at a path inside the victim's directory itself: nothing to repoint to.
    let alt = common(&f).join("worktrees/kads-b/modules/sub/objects/info/alternates");
    fs::write(&alt, format!("{}\n", a.join("vendored/objects").display())).unwrap();
    let report = worktree_gc::run(&f.store, &f.set, f.opts(false, false)).unwrap();
    let item = report.items.iter().find(|i| i.dir == a).unwrap();
    assert_eq!(item.action, Action::StripBuild, "{}", item.reason);
    assert!(item.reason.contains("cannot be repointed"), "{}", item.reason);
    assert!(a.is_dir() && !a.join("build").exists());
}

#[test]
fn alternates_scan_on_a_synthetic_tree() {
    let tmp = tempfile::tempdir().unwrap();
    let common = tmp.path().join("git");
    let victim_admin = common.join("worktrees/kads-v");
    let victim_wt = tmp.path().join("kads-v");
    for d in [
        victim_admin.join("modules/x/y/objects"),
        common.join("modules/x/y/objects"),
        common.join("worktrees/other/modules/x/y/objects/info"),
        common.join("worktrees/third/modules/z/objects/info"),
        common.join("objects/info"),
        victim_wt.clone(),
    ] {
        fs::create_dir_all(d).unwrap();
    }
    // A relative line into the victim's module store, an absolute one into its directory, and
    // an unrelated one.
    fs::write(common.join("worktrees/other/modules/x/y/objects/info/alternates"), "../../../../../kads-v/modules/x/y/objects\n").unwrap();
    fs::write(common.join("worktrees/third/modules/z/objects/info/alternates"), format!("{}\n", victim_wt.join("z").display())).unwrap();
    fs::write(common.join("objects/info/alternates"), "/elsewhere/objects\n").unwrap();
    let files = worktree_gc::alternates_files(&common, None);
    assert_eq!(files.len(), 3, "{files:#?}");
    let mut refs = worktree_gc::alternates_into(&common, &victim_admin, &victim_wt);
    refs.sort_by(|x, y| x.file.cmp(&y.file));
    assert_eq!(refs.len(), 2, "{refs:#?}");
    assert_eq!(refs[0].repoint.as_deref(), Some(common.join("modules/x/y/objects").as_path()));
    assert_eq!(refs[1].repoint, None);
}
