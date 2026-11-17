//! Per-CLI MCP config writers (DESIGN-ROLES §8, D-33): each session gets a config file that points
//! its CLI at `kads mcp --stdio`, with the session token in the server's environment.
//!
//! UNVERIFIED (D-33): every file format below is written from memory of the CLI's documentation.
//! No real CLI has been run against these files. Each writer says what it assumes. Files are
//! written only inside the session's sandbox directory, never into the repository, and they hold
//! the session token, so they are created mode 0600.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use serde_json::json;

/// What a session needs from its CLI launch: the files written, the extra arguments and the
/// environment that point the CLI at them.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct McpConfig {
    pub files: Vec<PathBuf>,
    /// Extra arguments for the CLI command line.
    pub args: Vec<String>,
    /// Extra environment for the CLI process.
    pub env: BTreeMap<String, String>,
}

/// Write the MCP config for `adapter` into `sandbox_dir` (created when missing). `kads_bin` is the
/// `kads` executable; `token` is the session token, passed to it as `KADS_SESSION`.
/// Adapters without an MCP writer (`fake`, unknown names) are an error, not a silent skip.
pub fn write_mcp_config(
    adapter: &str,
    sandbox_dir: &Path,
    kads_bin: &Path,
    token: &str,
) -> Result<McpConfig, String> {
    if token.is_empty() {
        return Err("session token is empty".into());
    }
    let bin = kads_bin.display().to_string();
    if bin.is_empty() {
        return Err("kads binary path is empty".into());
    }
    fs::create_dir_all(sandbox_dir)
        .map_err(|e| format!("cannot create sandbox {}: {e}", sandbox_dir.display()))?;
    match adapter {
        "claude" => claude(sandbox_dir, &bin, token),
        "opencode" => opencode(sandbox_dir, &bin, token),
        "codex" => codex(sandbox_dir, &bin, token),
        "command" => command(sandbox_dir, &bin, token),
        other => Err(format!("no MCP config writer for adapter `{other}`")),
    }
}

/// Claude Code: `.mcp.json` in the sandbox, passed with `--mcp-config`.
///
/// UNVERIFIED (D-33): from memory, Claude Code reads a `mcpServers` map from a `.mcp.json` file and
/// `--mcp-config <file>` adds such a file for one run. Not checked against the real CLI.
fn claude(sandbox_dir: &Path, bin: &str, token: &str) -> Result<McpConfig, String> {
    let path = sandbox_dir.join(".mcp.json");
    let doc = json!({
        "mcpServers": {
            "kads": {
                "command": bin,
                "args": ["mcp", "--stdio"],
                "env": {"KADS_SESSION": token},
            }
        }
    });
    write_private(&path, &pretty(&doc)?)?;
    Ok(McpConfig {
        args: vec!["--mcp-config".into(), path.display().to_string()],
        files: vec![path],
        env: BTreeMap::new(),
    })
}

/// OpenCode: `opencode.json` in the sandbox, named by `OPENCODE_CONFIG`.
///
/// UNVERIFIED (D-33): from memory, OpenCode reads an `mcp` map whose entries have `type: "local"`,
/// a `command` array, an `environment` map and `enabled`. The `OPENCODE_CONFIG` variable as the way
/// to point it at a file outside the project is also from memory.
fn opencode(sandbox_dir: &Path, bin: &str, token: &str) -> Result<McpConfig, String> {
    let path = sandbox_dir.join("opencode.json");
    let doc = json!({
        "mcp": {
            "kads": {
                "type": "local",
                "command": [bin, "mcp", "--stdio"],
                "environment": {"KADS_SESSION": token},
                "enabled": true,
            }
        }
    });
    write_private(&path, &pretty(&doc)?)?;
    let mut env = BTreeMap::new();
    env.insert("OPENCODE_CONFIG".to_string(), path.display().to_string());
    Ok(McpConfig {
        files: vec![path],
        args: Vec::new(),
        env,
    })
}

/// Codex: `codex-config.toml` in the sandbox, named in `KADS_CODEX_MCP_CONFIG` for the luna-exec
/// wrapper to pass on. The user's real Codex home is never touched.
///
/// UNVERIFIED (D-33): from memory, Codex reads `[mcp_servers.<name>]` tables with `command`, `args`
/// and an inline `env` table. Nothing reads `KADS_CODEX_MCP_CONFIG` yet; the wrapper must do that.
fn codex(sandbox_dir: &Path, bin: &str, token: &str) -> Result<McpConfig, String> {
    let path = sandbox_dir.join("codex-config.toml");
    let text = format!(
        "# UNVERIFIED (D-33): written from memory of the Codex config format.\n\
         [mcp_servers.kads]\n\
         command = {}\n\
         args = [\"mcp\", \"--stdio\"]\n\
         env = {{ KADS_SESSION = {} }}\n",
        toml_string(bin),
        toml_string(token),
    );
    write_private(&path, &text)?;
    let mut env = BTreeMap::new();
    env.insert(
        "KADS_CODEX_MCP_CONFIG".to_string(),
        path.display().to_string(),
    );
    Ok(McpConfig {
        files: vec![path],
        args: Vec::new(),
        env,
    })
}

/// Command adapter: `kads-mcp.json` in the sandbox, a single server entry (`command`, `args`, `env`)
/// that a wrapper such as `clef-run` can read. Its path is named in `KADS_MCP_CONFIG`, and the token
/// is also in `KADS_SESSION`, for a wrapper that prefers the environment.
///
/// UNVERIFIED: the contract is this module's own, not a CLI's. No wrapper has been checked against it.
fn command(sandbox_dir: &Path, bin: &str, token: &str) -> Result<McpConfig, String> {
    let path = sandbox_dir.join("kads-mcp.json");
    let doc = json!({
        "command": bin,
        "args": ["mcp", "--stdio"],
        "env": {"KADS_SESSION": token},
    });
    write_private(&path, &pretty(&doc)?)?;
    let mut env = BTreeMap::new();
    env.insert("KADS_MCP_CONFIG".to_string(), path.display().to_string());
    env.insert("KADS_SESSION".to_string(), token.to_string());
    Ok(McpConfig {
        files: vec![path],
        args: Vec::new(),
        env,
    })
}

fn pretty(doc: &serde_json::Value) -> Result<String, String> {
    serde_json::to_string_pretty(doc).map_err(|e| format!("cannot encode MCP config: {e}"))
}

/// A TOML basic string: quoted, with `\`, `"` and control characters escaped.
fn toml_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 || c as u32 == 0x7f => {
                out.push_str(&format!("\\u{:04X}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Create (or replace) a file that holds a session token: mode 0600, written in full.
fn write_private(path: &Path, text: &str) -> Result<(), String> {
    let _ = fs::remove_file(path);
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .map_err(|e| format!("cannot create {}: {e}", path.display()))?;
    file.write_all(text.as_bytes())
        .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))
        .map_err(|e| format!("cannot chmod {}: {e}", path.display()))
}
