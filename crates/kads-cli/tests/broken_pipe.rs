//! A reader that closes its end of a pipe early must not make `kads` panic. Rust ignores SIGPIPE by
//! default, so without the fix in `main.rs` a `print!` into the closed pipe panics with "failed
//! printing to stdout". With the fix the process ends by the signal (or exits 0), and stderr stays
//! free of panic text. Nothing here opens a network connection.

use std::fs;
use std::io::{BufRead, BufReader};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Extra sandbox profiles, enough output (well over a 64 KiB pipe buffer) that the write after the
/// reader closes is certain to fail.
const PROFILES: usize = 3000;

/// A home with the code-review example, plus many extra sandbox profiles, under the cargo target
/// tmp directory.
fn big_home(name: &str) -> PathBuf {
    let base = Path::new(env!("CARGO_TARGET_TMPDIR")).join("broken_pipe").join(name);
    let _ = fs::remove_dir_all(&base);
    let home = base.join("home");
    let example = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/pipelines/code-review");
    copy_dir(&example, &home);
    let mut extra = String::new();
    for i in 0..PROFILES {
        extra.push_str(&format!("\n[[sandbox]]\nname = \"pipe-profile-{i:04}\"\nbackend = \"none\"\n"));
    }
    let path = home.join("sandboxes.toml");
    let mut body = fs::read_to_string(&path).unwrap();
    body.push_str(&extra);
    fs::write(path, body).unwrap();
    home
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

#[test]
#[cfg(unix)]
fn reading_one_line_then_closing_the_pipe_ends_quietly_without_a_panic() {
    let home = big_home("sandbox-list");
    let mut child = Command::new(env!("CARGO_BIN_EXE_kads"))
        .arg("--home")
        .arg(&home)
        .args(["sandbox", "list"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("run kads");

    // Read one line, then close the read end while the process still has output to write.
    let stdout = child.stdout.take().expect("piped stdout");
    let mut reader = BufReader::new(stdout);
    let mut first = String::new();
    reader.read_line(&mut first).expect("read the first line");
    assert!(first.starts_with("name"), "the header line comes first: {first:?}");
    drop(reader);

    let status = child.wait().expect("wait for kads");
    let mut stderr = String::new();
    if let Some(mut err) = child.stderr.take() {
        use std::io::Read;
        err.read_to_string(&mut stderr).expect("read stderr");
    }
    assert!(!stderr.contains("panicked"), "kads panicked on a closed pipe: {stderr}");
    assert!(!stderr.contains("failed printing"), "{stderr}");
    let by_signal = status.signal() == Some(libc::SIGPIPE);
    assert!(by_signal || status.code() == Some(0), "unexpected exit {status:?}: {stderr}");
}
