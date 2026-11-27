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

pub mod btrfs;
pub mod net;

pub use btrfs::BtrfsSpace;

/// Free space a new session can count on at `path`, in GiB: `statvfs` free space, and on btrfs
/// the lower of that and the data space the chunk allocation still allows (D-163: `statvfs` counts
/// space btrfs cannot allocate once every byte of the device belongs to a chunk). Any other
/// filesystem reads exactly [`statvfs_free_gb`].
pub fn free_disk_gb(path: &Path) -> Option<f64> {
    let raw = statvfs_free_gb(path)?;
    Some(match btrfs::space(path) {
        Some(s) => raw.min(s.data_free_gb()),
        None => raw,
    })
}

/// The btrfs allocation of the filesystem holding `path` (D-163); None when it is not btrfs or
/// sysfs cannot be read.
pub fn btrfs_space(path: &Path) -> Option<BtrfsSpace> {
    btrfs::space(path)
}

/// Free space available to unprivileged users on the filesystem holding `path`, in GiB (`statvfs`).
pub fn statvfs_free_gb(path: &Path) -> Option<f64> {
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

/// `some avg60` of `/proc/pressure/memory`, in percent. None when the file is missing or unreadable
/// (a kernel without PSI).
pub fn memory_psi_some_avg60() -> Option<f64> {
    parse_psi_some_avg60(&std::fs::read_to_string("/proc/pressure/memory").ok()?)
}

/// The `avg60` of the `some` line of a PSI file.
pub fn parse_psi_some_avg60(text: &str) -> Option<f64> {
    let line = text.lines().find(|l| l.starts_with("some "))?;
    line.split_whitespace().find_map(|f| f.strip_prefix("avg60=")).and_then(|v| v.parse().ok())
}

/// A slice's memory limit and use, in GiB, as admission reads them (D-135).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct SliceMemory {
    /// `MemoryHigh`, else `MemoryMax` when only that is set. None: unlimited or unreadable.
    pub high_gb: Option<f64>,
    /// Anonymous memory of the slice (`memory.stat` `anon`: every session unit in it, page cache
    /// left out, since `MemAvailable` already counts that as available). None: unreadable (the
    /// slice has not been created yet, or no cgroup v2).
    pub anon_gb: Option<f64>,
}

/// The cgroup directory systemd gives a user slice: `a-b-c.slice` nests as
/// `a.slice/a-b.slice/a-b-c.slice` under the user manager's cgroup.
pub fn slice_cgroup_rel(slice: &str) -> Option<String> {
    let stem = slice.strip_suffix(".slice")?;
    if stem.is_empty() || stem == "-" {
        return None;
    }
    let parts: Vec<&str> = stem.split('-').collect();
    let mut out = Vec::new();
    for i in 1..=parts.len() {
        out.push(format!("{}.slice", parts[..i].join("-")));
    }
    Some(out.join("/"))
}

/// The user manager's cgroup directory (`.../user@<uid>.service`): from this process's own cgroup
/// when it runs under it, else the standard path for the current uid.
fn user_manager_cgroup() -> std::path::PathBuf {
    let own = std::fs::read_to_string("/proc/self/cgroup").unwrap_or_default();
    for line in own.lines() {
        let Some(path) = line.strip_prefix("0::") else { continue };
        if let Some(i) = path.find("/user@") {
            let rest = &path[i + 1..];
            let end = rest.find('/').map_or(path.len(), |j| i + 1 + j);
            return Path::new("/sys/fs/cgroup").join(path[..end].trim_start_matches('/'));
        }
    }
    // SAFETY: getuid has no failure mode.
    let uid = unsafe { libc::getuid() };
    Path::new("/sys/fs/cgroup").join(format!("user.slice/user-{uid}.slice/user@{uid}.service"))
}

fn read_bytes_gb(path: &Path) -> Option<f64> {
    let text = std::fs::read_to_string(path).ok()?;
    let t = text.trim();
    if t == "max" {
        return None;
    }
    t.parse::<f64>().ok().map(|b| b / GIB)
}

/// Read `slice`'s `MemoryHigh` and current use from its cgroup; when the cgroup is absent, the
/// limit from `systemctl --user show` (`systemctl` names the program).
pub fn slice_memory(slice: &str, systemctl: &str) -> SliceMemory {
    let mut out = SliceMemory::default();
    if let Some(rel) = slice_cgroup_rel(slice) {
        let dir = user_manager_cgroup().join(rel);
        if dir.is_dir() {
            out.high_gb = read_bytes_gb(&dir.join("memory.high")).or_else(|| read_bytes_gb(&dir.join("memory.max")));
            out.anon_gb = std::fs::read_to_string(dir.join("memory.stat")).ok().and_then(|t| parse_stat_anon_gb(&t));
            return out;
        }
    }
    let argv: Vec<String> =
        [systemctl, "--user", "show", slice, "-p", "MemoryHigh", "-p", "MemoryMax"].iter().map(|s| s.to_string()).collect();
    if let Ok(c) = run_capture(&argv, Duration::from_secs(5)) {
        if c.success {
            out.high_gb = parse_show_limit(&c.stdout, "MemoryHigh").or_else(|| parse_show_limit(&c.stdout, "MemoryMax"));
        }
    }
    out
}

/// The `anon` line of a cgroup `memory.stat`, in GiB.
pub fn parse_stat_anon_gb(text: &str) -> Option<f64> {
    let v = text.lines().find_map(|l| l.strip_prefix("anon "))?;
    v.trim().parse::<f64>().ok().map(|b| b / GIB)
}

/// A byte limit from `systemctl show` output (`Key=<bytes>`); `infinity` or absent is None.
pub fn parse_show_limit(text: &str, key: &str) -> Option<f64> {
    let v = text.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix('='))?;
    v.trim().parse::<f64>().ok().filter(|b| b.is_finite()).map(|b| b / GIB)
}

#[cfg(test)]
mod admission_reading_tests {
    use super::*;

    #[test]
    fn psi_avg60_of_the_some_line() {
        let t = "some avg10=0.07 avg60=1.12 avg300=0.76 total=37461276\nfull avg10=0.07 avg60=1.08 avg300=0.72 total=1\n";
        assert_eq!(parse_psi_some_avg60(t), Some(1.12));
        assert_eq!(parse_psi_some_avg60("full avg60=3.0\n"), None);
    }

    #[test]
    fn a_dashed_slice_nests_under_its_parents() {
        assert_eq!(slice_cgroup_rel("kads-sessions.slice").as_deref(), Some("kads.slice/kads-sessions.slice"));
        assert_eq!(slice_cgroup_rel("a.slice").as_deref(), Some("a.slice"));
        assert_eq!(slice_cgroup_rel("x.service"), None);
    }

    #[test]
    fn anon_is_read_from_memory_stat() {
        assert_eq!(parse_stat_anon_gb("anon 2147483648\nfile 7000000000\nanon_thp 0\n"), Some(2.0));
        assert_eq!(parse_stat_anon_gb("file 1\n"), None);
    }

    #[test]
    fn show_limits_read_bytes_and_infinity_is_none() {
        let t = "MemoryHigh=17179869184\nMemoryMax=infinity\n";
        assert_eq!(parse_show_limit(t, "MemoryHigh"), Some(16.0));
        assert_eq!(parse_show_limit(t, "MemoryMax"), None);
    }
}
