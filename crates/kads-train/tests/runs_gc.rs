//! Run-folder retention (D-164): which folders are pruned, what stays in them, the dry run, and the
//! hook into the worktree collector.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Duration, Utc};
use kads_core::config::ConfigSet;
use kads_core::model::{EventKind, UnitKind, UnitStatus};
use kads_core::records::Unit;
use kads_store::{EventFilter, Store};
use kads_train::runs_gc::{self, unit_for};
use kads_train::worktree_gc::{self, Opts};
use tempfile::TempDir;

struct Fx {
    _tmp: TempDir,
    runs: PathBuf,
    store: Store,
    set: ConfigSet,
    /// A clock 30 days ahead, so every folder is past the 14-day keep.
    later: DateTime<Utc>,
}

fn fixture() -> Fx {
    let tmp = tempfile::tempdir().unwrap();
    let runs = tmp.path().join("runs");
    fs::create_dir_all(&runs).unwrap();
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/zene");
    let mut set = ConfigSet::load(&dir).unwrap_or_else(|e| panic!("example config rejected: {e:?}"));
    set.repo.paths.runs_dir = runs.display().to_string();
    set.repo.repo.path = tmp.path().join("repo").display().to_string();
    set.repo.repo.worktree_root = tmp.path().join("no-worktrees").display().to_string();
    set.repo.worktree_gc.enabled = true;
    assert_eq!(set.repo.worktree_gc.runs_keep_days, 14.0);
    let store = Store::open(&tmp.path().join("kads.db")).unwrap();
    Fx { _tmp: tmp, runs, store, set, later: Utc::now() + Duration::days(30) }
}

impl Fx {
    fn unit(&self, id: &str, status: UnitStatus) {
        let mut u = Unit::new(id, UnitKind::Bug, "t", Utc::now());
        u.status = status;
        self.store.upsert_unit(&u).unwrap();
    }

    /// A run folder with small text artefacts and large or binary files.
    fn folder(&self, name: &str) -> PathBuf {
        let d = self.runs.join(name);
        fs::create_dir_all(d.join("logs")).unwrap();
        fs::create_dir_all(d.join("tmp")).unwrap();
        fs::create_dir_all(d.join("build/sub")).unwrap();
        fs::write(d.join("result.json"), "{\"ok\":true}\n").unwrap();
        fs::write(d.join("proof.json"), "{}\n").unwrap();
        fs::write(d.join("REPORT.md"), "# done\n").unwrap();
        fs::write(d.join("prompt"), "plain text, no extension\n").unwrap();
        fs::write(d.join("logs/session.log"), "small log\n").unwrap();
        fs::write(d.join("logs/test-4-family.log"), vec![b'x'; 2 << 20]).unwrap();
        fs::write(d.join("product.patch"), vec![b'+'; 3 << 20]).unwrap();
        fs::write(d.join("tmp/.bun-1000-abc.so"), [0x7f, b'E', b'L', b'F', 0, 0]).unwrap();
        fs::write(d.join("build/sub/obj.o"), [0u8; 64]).unwrap();
        fs::write(d.join("core"), [0u8; 128]).unwrap();
        std::os::unix::fs::symlink("/nonexistent", d.join("latest")).unwrap();
        d
    }
}

fn kept(d: &Path) {
    for f in ["result.json", "proof.json", "REPORT.md", "prompt", "logs/session.log"] {
        assert!(d.join(f).is_file(), "{f} kept in {}", d.display());
    }
}

fn untouched(d: &Path) {
    kept(d);
    for f in ["logs/test-4-family.log", "product.patch", "tmp/.bun-1000-abc.so", "build/sub/obj.o", "core"] {
        assert!(d.join(f).exists(), "{f} untouched in {}", d.display());
    }
}

