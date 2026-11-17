//! Python test_merge_train_freshness.py, in Rust: the train's freshness gate hooks on a real
//! temporary git repository. Off without the knob, and a failing forecast never stops the train.

use chrono::{Duration, Utc};
use kads_core::config::repo::FreshnessCfg;
use kads_train::forecast::{self, Candidate};
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use tempfile::TempDir;

/// The same small repository helper as conflict_forecast.rs: `base` with a.cpp, b.cpp and c.cpp.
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

#[test]
fn test_off_without_knob() {
    let r = Repo::new();
    let cands = [
        r.branch("a", &[("a.cpp", "1\n")]),
        r.branch("b", &[("b.cpp", "1\n")]),
    ];
    let mut notes = Vec::new();
    let now = Utc::now();
    assert_eq!(
        forecast::gate(&r.p, "base", &cands, None, now, &mut notes),
        (None, None)
    );
    let disabled = FreshnessCfg::default();
    assert_eq!(
        forecast::gate(&r.p, "base", &cands, Some(&disabled), now, &mut notes),
        (None, None)
    );
    assert!(notes.is_empty());
}

#[test]
fn test_gate_returns_reason_and_order_when_enabled() {
    let r = Repo::new();
    // a is exposed on one file the base moved; b on two. Both are 50 commits behind the base.
    let a = r.branch("a", &[("a.cpp", "a1\n")]);
    let b = r.branch("b", &[("b.cpp", "b1\n"), ("c.cpp", "b1\n")]);
    r.commit("base moves a", &[("a.cpp", "moved\n")]);
    r.commit(
        "base moves b and c",
        &[("b.cpp", "moved\n"), ("c.cpp", "moved\n")],
    );
    for i in 0..48 {
        r.commit(&format!("base {i}"), &[("d.cpp", &format!("{i}\n"))]);
    }
    let cands = vec![a, b];
    let later = Utc::now() + Duration::hours(9); // the candidates have waited nine hours
    let enabled = FreshnessCfg {
        enabled: true,
        ..FreshnessCfg::default()
    };
    let mut notes = Vec::new();

    let (cfg, reason) = forecast::gate(&r.p, "base", &cands, Some(&enabled), later, &mut notes);
    assert!(cfg.unwrap().enabled);
    assert!(reason.is_none(), "only 2 stale; the default min_stale is 5");

    let two = FreshnessCfg {
        min_stale: 2,
        ..enabled.clone()
    };
    let (_, reason) = forecast::gate(&r.p, "base", &cands, Some(&two), later, &mut notes);
    assert!(reason.unwrap().contains("2 waiting branches are stale"));

    let idx = forecast::order_indices(&r.p, "base", &cands, later, &mut notes);
    let labels: Vec<&str> = idx.iter().map(|&i| cands[i].unit.as_str()).collect();
    assert_eq!(labels, ["b", "a"]);
    assert!(notes.is_empty());
}

#[test]
fn test_a_failing_forecast_never_stops_the_train() {
    let r = Repo::new();
    let cands = [r.branch("a", &[("a.cpp", "1\n")])];
    let missing = r.p.join("gone"); // not a directory: git cannot run there
    let enabled = FreshnessCfg {
        enabled: true,
        ..FreshnessCfg::default()
    };
    let now = Utc::now();
    let mut notes = Vec::new();
    assert_eq!(
        forecast::gate(&missing, "base", &cands, Some(&enabled), now, &mut notes),
        (None, None)
    );
    assert!(notes
        .iter()
        .any(|n| n.starts_with("freshness gate ignored")));
    assert_eq!(
        forecast::order_indices(&missing, "base", &cands, now, &mut notes),
        vec![0]
    );
    assert!(notes
        .iter()
        .any(|n| n.starts_with("freshness order ignored")));
}
