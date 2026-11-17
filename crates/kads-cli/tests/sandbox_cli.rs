//! End-to-end tests for `kads sandbox` and the sandbox doctor rule (DESIGN-ROLES §9, D-41). Each test
//! copies the code-review example into a home under the cargo target tmp directory and runs the built
//! `kads` binary against it. The self-check test skips, printing "skipped: bwrap unavailable", when
//! the box cannot create the namespaces. Nothing here opens a network connection.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn kads(home: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_kads"))
        .arg("--home")
        .arg(home)
        .args(args)
        .output()
        .expect("run kads")
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn code(out: &Output) -> i32 {
    out.status.code().expect("exit code")
}

fn copy_dir(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).unwrap();
    for entry in fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        let target = dst.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

/// A fresh copy of the code-review example as a home, under the cargo target tmp directory.
fn home(name: &str) -> PathBuf {
    let base = Path::new(env!("CARGO_TARGET_TMPDIR")).join("sandbox_cli").join(name);
    let _ = fs::remove_dir_all(&base);
    let home = base.join("home");
    let example = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/pipelines/code-review");
    copy_dir(&example, &home);
    home
}

fn append(home: &Path, file: &str, text: &str) {
    let path = home.join(file);
    let mut body = fs::read_to_string(&path).unwrap();
    body.push_str(text);
    fs::write(path, body).unwrap();
}

/// A profile with no backend, which the doctor flags and the self-check skips.
const PLAIN: &str = "\n[[sandbox]]\nname = \"plain\"\nbackend = \"none\"\n";

/// Point the first agent at the `plain` profile, with extra agent lines after it.
fn agent_on_plain(home: &Path, extra_lines: &str) {
    let path = home.join("agents.toml");
    let text = fs::read_to_string(&path).unwrap();
    let start = text.find("sandbox = \"").expect("an agent names a sandbox");
    let end = start + text[start..].find('\n').unwrap();
    let edited = format!("{}sandbox = \"plain\"\n{extra_lines}{}", &text[..start], &text[end + 1..]);
    fs::write(path, edited).unwrap();
    append(home, "sandboxes.toml", PLAIN);
}

#[test]
fn sandbox_list_and_show_name_the_profiles_and_their_agents() {
    let home = home("list-show");
    let out = kads(&home, &["sandbox", "list"]);
    assert_eq!(code(&out), 0, "{}{}", stdout(&out), stderr(&out));
    let text = stdout(&out);
    assert!(text.contains("worktree-rw") && text.contains("read-only-scan"), "{text}");

    let out = kads(&home, &["sandbox", "show", "worktree-rw"]);
    assert_eq!(code(&out), 0, "{}{}", stdout(&out), stderr(&out));
    let text = stdout(&out);
    assert!(text.contains("backend   bwrap"), "{text}");
    assert!(text.contains("mode=fresh"), "{text}");

    let out = kads(&home, &["sandbox", "show", "nowhere"]);
    assert_eq!(code(&out), 1);
}

#[test]
fn sandbox_test_skips_profiles_whose_backend_is_not_probed_here() {
    let home = home("skips");
    append(&home, "sandboxes.toml", PLAIN);
    let out = kads(&home, &["sandbox", "test", "plain"]);
    assert_eq!(code(&out), 0, "{}{}", stdout(&out), stderr(&out));
    assert!(stdout(&out).contains("SKIP  none"), "{}", stdout(&out));
}

#[test]
fn sandbox_test_passes_the_worktree_rw_profile_on_a_temp_instance() {
    if let Err(e) = kads_adapters::sandbox::bwrap_check() {
        println!("skipped: bwrap unavailable (sandbox test): {e}");
        return;
    }
    let home = home("self-test");
    let out = kads(&home, &["sandbox", "test", "worktree-rw"]);
    let text = stdout(&out);
    assert_eq!(code(&out), 0, "{text}{}", stderr(&out));
    assert!(text.contains("PASS  write inside the worktree"), "{text}");
    assert!(text.contains("PASS  write into the repository outside the worktree"), "{text}");
    assert!(text.contains("PASS  write into $HOME"), "{text}");
    assert!(text.contains("PASS  network: only lo visible"), "{text}");
    assert!(!text.contains("FAIL"), "{text}");
}

