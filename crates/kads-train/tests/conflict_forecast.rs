//! Python test_conflict_forecast.py, in Rust: the conflict forecast on real temporary git
//! repositories (the `git` binary), no merge or checkout. Test names are the Python names.

use chrono::{Duration, Utc};
use kads_core::config::parse_file;
use kads_core::config::repo::{FreshnessCfg, RepoFile};
use kads_train::forecast::{self, Candidate};
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use tempfile::TempDir;

/// The Python Repo helper: a `base` branch with a.cpp, b.cpp and c.cpp, and branches made from it.
struct Repo {
    _dir: TempDir,
    p: PathBuf,
}

impl Repo {
    fn new() -> Repo {
        let dir = TempDir::new().unwrap();
        let p = dir.path().join("repo");
        fs::create_dir(&p).unwrap();
        let r = Repo { _dir: dir, p };
        r.g(&["init", "-q", "-b", "base"]);
        r.g(&["config", "user.email", "t@example.invalid"]);
        r.g(&["config", "user.name", "T"]);
        r.commit(
            "init",
            &[("a.cpp", "a\n"), ("b.cpp", "b\n"), ("c.cpp", "c\n")],
        );
        r
    }

    fn g(&self, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(&self.p)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn commit(&self, msg: &str, files: &[(&str, &str)]) -> String {
        for (name, text) in files {
            let f = self.p.join(name);
            fs::create_dir_all(f.parent().unwrap()).unwrap();
            fs::write(f, text).unwrap();
        }
        self.g(&["add", "-A"]);
        self.g(&["commit", "-q", "-m", msg]);
        self.g(&["rev-parse", "HEAD"])
    }

    fn branch(&self, name: &str, files: &[(&str, &str)]) -> Candidate {
        self.g(&["switch", "-q", "-c", name, "base"]);
        let sha = self.commit(name, files);
        self.g(&["switch", "-q", "base"]);
        Candidate {
            unit: name.to_string(),
            branch: name.to_string(),
            commit: sha,
        }
    }
}

fn fc(r: &Repo, cands: &[Candidate]) -> Vec<forecast::Forecast> {
    forecast::forecast(&r.p, "base", cands, Utc::now()).unwrap()
}

#[test]
fn test_fresh_branch_has_no_overlap() {
    let r = Repo::new();
    let a = r.branch("fix-a", &[("a.cpp", "a1\n")]);
    let f = fc(&r, &[a]).remove(0);
    assert_eq!(
        (f.behind, f.overlap, f.shared_with),
        (0, Vec::<String>::new(), 0)
    );
}

#[test]
fn test_base_moving_under_a_branch_is_seen_only_for_shared_files() {
    let r = Repo::new();
    let a = r.branch("fix-a", &[("a.cpp", "a1\n")]);
    let b = r.branch("fix-b", &[("b.cpp", "b1\n")]);
    r.commit("other work", &[("a.cpp", "a2\n")]);
    r.commit("more", &[("c.cpp", "c2\n")]);
    let f = fc(&r, &[a, b]);
    assert_eq!(
        (f[0].behind, f[0].overlap.clone()),
        (2, vec!["a.cpp".to_string()])
    );
    assert_eq!(
        (f[1].behind, f[1].overlap.clone()),
        (2, Vec::<String>::new())
    );
}

#[test]
fn test_files_shared_between_waiting_branches() {
    let r = Repo::new();
    let a = r.branch("fix-a", &[("a.cpp", "a1\n")]);
    let a2 = r.branch("fix-a2", &[("a.cpp", "a9\n"), ("b.cpp", "b9\n")]);
    let c = r.branch("fix-c", &[("c.cpp", "c1\n")]);
    let f = fc(&r, &[a, a2, c]);
    assert_eq!(
        (f[0].shared_with, f[1].shared_with, f[2].shared_with),
        (1, 1, 0)
    );
}

#[test]
fn test_generated_registries_are_not_counted() {
    let r = Repo::new();
    let a = r.branch(
        "fix-a",
        &[("a.cpp", "a1\n"), ("tests/all-sources.txt", "a\n")],
    );
    let b = r.branch(
        "fix-b",
        &[("b.cpp", "b1\n"), ("tests/all-sources.txt", "b\n")],
    );
    r.commit("regen", &[("tests/all-sources.txt", "z\n")]);
    let f = fc(&r, &[a, b]);
    assert_eq!(
        (f[0].overlap.clone(), f[0].shared_with, f[1].shared_with),
        (Vec::<String>::new(), 0, 0)
    );
}

#[test]
fn test_order_puts_exposed_first_and_is_stable() {
    let r = Repo::new();
    let mut all: Vec<Candidate> = (0..3)
        .map(|i| r.branch(&format!("f{i}"), &[(&format!("n{i}.cpp"), "x\n")]))
        .collect();
    all.push(r.branch("hot", &[("a.cpp", "hot\n")]));
    r.commit("base moves", &[("a.cpp", "moved\n")]);
    let fcs = fc(&r, &all);
    let labels: Vec<&str> = forecast::order(&fcs)
        .iter()
        .map(|&i| all[i].unit.as_str())
        .collect();
    assert_eq!(labels, ["hot", "f0", "f1", "f2"]);
}

#[test]
fn test_early_due_needs_enough_stale_and_old_enough() {
    let r = Repo::new();
    let cands: Vec<Candidate> = (0..3)
        .map(|i| r.branch(&format!("s{i}"), &[("a.cpp", &format!("v{i}\n"))]))
        .collect();
    for i in 0..4 {
        r.commit(&format!("move {i}"), &[("a.cpp", &format!("m{i}\n"))]);
    }
    let cfg = FreshnessCfg {
        enabled: true,
        min_stale: 3,
        min_behind: 4,
        min_wait_h: 1.0,
        ..FreshnessCfg::default()
    };
    let old = Utc::now() + Duration::hours(5); // pretend it is five hours later
    let fcs = forecast::forecast(&r.p, "base", &cands, old).unwrap();
    assert!(forecast::early_due(&fcs, &cfg)
        .unwrap()
        .contains("3 waiting branches are stale"));
    assert!(forecast::early_due(
        &fcs,
        &FreshnessCfg {
            min_stale: 4,
            ..cfg.clone()
        }
    )
    .is_none());
    assert!(forecast::early_due(
        &fcs,
        &FreshnessCfg {
            min_behind: 5,
            ..cfg.clone()
        }
    )
    .is_none());
    let young = forecast::forecast(&r.p, "base", &cands, Utc::now()).unwrap();
    assert!(forecast::early_due(&young, &cfg).is_none(), "too young");
}

#[test]
fn test_knob_absent_means_off() {
    let repo = "[repo]\nname = \"zene\"\npath = \"/tmp/zene\"\n";
    let absent: RepoFile =
        parse_file("repo.toml", &format!("{repo}[train]\nmin_candidates = 3\n")).unwrap();
    assert!(absent.train.freshness.is_none());
    let table_without_enabled: RepoFile = parse_file(
        "repo.toml",
        &format!("{repo}[train.freshness]\nmin_stale = 2\n"),
    )
    .unwrap();
    let cfg = table_without_enabled.train.freshness.unwrap();
    assert!(
        !cfg.enabled,
        "a table without enabled is off, as the Python file without enabled is"
    );
    assert!(!FreshnessCfg::default().enabled);
}
