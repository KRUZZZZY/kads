//! Host resources: available RAM, free disk, and whether a gaming session is active.

use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use kads_core::config::repo::Resources;

const GIB: f64 = 1024.0 * 1024.0 * 1024.0;

/// `MemAvailable` from /proc/meminfo, in GiB. None if unreadable (callers fail closed).
pub fn available_ram_gb() -> Option<f64> {
    let text = std::fs::read_to_string("/proc/meminfo").ok()?;
    let line = text.lines().find(|l| l.starts_with("MemAvailable:"))?;
    let kib: f64 = line.split_whitespace().nth(1)?.parse().ok()?;
    Some(kib * 1024.0 / GIB)
}

/// Free space available to unprivileged users on the filesystem holding `path`, in GiB.
pub fn free_disk_gb(path: &Path) -> Option<f64> {
    let c_path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    // SAFETY: statvfs fills the zeroed struct on success; the path is NUL-terminated.
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::statvfs(c_path.as_ptr(), &mut st) };
    if rc != 0 {
        return None;
    }
    Some((st.f_bavail as f64) * (st.f_frsize as f64) / GIB)
}

/// Output of a finished captured command.
pub(crate) struct Captured {
    pub success: bool,
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

/// Run `argv` directly (no shell), capturing stdout and stderr, killing it after `timeout`.
pub(crate) fn run_capture(argv: &[String], timeout: Duration) -> Result<Captured, String> {
    let (prog, args) = argv.split_first().ok_or_else(|| "empty command".to_string())?;
    let mut child = Command::new(prog)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot run {prog}: {e}"))?;
    let out_rx = spawn_reader(child.stdout.take());
    let err_rx = spawn_reader(child.stderr.take());

    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if started.elapsed() >= timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!("{prog} timed out after {}s", timeout.as_secs()));
                }
                thread::sleep(Duration::from_millis(20));
            }
            Err(e) => {
                let _ = child.kill();
                return Err(format!("waiting for {prog} failed: {e}"));
            }
        }
    };
    let grace = Duration::from_secs(2);
    Ok(Captured {
        success: status.success(),
        code: status.code(),
        stdout: out_rx.recv_timeout(grace).unwrap_or_default(),
        stderr: err_rx.recv_timeout(grace).unwrap_or_default(),
    })
}

fn spawn_reader<R: Read + Send + 'static>(pipe: Option<R>) -> mpsc::Receiver<String> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut pipe) = pipe {
            let _ = pipe.read_to_end(&mut buf);
        }
        let _ = tx.send(String::from_utf8_lossy(&buf).into_owned());
    });
    rx
}

/// True when the gaming check command reports "is active" on stdout. An empty command, a failed
/// run or a timeout reads as not active.
pub fn gaming_active(cmd: &[String]) -> bool {
    if cmd.is_empty() {
        return false;
    }
    match run_capture(cmd, Duration::from_secs(5)) {
        Ok(c) => c.stdout.contains("is active"),
        Err(_) => false,
    }
}

/// The RAM floor in GiB: the gaming floor while a gaming session is active, else the normal floor.
pub fn ram_floor(cfg: &Resources, gaming: bool) -> f64 {
    if gaming {
        cfg.ram_floor_gaming_gb
    } else {
        cfg.ram_floor_gb
    }
}
