//! Transports: newline-delimited JSON over stdio (a per-session child process) and over a unix
//! socket (a long-lived supervisor). On the socket, the first line of each connection is the
//! handshake `{"token": "..."}`; the token is checked before any message is served.

use std::fs;
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::fs::FileTypeExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::Arc;
use std::thread;

use serde_json::Value;

use crate::protocol::{self, INVALID_REQUEST, UNAUTHORIZED};
use crate::server::Server;

/// Serve one session's lines: each non-empty line is one message, each reply is one line.
pub fn serve_lines<I, W>(server: &Server, token: &str, lines: I, mut output: W) -> io::Result<()>
where
    I: Iterator<Item = io::Result<String>>,
    W: Write,
{
    for line in lines {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        if let Some(reply) = server.handle_line(token, &line) {
            output.write_all(reply.as_bytes())?;
            output.write_all(b"\n")?;
            output.flush()?;
        }
    }
    Ok(())
}

/// Serve the session whose token is `token` on stdin and stdout until stdin closes.
pub fn serve_stdio(server: &Server, token: &str) -> io::Result<()> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    serve_lines(server, token, stdin.lock().lines(), stdout.lock())
}

/// Bind `path` and serve connections until the listener fails. A stale socket file at `path` is
/// replaced; any other kind of file there is an error, not removed.
pub fn serve_socket(server: Arc<Server>, path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_socket() => fs::remove_file(path)?,
        Ok(_) => {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("{} exists and is not a socket", path.display()),
            ))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    // D-155: a session's run directory is often deeper than sun_path allows.
    serve_listener(server, kads_core::unix_socket::bind(path)?)
}

/// Serve connections on an already bound listener, one thread per connection.
pub fn serve_listener(server: Arc<Server>, listener: UnixListener) -> io::Result<()> {
    for conn in listener.incoming() {
        let Ok(stream) = conn else { continue };
        let server = Arc::clone(&server);
        thread::spawn(move || {
            // A connection that fails mid-way only ends itself; the listener keeps serving.
            let _ = serve_connection(&server, stream);
        });
    }
    Ok(())
}

/// D-155: the session side of the socket transport, `kads mcp --relay <socket>`. The CLI starts it
/// inside the session's jail as its MCP server; it holds no config or store. It connects to the
/// socket the session's KADS process serves outside the jail, sends the handshake with `token`, then
/// passes each line of `input` to the socket and each line from the socket to `output`, until the
/// input ends (the CLI closed the server) or the socket closes.
pub fn relay_session<R, W>(socket: &Path, token: &str, input: R, output: W) -> io::Result<()>
where
    R: BufRead,
    W: Write + Send + 'static,
{
    let conn = kads_core::unix_socket::connect(socket)?;
    let mut to_server = conn.try_clone()?;
    writeln!(to_server, "{}", serde_json::json!({ "token": token }))?;
    let from_server = conn.try_clone()?;
    let back = thread::spawn(move || -> io::Result<()> {
        let mut output = output;
        for line in BufReader::new(from_server).lines() {
            let line = line?;
            output.write_all(line.as_bytes())?;
            output.write_all(b"\n")?;
            output.flush()?;
        }
        Ok(())
    });
    for line in input.lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        if writeln!(to_server, "{line}").is_err() {
            break;
        }
    }
    let _ = conn.shutdown(std::net::Shutdown::Write);
    back.join().unwrap_or(Ok(()))
}

fn serve_connection(server: &Server, stream: UnixStream) -> io::Result<()> {
    let mut writer = stream.try_clone()?;
    let mut lines = BufReader::new(stream).lines();
    let Some(first) = lines.next().transpose()? else {
        return Ok(());
    };
    let token = match serde_json::from_str::<Value>(&first) {
        Ok(v) => match v.get("token").and_then(Value::as_str) {
            Some(t) => t.to_string(),
            None => {
                return refuse(
                    &mut writer,
                    INVALID_REQUEST,
                    "handshake must be {\"token\": \"...\"}",
                )
            }
        },
        Err(e) => {
            return refuse(
                &mut writer,
                INVALID_REQUEST,
                &format!("handshake is not JSON: {e}"),
            )
        }
    };
    if let Err(reason) = server.check_token(&token) {
        return refuse(&mut writer, UNAUTHORIZED, &reason);
    }
    serve_lines(server, &token, lines, writer)
}

fn refuse(writer: &mut UnixStream, code: i64, message: &str) -> io::Result<()> {
    let reply = protocol::error(&Value::Null, code, message);
    writer.write_all(format!("{reply}\n").as_bytes())
}