#[test]
fn sandbox_test_passes_the_read_only_scan_profile_on_a_temp_instance() {
    if let Err(e) = kads_adapters::sandbox::bwrap_check() {
        println!("skipped: bwrap unavailable (sandbox test): {e}");
        return;
    }
    let home = home("self-test-ro");
    let out = kads(&home, &["sandbox", "test", "read-only-scan"]);
    let text = stdout(&out);
    assert_eq!(code(&out), 0, "{text}{}", stderr(&out));
    assert!(text.contains("PASS  write inside the worktree: refused; no file is on the host"), "{text}");
    assert!(text.contains("PASS  write into the repository outside the worktree"), "{text}");
    assert!(text.contains("PASS  write into $HOME"), "{text}");
    assert!(!text.contains("FAIL"), "{text}");
}

#[test]
fn sandbox_test_leaves_no_probe_repository_or_probe_file_behind() {
    if let Err(e) = kads_adapters::sandbox::bwrap_check() {
        println!("skipped: bwrap unavailable (sandbox test): {e}");
        return;
    }
    let home = home("self-test-clean");
    let out = kads(&home, &["sandbox", "test", "worktree-rw"]);
    assert_eq!(code(&out), 0, "{}{}", stdout(&out), stderr(&out));
    // The throwaway repository is built under the instance state directory, and removed afterwards.
    let state = home.join("state");
    let leftovers: Vec<_> = fs::read_dir(&state)
        .map(|d| d.filter_map(Result::ok).map(|e| e.file_name()).collect())
        .unwrap_or_default();
    assert!(
        !leftovers.iter().any(|n| n.to_string_lossy().starts_with("sandbox-test-")),
        "probe repository left behind: {leftovers:?}"
    );
}

#[test]
fn sandbox_show_prints_the_limits_as_key_value_lines() {
    let home = home("show-limits");
    let out = kads(&home, &["sandbox", "show", "worktree-rw"]);
    let text = stdout(&out);
    assert_eq!(code(&out), 0, "{text}{}", stderr(&out));
    assert!(text.contains("  limits\n    cpu_s = 7200\n    mem_gb = 6\n"), "{text}");
    assert!(text.contains("    wall = 90m\n"), "{text}");
    assert!(!text.contains("Limits {"), "the Debug form is gone: {text}");
}

#[test]
fn sandbox_test_exits_1_for_an_unknown_profile() {
    let home = home("unknown");
    let out = kads(&home, &["sandbox", "test", "nowhere"]);
    assert_eq!(code(&out), 1);
}

#[test]
fn doctor_flags_a_none_backend_agent_that_is_not_marked_unsandboxed() {
    let home = home("doctor-bad");
    agent_on_plain(&home, "");
    let out = kads(&home, &["doctor"]);
    let text = stdout(&out);
    assert_eq!(code(&out), 1, "a bad finding exits 1: {text}{}", stderr(&out));
    assert!(
        text.lines().any(|l| l.starts_with("[bad] sandbox:") && l.contains("uses sandbox plain with backend none")),
        "{text}"
    );
}

#[test]
fn doctor_warns_and_names_the_agent_when_a_none_backend_agent_is_unsandboxed() {
    let home = home("doctor-warn");
    agent_on_plain(&home, "unsandboxed = true\nnote = \"reviewed by hand\"\n");
    let out = kads(&home, &["doctor"]);
    let text = stdout(&out);
    assert!(
        text.lines().any(|l| l.starts_with("[warn] sandbox:") && l.contains("runs unsandboxed") && l.contains("reviewed by hand")),
        "{text}"
    );
    assert!(
        !text.lines().any(|l| l.starts_with("[bad] sandbox:")),
        "an agent marked unsandboxed is not bad: {text}"
    );
}
