//! Difficulty bands (D-95) end to end on the fake adapter: a home with five banded lanes, units
//! added through `kads unit add`, and the starts read back from `kads plan --json`, with `kads why`
//! and `kads agents` showing the band. No model is called.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;

const NOW: &str = "2026-11-16T12:00:00Z";

fn kads(home: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_kads"))
        .arg("--home")
        .arg(home)
        .arg("--now")
        .arg(NOW)
        .args(args)
        .output()
        .expect("run kads")
}

fn out(o: &Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr))
}

fn lane(name: &str, band: &str) -> String {
    format!(
        "[[lane]]\nname = \"{name}\"\nrunner = {{ model = \"fake-m\" }}\nband = \"{band}\"\nmax_open = 1\ncost_rank = 1\nneeds = {{ ram_gb = 0.0 }}\n\n"
    )
}

fn home() -> (tempfile::TempDir, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&repo).unwrap();
    let w = |f: &str, t: &str| fs::write(home.join(f), t).unwrap();
    w(
        "repo.toml",
        &format!(
            "[repo]\nname = \"f\"\npath = \"{}\"\nbase_branch = \"main\"\nfix_base = \"main\"\nworktree_root = \"{}\"\n\n[resources]\nnetwork_gate = false\nram_floor_gb = 0.0\ndisk_floor_gb = 0.0\nbtrfs_metadata_floor_gb = 0.0\nbtrfs_unallocated_floor_gb = 0.0\n",
            repo.display(),
            tmp.path().join("wt").display()
        ),
    );
    w("providers.toml", "[[provider]]\nname = \"fakep\"\nadapter = \"fake\"\n\n[[model]]\nid = \"fake-m\"\nprovider = \"fakep\"\n");
    w(
        "lanes.toml",
        &[
            lane("low", "bottom"),
            lane("mid-a", "medium"),
            lane("mid-b", "medium"),
            lane("top-a", "top"),
            lane("top-b", "top"),
        ]
        .concat(),
    );
    w(
        "policy.toml",
        "[global]\nmax_concurrent = 3\n\n[queue]\nmode = \"single\"\n\n[bands]\ndefault = \"medium\"\ntakeover_after = \"30m\"\n\n[[band]]\nname = \"bottom\"\nbelow = 0.35\n\n[[band]]\nname = \"medium\"\nbelow = 0.65\n\n[[band]]\nname = \"top\"\n",
    );
    (tmp, home)
}

fn add(home: &Path, id: &str, pct: &str) {
    let o = kads(home, &["unit", "add", id, "--kind", "bug", "--title", "t", "--pct", pct]);
    assert!(o.status.success(), "unit add: {}", out(&o));
}

/// Lanes that would start, sorted, from `kads plan --json`.
fn starts(home: &Path) -> Vec<String> {
    let o = kads(home, &["plan", "--json"]);
    assert!(o.status.success(), "plan: {}", out(&o));
    let v: Value = serde_json::from_slice(&o.stdout).expect("plan json");
    let mut lanes: Vec<String> = v["starts"]
        .as_array()
        .unwrap_or_else(|| panic!("no starts in {v}"))
        .iter()
        .map(|s| s["lane"].as_str().unwrap().to_string())
        .collect();
    lanes.sort();
    lanes
}

#[test]
fn the_sequence_of_starts_follows_the_bands() {
    let (_tmp, home) = home();
    for (id, pct) in [("L1", "0.1"), ("L2", "0.2"), ("M1", "0.5"), ("M2", "0.6"), ("T1", "0.9"), ("T2", "0.95")] {
        add(&home, id, pct);
    }
    // Every band has work: one session each.
    let s = starts(&home);
    assert_eq!(s.len(), 3, "{s:?}");
    assert!(s.contains(&"low".to_string()));
    assert_eq!(s.iter().filter(|l| l.starts_with("mid")).count(), 1);
    assert_eq!(s.iter().filter(|l| l.starts_with("top")).count(), 1);

    // The easy work is done (dropped from the queue): two medium and one top.
    for id in ["L1", "L2"] {
        let o = kads(&home, &["unit", "set-status", id, "dropped", "--reason", "done in test"]);
        assert!(o.status.success(), "drop: {}", out(&o));
    }
    let s = starts(&home);
    assert_eq!(s.iter().filter(|l| l.starts_with("mid")).count(), 2, "{s:?}");
    assert_eq!(s.iter().filter(|l| l.starts_with("top")).count(), 1, "{s:?}");
    assert!(!s.contains(&"low".to_string()));

    // `kads why` names the band of a lane and the real reason the bottom lane waits (no work of its
    // band, P0-2); the medium lanes say they borrowed its slot.
    let o = kads(&home, &["why", "low"]);
    let text = out(&o);
    assert!(text.contains("band:   bottom"), "{text}");
    assert!(text.contains("BLOCKED at queue_has_work_for_tiers"), "{text}");
    let o = kads(&home, &["why"]);
    assert!(out(&o).contains("borrowed 1 from bottom"), "{}", out(&o));
    let o = kads(&home, &["why", "mid-a"]);
    assert!(out(&o).contains("band:   medium"), "{}", out(&o));
}
