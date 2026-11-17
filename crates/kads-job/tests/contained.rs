//! Containment of the merge train's commands (`sh_contained`): timeout and leftover kills,
//! the per-process memory budget. Linux only, like the containment itself.
#![cfg(target_os = "linux")]

use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use kads_job::checks::{sh_contained, RESOURCE_RC};
use tempfile::TempDir;

/// Whether `pid` is gone or a zombie. Polls for up to about one second.
fn assert_dead(pid: i32) {
    let deadline = Instant::now() + Duration::from_secs(1);
    loop {
        match fs::read_to_string(format!("/proc/{pid}/stat")) {
            Err(_) => return,
            Ok(stat) => {
                let state = stat.rsplit_once(')').map(|(_, r)| r.trim_start().chars().next());
                if state == Some(Some('Z')) {
                    return;
                }
            }
        }
        if Instant::now() >= deadline {
            unsafe {
                libc::kill(pid, libc::SIGKILL);
            }
            panic!("child {pid} survived cleanup");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn read_pid(dir: &Path) -> i32 {
    fs::read_to_string(dir.join("pid")).unwrap().trim().parse().unwrap()
}

#[test]
fn test_preserves_exit_code() {
    let t = TempDir::new().unwrap();
    let c = sh_contained("exit 7", t.path(), Duration::from_secs(10), &t.path().join("log"), 0);
    assert_eq!(c.cmd.rc, 7);
    assert!(!c.cmd.timed_out);
    assert!(c.resource_failure.is_none());
}

#[test]
fn test_timeout_kills_descendant_in_separate_process_group() {
    let t = TempDir::new().unwrap();
    let log = t.path().join("log");
    let body = "python3 -c 'import subprocess,time\n\
p=subprocess.Popen([\"sleep\",\"60\"],process_group=0)\n\
open(\"pid\",\"w\").write(str(p.pid))\n\
time.sleep(60)'";
    let c = sh_contained(body, t.path(), Duration::from_millis(700), &log, 0);
    assert_eq!(c.cmd.rc, 124);
    assert!(c.cmd.timed_out);
    let text = fs::read_to_string(&log).unwrap();
    assert!(text.contains("TRAIN COMMAND TIMEOUT"), "{text}");
    assert_dead(read_pid(t.path()));
}

#[test]
fn test_normal_exit_kills_leftover_descendant() {
    let t = TempDir::new().unwrap();
    let body = "python3 -c 'import subprocess\n\
p=subprocess.Popen([\"sleep\",\"60\"])\n\
open(\"pid\",\"w\").write(str(p.pid))'";
    let c = sh_contained(body, t.path(), Duration::from_secs(30), &t.path().join("log"), 0);
    assert_eq!(c.cmd.rc, 0);
    assert_dead(read_pid(t.path()));
}

#[test]
fn test_runaway_memory_is_a_failure() {
    let t = TempDir::new().unwrap();
    let log = t.path().join("log");
    let body = "python3 -c 'import time\nx=bytearray(96*1024*1024)\ntime.sleep(60)'";
    let c = sh_contained(body, t.path(), Duration::from_secs(30), &log, 48);
    assert_eq!(c.cmd.rc, RESOURCE_RC);
    assert_ne!(c.cmd.rc, 0);
    assert!(c.resource_failure.is_some());
    let text = fs::read_to_string(&log).unwrap();
    assert!(text.contains("TRAIN RESOURCE FAILURE"), "{text}");
}