#[test]
fn final_units_lose_large_and_binary_files_and_keep_small_text() {
    let f = fixture();
    f.unit("U1", UnitStatus::Integrated);
    f.unit("Q050-183.2", UnitStatus::Dropped);
    f.unit("U2", UnitStatus::Queued);
    f.unit("U3", UnitStatus::Integrated);
    f.unit("U3-port", UnitStatus::PortPending);
    let fix = f.folder("U1.r1");
    let review = f.folder("Q050-183.2.review.r1.2");
    let open = f.folder("U2.r1");
    let port = f.folder("U3-port.r1");
    let stray = f.folder("train-actions");

    let r = runs_gc::prune(&f.store, &f.set, f.later, false, &[]).unwrap();
    let dirs: Vec<&PathBuf> = r.items.iter().map(|i| &i.dir).collect();
    assert_eq!(r.items.len(), 2, "{dirs:?}");
    for d in [&fix, &review] {
        kept(d);
        for gone in ["logs/test-4-family.log", "product.patch", "tmp", "build", "core", "latest"] {
            assert!(fs::symlink_metadata(d.join(gone)).is_err(), "{gone} deleted in {}", d.display());
        }
        assert!(d.join("logs").is_dir(), "a directory that still holds a kept file stays");
    }
    assert!(r.items.iter().all(|i| i.outcome == "pruned" && i.files == 6), "{:?}", r.items);
    assert!(r.freed >= 5 << 20, "{}", r.freed);
    // Open unit, a port unit whose name extends a final unit's, and a folder with no unit: untouched.
    untouched(&open);
    untouched(&port);
    untouched(&stray);
    let ev = f.store.events(&EventFilter { kind: Some(EventKind::Housekeeping), ..Default::default() }).unwrap();
    assert!(ev.iter().any(|e| e.summary.contains("run folders: freed")), "{ev:?}");

    // A second pass finds nothing left to delete.
    let again = runs_gc::prune(&f.store, &f.set, f.later, false, &[]).unwrap();
    assert!(again.items.is_empty(), "{:?}", again.items);
}

#[test]
fn recent_folders_dry_runs_and_zero_keep_days_delete_nothing() {
    let mut f = fixture();
    f.unit("U1", UnitStatus::Integrated);
    let d = f.folder("U1.r1");

    // Modified just now: inside the 14-day keep.
    let r = runs_gc::prune(&f.store, &f.set, Utc::now(), false, &[]).unwrap();
    assert!(r.items.is_empty());
    untouched(&d);

    // Dry run: planned with its size, nothing deleted, no event.
    let r = runs_gc::prune(&f.store, &f.set, f.later, true, &[]).unwrap();
    assert_eq!(r.items.len(), 1);
    assert_eq!(r.items[0].outcome, "would prune");
    assert!(r.items[0].bytes >= 5 << 20);
    assert!(r.summary().starts_with("run folders: would free"), "{}", r.summary());
    untouched(&d);
    assert!(f.store.events(&EventFilter { kind: Some(EventKind::Housekeeping), ..Default::default() }).unwrap().is_empty());

    // A process working inside the folder protects it.
    let r = runs_gc::prune(&f.store, &f.set, f.later, false, &[(1, d.join("logs"))]).unwrap();
    assert!(r.items.is_empty());
    untouched(&d);

    f.set.repo.worktree_gc.runs_keep_days = 0.0;
    let r = runs_gc::prune(&f.store, &f.set, f.later, false, &[]).unwrap();
    assert!(r.items.is_empty() && r.notes.iter().any(|n| n.contains("off")), "{:?}", r.notes);
    untouched(&d);
}

#[test]
fn the_worktree_collector_runs_the_pruning_and_reports_it() {
    let f = fixture();
    f.unit("U1", UnitStatus::Integrated);
    let d = f.folder("U1.r1");
    let dry = worktree_gc::run(&f.store, &f.set, Opts { now: f.later, dry_run: true, pressure: false }).unwrap();
    let runs = dry.runs.as_ref().expect("runs report");
    assert_eq!(runs.items.len(), 1);
    assert_eq!(dry.freed, runs.freed);
    assert!(dry.summary().contains("run folders: would free"), "{}", dry.summary());
    untouched(&d);

    let real = worktree_gc::run(&f.store, &f.set, Opts { now: f.later, dry_run: false, pressure: true }).unwrap();
    assert!(real.summary().contains("run folders: freed"), "{}", real.summary());
    kept(&d);
    assert!(!d.join("product.patch").exists());
}

#[test]
fn folder_names_map_to_the_longest_unit_id() {
    let now = Utc::now();
    let units: Vec<Unit> = ["5039", "5039-port", "Q050-183.2", "new-p9-213"].iter().map(|id| Unit::new(*id, UnitKind::Bug, "t", now)).collect();
    let by: HashMap<String, &Unit> = units.iter().map(|u| (u.id.clone(), u)).collect();
    let id = |name: &str| unit_for(name, &by).map(|u| u.id.clone());
    assert_eq!(id("5039.r1").as_deref(), Some("5039"));
    assert_eq!(id("5039-port.review.r1.2").as_deref(), Some("5039-port"));
    assert_eq!(id("Q050-183.2.diag.r3").as_deref(), Some("Q050-183.2"));
    assert_eq!(id("new-p9-213").as_deref(), Some("new-p9-213"));
    assert_eq!(id("repairs"), None);
    assert_eq!(id("5040.r1"), None);
}
