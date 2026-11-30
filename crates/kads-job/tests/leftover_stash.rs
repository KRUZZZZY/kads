//! D-185: leftover edits are set aside even when an earlier session left an intent-to-add entry,
//! and a tree that still cannot be stashed loses nothing.
//!
//! The incident (2026-11-28 22:37-23:41): `kads-new-p8-89` held a file added with `git add -N`
//! (an empty blob in the index, the real content on disk). `git stash push -u` fails on such a tree
//! with "Entry '...' not uptodate. Cannot merge.", so every start of the unit failed before its
//! session began, 20+ times across three lanes and two accounts.

use std::fs;
use std::path::Path;
use std::process::Command;

use kads_job::checks;

fn git(cwd: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(["-c", "user.name=test", "-c", "user.email=test@localhost", "-c", "commit.gpgsign=false"])
        .args(args)
        .current_dir(cwd)
        .output()
        .expect("spawn git");
    assert!(out.status.success(), "git {args:?} failed: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let wt = dir.path().join("wt");
    fs::create_dir_all(&wt).unwrap();
    git(&wt, &["init", "-q", "-b", "main"]);
    fs::write(wt.join("a.txt"), "one\n").unwrap();
    git(&wt, &["add", "a.txt"]);
    git(&wt, &["commit", "-q", "-m", "base"]);
    dir
}

#[test]
fn an_intent_to_add_entry_no_longer_blocks_the_pre_fix_stash() {
    let dir = repo();
    let wt = dir.path().join("wt");
    let run_dir = dir.path().join("run");
    fs::write(wt.join("a.txt"), "one\ntwo\n").unwrap();
    fs::write(wt.join("new.h"), "// real content\nint x;\n").unwrap();
    git(&wt, &["add", "-N", "new.h"]);

    // The situation as it was: git cannot stash this tree.
    let plain = Command::new("git").args(["stash", "push", "-u", "-m", "probe"]).current_dir(&wt).output().unwrap();
    assert!(!plain.status.success(), "git stash unexpectedly worked on an intent-to-add tree");
    assert!(String::from_utf8_lossy(&plain.stderr).contains("not uptodate"), "{}", String::from_utf8_lossy(&plain.stderr));
    assert_eq!(git(&wt, &["stash", "list"]), "");

    assert!(checks::set_aside_leftovers(&wt, &run_dir).unwrap());

    assert!(git(&wt, &["stash", "list"]).contains("kads-pre"));
    assert_eq!(git(&wt, &["status", "--porcelain"]), "", "tree is clean after the stash");
    let patch = fs::read_to_string(run_dir.join("pre-leftover.patch")).unwrap();
    assert!(patch.contains("new.h") && patch.contains("int x;"), "the patch carries the new file's content: {patch}");
    // The stash holds the real content, not the empty blob.
    assert_eq!(git(&wt, &["show", "stash@{0}:new.h"]), "// real content\nint x;");
    assert_eq!(git(&wt, &["show", "stash@{0}:a.txt"]), "one\ntwo");
}

#[test]
fn a_clean_tree_is_not_stashed() {
    let dir = repo();
    let wt = dir.path().join("wt");
    assert!(!checks::set_aside_leftovers(&wt, &dir.path().join("run")).unwrap());
    assert_eq!(git(&wt, &["stash", "list"]), "");
}

#[test]
fn a_stash_that_still_fails_saves_every_file_and_names_the_marker() {
    let dir = repo();
    let wt = dir.path().join("wt");
    let run_dir = dir.path().join("run");
    // An unmerged index: git refuses to stash it ("needs merge").
    git(&wt, &["checkout", "-q", "-b", "side"]);
    fs::write(wt.join("a.txt"), "side\n").unwrap();
    git(&wt, &["commit", "-q", "-am", "side"]);
    git(&wt, &["checkout", "-q", "main"]);
    fs::write(wt.join("a.txt"), "main\n").unwrap();
    git(&wt, &["commit", "-q", "-am", "main"]);
    let merge = Command::new("git").args(["merge", "side"]).current_dir(&wt).output().unwrap();
    assert!(!merge.status.success(), "the merge was meant to conflict");
    fs::write(wt.join("untracked.txt"), "keep me\n").unwrap();

    let err = checks::set_aside_leftovers(&wt, &run_dir).unwrap_err();
    let text = format!("{err:#}");
    assert!(text.starts_with(checks::LEFTOVER_STUCK), "{text}");
    assert!(text.contains("pre-leftover-rescue.tar"), "{text}");

    // Nothing was lost: the rescue tar has the conflicted file and the untracked one.
    let tar = run_dir.join("pre-leftover-rescue.tar");
    let listing = Command::new("tar").arg("-tf").arg(&tar).output().unwrap();
    let names = String::from_utf8_lossy(&listing.stdout).into_owned();
    assert!(names.contains("a.txt") && names.contains("untracked.txt"), "{names}");
    assert_eq!(fs::read_to_string(wt.join("untracked.txt")).unwrap(), "keep me\n");
    assert!(fs::read_to_string(wt.join("a.txt")).unwrap().contains("<<<<<<<"));
}

#[test]
fn the_marker_is_not_a_machine_failure() {
    // A stuck tree must not pause every start on the machine (D-162): classify names no cause.
    let text = format!(
        "{}: git stash push -u -m kads-pre failed: error: Entry 'x' not uptodate. Cannot merge.; 3 file(s) saved to /r/pre-leftover-rescue.tar",
        checks::LEFTOVER_STUCK
    );
    assert!(kads_job::infra::classify(&text).is_none());
}
