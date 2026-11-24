//! Unix sockets at long paths (D-155). `sun_path` holds 108 bytes, and a session's run directory
//! (`<home>/state/runs/<unit>/01-<step>/children/NN-session/`) is often longer than that: the 2026-11-24
//! train-sol runs were 124 bytes with `delegate.sock`, so no train-sol session could have had a
//! delegate. A path longer than [`SHORT_MAX`] is reached through its open directory instead:
//! `/proc/self/fd/<dirfd>/<name>`, which the kernel resolves through the descriptor (bind and
//! connect both walk the path). Inside a bwrap jail `/proc` is mounted, and the directory is the one
//! the jail binds at the same path, so a relay in the jail reaches a socket bound outside it.

use std::fs::File;
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};

/// Longest socket path used as it is (sun_path is 108 bytes with its NUL; a little margin).
pub const SHORT_MAX: usize = 100;

/// Runs `f` with a path to `path` that fits in `sun_path`: `path` itself when short, else
/// `/proc/self/fd/<fd>/<name>` through its open parent directory (kept open while `f` runs).
fn with_short<T>(path: &Path, f: impl FnOnce(&Path) -> io::Result<T>) -> io::Result<T> {
    if path.as_os_str().len() <= SHORT_MAX {
        return f(path);
    }
    let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("{}: not a socket path", path.display())));
    };
    let dir = File::open(if dir.as_os_str().is_empty() { Path::new(".") } else { dir })?;
    let short = PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd())).join(name);
    if short.as_os_str().len() > SHORT_MAX {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("{}: socket name too long", path.display())));
    }
    f(&short)
}

/// Bind a listener at `path`, however long the path is.
pub fn bind(path: &Path) -> io::Result<UnixListener> {
    with_short(path, |p| UnixListener::bind(p))
}

/// Connect to the socket at `path`, however long the path is.
pub fn connect(path: &Path) -> io::Result<UnixStream> {
    with_short(path, |p| UnixStream::connect(p))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};

    #[test]
    fn a_socket_deeper_than_sun_path_binds_and_connects() {
        let base = std::env::temp_dir().join(format!("kads-sock-{}", std::process::id()));
        let deep = base.join("state/runs/train-watch-20261124045218-3cb5/01-train-watch/children/01-session");
        std::fs::create_dir_all(&deep).unwrap();
        let path = deep.join("delegate.sock");
        assert!(path.as_os_str().len() > 108, "the test path must be longer than sun_path");
        assert!(UnixListener::bind(&path).is_err(), "a plain bind of a long path fails");
        let listener = bind(&path).unwrap();
        assert!(path.exists(), "the socket is at the long path itself");
        let t = std::thread::spawn(move || {
            let (conn, _) = listener.accept().unwrap();
            let mut line = String::new();
            BufReader::new(&conn).read_line(&mut line).unwrap();
            (&conn).write_all(format!("echo {line}").as_bytes()).unwrap();
        });
        let mut c = connect(&path).unwrap();
        c.write_all(b"hello\n").unwrap();
        let mut back = String::new();
        BufReader::new(&c).read_line(&mut back).unwrap();
        t.join().unwrap();
        assert_eq!(back, "echo hello\n");
        // A short path is used as it is.
        let short = std::env::temp_dir().join(format!("k{}.sock", std::process::id()));
        let _ = std::fs::remove_file(&short);
        let l = bind(&short).unwrap();
        drop(l);
        let _ = std::fs::remove_file(&short);
        let _ = std::fs::remove_dir_all(&base);
    }
}
