//! Parity gate for the classic dispatch read commands (`kads plan`, `kads slots`, `kads why`).
//!
//! For the imported 2026-11-16 legacy state, these commands must keep printing what they printed
//! when the frozen outputs in `spec/parity/` were captured. The store they ran against is ~46 MB,
//! too big to version, so the test looks for a copy at `spec/parity/kads-2026-11-16.db` or
//! `target/parity/kads.db` and skips when neither exists. When it exists, its SHA-256 must match
//! [`BASELINE_SHA256`]. See `spec/parity/README.md` for capture, normalisation and re-blessing.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use sha2::{Digest, Sha256};

/// The clock every compared case runs at (`--now`).
const NOW: &str = "2026-11-16T17:42:20Z";

/// Host resources every compared command runs with, via `KADS_RESOURCES`.
const PINNED_RESOURCES: &str = "ram=64,disk=500,gaming=0";

/// SHA-256 of the baseline store, as recorded in `spec/parity/README.md`.
const BASELINE_SHA256: &str = "885ef0eb3741a95756a89c042514e9b997f3714fe092732ce2c281ccd3d93b01";

/// Frozen file under `spec/parity/` and the arguments that produce it (global flags excluded).
const CASES: &[(&str, &[&str])] = &[
    ("plan.txt", &["plan"]),
    ("plan.json", &["plan", "--json"]),
    ("slots.txt", &["slots"]),
    ("slots.json", &["slots", "--json"]),
    ("why.txt", &["why"]),
    ("why-all.txt", &["why", "--all"]),
    ("why-duet-sonnet-deepseek.txt", &["why", "duet-sonnet-deepseek"]),
    ("why-unit-1247.txt", &["why", "--unit", "1247"]),
    ("why-unit-Q050-498.1.txt", &["why", "--unit", "Q050-498.1"]),
];

/// Lines containing one of these (case-insensitive) may carry live host readings (RAM, disk,
/// gaming). The CLI cannot pin those, so every number on such a line is compared as `<N>`.
const LIVE_MARKERS: &[&str] = &["ram_floor", "disk_floor", "gb", "ram_avail", "disk_free"];

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn parity_dir() -> PathBuf {
    repo_root().join("spec/parity")
}

fn baseline_db() -> Option<PathBuf> {
    let root = repo_root();
    [
        root.join("spec/parity/kads-2026-11-16.db"),
        root.join("target/parity/kads.db"),
    ]
    .into_iter()
    .find(|p| p.is_file())
}

fn sha256_hex(path: &Path) -> String {
    let bytes = std::fs::read(path).expect("read baseline store");
    let mut hasher = Sha256::new();
    hasher.update(&bytes);
    hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// A `kads` command pinned to UTC, so local-time lines render the same on every machine, and to
/// fixed host resources (`KADS_RESOURCES`), so the floor gates do not depend on the host. The
/// frozen baseline was captured with 19.6 GB RAM, above every floor; these values pass every
/// floor too, so the gate outcomes are unchanged.
fn kads_cmd(home: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_kads"));
    cmd.env("TZ", "UTC")
        .env("KADS_RESOURCES", PINNED_RESOURCES)
        .arg("--home")
        .arg(home);
    cmd
}

fn run_at_fixed_clock(home: &Path, args: &[&str]) -> Output {
    kads_cmd(home)
        .arg("--now")
        .arg(NOW)
        .args(args)
        .output()
        .expect("run kads")
}

/// Replace every run of digits (with an optional fraction) by `<N>`.
fn mask_numbers(line: &str) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut out = String::with_capacity(line.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i].is_ascii_digit() {
            while i < chars.len() && chars[i].is_ascii_digit() {
                i += 1;
            }
            if i + 1 < chars.len() && chars[i] == '.' && chars[i + 1].is_ascii_digit() {
                i += 1;
                while i < chars.len() && chars[i].is_ascii_digit() {
                    i += 1;
                }
            }
            out.push_str("<N>");
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    out
}

/// Apply the live-resource normalisation to every line that carries a marker.
fn normalise(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for line in text.split_inclusive('\n') {
        let lower = line.to_ascii_lowercase();
        if LIVE_MARKERS.iter().any(|m| lower.contains(m)) {
            out.push_str(&mask_numbers(line));
        } else {
            out.push_str(line);
        }
    }
    out
}

fn first_difference(expected: &str, actual: &str) -> String {
    let e: Vec<&str> = expected.lines().collect();
    let a: Vec<&str> = actual.lines().collect();
    for i in 0..e.len().max(a.len()) {
        if e.get(i) != a.get(i) {
            return format!(
                "first difference at line {}:\n    frozen: {:?}\n    now:    {:?}",
                i + 1,
                e.get(i),
                a.get(i)
            );
        }
    }
    "line lists are equal; the difference is in trailing newlines".to_string()
}

#[test]
fn frozen_parity_files_present() {
    for (file, _) in CASES {
        let path = parity_dir().join(file);
        let len = std::fs::metadata(&path)
            .unwrap_or_else(|e| panic!("{}: {e}", path.display()))
            .len();
        assert!(len > 0, "{} is empty", path.display());
    }
    assert!(
        parity_dir().join("README.md").is_file(),
        "spec/parity/README.md is missing"
    );
}

#[test]
fn classic_parity_2026_11_16() {
    let Some(db) = baseline_db() else {
        println!("parity baseline DB missing; skipped");
        return;
    };
    assert_eq!(
        sha256_hex(&db),
        BASELINE_SHA256,
        "{} is not the baseline store recorded in spec/parity/README.md",
        db.display()
    );

    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let init = kads_cmd(&home).arg("init").output().expect("run kads init");
    assert_eq!(
        init.status.code(),
        Some(0),
        "init failed: {}",
        String::from_utf8_lossy(&init.stderr)
    );
    let state = home.join("state");
    std::fs::create_dir_all(&state).unwrap();
    std::fs::copy(&db, state.join("kads.db")).expect("copy baseline store into temp home");

    let mut failures = Vec::new();
    for &(file, args) in CASES {
        let out = run_at_fixed_clock(&home, args);
        assert_eq!(
            out.status.code(),
            Some(0),
            "kads {args:?} exited with {:?}: {}",
            out.status.code(),
            String::from_utf8_lossy(&out.stderr)
        );
        let frozen = std::fs::read_to_string(parity_dir().join(file))
            .unwrap_or_else(|e| panic!("frozen {file}: {e}"));
        let expected = normalise(&frozen);
        let actual = normalise(&String::from_utf8_lossy(&out.stdout));
        if expected != actual {
            failures.push(format!("{file}: {}", first_difference(&expected, &actual)));
        }
    }
    assert!(
        failures.is_empty(),
        "parity broken for {} case(s):\n{}",
        failures.len(),
        failures.join("\n")
    );
}
