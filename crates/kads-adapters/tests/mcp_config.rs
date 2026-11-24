//! MCP config writers: each file parses in its own format and carries the session token; nothing is
//! written outside the sandbox directory; the files are private. The formats are UNVERIFIED against
//! the real CLIs (D-33), so these tests check the shape written, not the CLI's acceptance.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use kads_adapters::{write_mcp_config, write_mcp_config_relay};
use serde_json::Value;

const TOKEN: &str = "ab12cd34ef56ab12cd34ef56ab12cd34ef56ab12cd34ef56ab12cd34ef56ab12";
const BIN: &str = "/opt/kads/bin/kads";

/// A base directory holding `sandbox/` (where files may go) and `repo/` (which must stay empty).
struct Layout {
    _tmp: tempfile::TempDir,
    base: PathBuf,
    sandbox: PathBuf,
    repo: PathBuf,
}

fn layout() -> Layout {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path().to_path_buf();
    let sandbox = base.join("sandbox");
    let repo = base.join("repo");
    fs::create_dir_all(&repo).unwrap();
    Layout {
        _tmp: tmp,
        base,
        sandbox,
        repo,
    }
}

/// Every path under `dir`, relative to `dir`, sorted.
fn tree(dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    if !dir.exists() {
        return out;
    }
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for entry in fs::read_dir(&d).unwrap() {
            let p = entry.unwrap().path();
            out.push(p.strip_prefix(dir).unwrap().display().to_string());
            if p.is_dir() {
                stack.push(p);
            }
        }
    }
    out.sort();
    out
}

fn assert_nothing_outside_sandbox(l: &Layout) {
    assert!(tree(&l.repo).is_empty(), "repo gained files: {:?}", tree(&l.repo));
    let base_entries: Vec<String> = fs::read_dir(&l.base)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    let mut names = base_entries;
    names.sort();
    assert_eq!(names, vec!["repo".to_string(), "sandbox".to_string()]);
}

fn assert_private(path: &Path) {
    let mode = fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "{} is mode {mode:o}", path.display());
}

#[test]
fn claude_writes_mcp_json_and_passes_it_with_mcp_config() {
    let l = layout();
    let cfg = write_mcp_config("claude", &l.sandbox, Path::new(BIN), TOKEN).unwrap();

    let path = l.sandbox.join(".mcp.json");
    assert_eq!(cfg.files, vec![path.clone()]);
    assert_eq!(cfg.args, vec!["--mcp-config".to_string(), path.display().to_string()]);
    assert!(cfg.env.is_empty());

    let doc: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    let kads = &doc["mcpServers"]["kads"];
    assert_eq!(kads["command"], BIN);
    assert_eq!(kads["args"], serde_json::json!(["mcp", "--stdio"]));
    assert_eq!(kads["env"]["KADS_SESSION"], TOKEN);
    assert_private(&path);
    assert_nothing_outside_sandbox(&l);
}

#[test]
fn opencode_writes_opencode_json_and_points_at_it() {
    let l = layout();
    let cfg = write_mcp_config("opencode", &l.sandbox, Path::new(BIN), TOKEN).unwrap();

    let path = l.sandbox.join("opencode.json");
    assert_eq!(cfg.files, vec![path.clone()]);
    assert!(cfg.args.is_empty());
    assert_eq!(cfg.env.get("OPENCODE_CONFIG"), Some(&path.display().to_string()));

    let doc: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    let kads = &doc["mcp"]["kads"];
    assert_eq!(kads["type"], "local");
    assert_eq!(kads["command"], serde_json::json!([BIN, "mcp", "--stdio"]));
    assert_eq!(kads["environment"]["KADS_SESSION"], TOKEN);
    assert_eq!(kads["enabled"], true);
    assert_private(&path);
    assert_nothing_outside_sandbox(&l);
}

#[test]
fn codex_writes_a_toml_file_and_names_it_in_the_environment() {
    let l = layout();
    let cfg = write_mcp_config("codex", &l.sandbox, Path::new(BIN), TOKEN).unwrap();

    let path = l.sandbox.join("codex-config.toml");
    assert_eq!(cfg.files, vec![path.clone()]);
    assert!(cfg.args.is_empty());
    assert_eq!(
        cfg.env.get("KADS_CODEX_MCP_CONFIG"),
        Some(&path.display().to_string())
    );

    let doc: toml::Table = toml::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    let kads = doc["mcp_servers"]["kads"].as_table().unwrap();
    assert_eq!(kads["command"].as_str(), Some(BIN));
    assert_eq!(kads["args"].as_array().unwrap().len(), 2);
    assert_eq!(kads["env"]["KADS_SESSION"].as_str(), Some(TOKEN));
    assert_private(&path);
    assert_nothing_outside_sandbox(&l);
}

#[test]
fn awkward_binary_paths_stay_parseable() {
    let l = layout();
    let odd = Path::new("/opt/kads \"quoted\"\\bin/kads");
    write_mcp_config("codex", &l.sandbox, odd, TOKEN).unwrap();
    let doc: toml::Table =
        toml::from_str(&fs::read_to_string(l.sandbox.join("codex-config.toml")).unwrap()).unwrap();
    assert_eq!(
        doc["mcp_servers"]["kads"]["command"].as_str(),
        Some("/opt/kads \"quoted\"\\bin/kads")
    );

    write_mcp_config("claude", &l.sandbox, odd, TOKEN).unwrap();
    let doc: Value =
        serde_json::from_str(&fs::read_to_string(l.sandbox.join(".mcp.json")).unwrap()).unwrap();
    assert_eq!(doc["mcpServers"]["kads"]["command"], "/opt/kads \"quoted\"\\bin/kads");
    assert_nothing_outside_sandbox(&l);
}

#[test]
fn rewriting_replaces_the_file_and_the_token_in_it() {
    let l = layout();
    write_mcp_config("claude", &l.sandbox, Path::new(BIN), TOKEN).unwrap();
    let second = "0".repeat(64);
    write_mcp_config("claude", &l.sandbox, Path::new(BIN), &second).unwrap();
    let text = fs::read_to_string(l.sandbox.join(".mcp.json")).unwrap();
    assert!(text.contains(&second));
    assert!(!text.contains(TOKEN));
}

#[test]
fn command_writes_a_private_server_entry_and_names_it_in_the_environment() {
    let l = layout();
    let cfg = write_mcp_config("command", &l.sandbox, Path::new(BIN), TOKEN).unwrap();
    let path = l.sandbox.join("kads-mcp.json");
    assert_eq!(cfg.files, vec![path.clone()]);
    assert!(cfg.args.is_empty(), "a command session has no extra CLI arguments");
    assert_eq!(cfg.env.get("KADS_MCP_CONFIG"), Some(&path.display().to_string()));
    assert_eq!(cfg.env.get("KADS_SESSION").map(String::as_str), Some(TOKEN));
    assert_eq!(cfg.env.len(), 2, "{:?}", cfg.env);

    let doc: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(doc["command"], BIN);
    assert_eq!(doc["args"], serde_json::json!(["mcp", "--stdio"]));
    assert_eq!(doc["env"]["KADS_SESSION"], TOKEN);
    assert_private(&path);
    assert_nothing_outside_sandbox(&l);
}

#[test]
fn adapters_without_a_writer_are_refused_and_write_nothing() {
    let l = layout();
    for adapter in ["fake", "nope"] {
        let err = write_mcp_config(adapter, &l.sandbox, Path::new(BIN), TOKEN).unwrap_err();
        assert!(err.contains("no MCP config writer"), "{err}");
    }
    assert!(tree(&l.sandbox).is_empty(), "{:?}", tree(&l.sandbox));
    assert_nothing_outside_sandbox(&l);
}

#[test]
fn an_empty_token_is_refused() {
    let l = layout();
    assert!(write_mcp_config("claude", &l.sandbox, Path::new(BIN), "").is_err());
    assert!(tree(&l.sandbox).is_empty());
}

/// D-155: with a relay socket the CLI starts `kads mcp --relay <socket>` (no config or store needed in
/// the jail), and Codex is given timeouts long enough for a train action.
#[test]
fn a_relay_socket_makes_every_cli_start_the_relay_and_codex_waits_for_long_calls() {
    let l = layout();
    let sock = l.sandbox.join("kads-mcp.sock");
    let cfg = write_mcp_config_relay("codex", &l.sandbox, Path::new(BIN), TOKEN, Some(&sock)).unwrap();
    let doc: toml::Table = toml::from_str(&fs::read_to_string(&cfg.files[0]).unwrap()).unwrap();
    let kads = doc["mcp_servers"]["kads"].as_table().unwrap();
    let args: Vec<&str> = kads["args"].as_array().unwrap().iter().map(|a| a.as_str().unwrap()).collect();
    assert_eq!(args, vec!["mcp", "--relay", sock.to_str().unwrap()]);
    assert_eq!(kads["tool_timeout_sec"].as_integer(), Some(3600), "codex's own 60 s would cut a repair-queue call");
    assert_eq!(kads["startup_timeout_sec"].as_integer(), Some(30));

    let cfg = write_mcp_config_relay("claude", &l.sandbox, Path::new(BIN), TOKEN, Some(&sock)).unwrap();
    let doc: serde_json::Value = serde_json::from_str(&fs::read_to_string(&cfg.files[0]).unwrap()).unwrap();
    assert_eq!(doc["mcpServers"]["kads"]["args"], serde_json::json!(["mcp", "--relay", sock.to_str().unwrap()]));
    let cfg = write_mcp_config_relay("opencode", &l.sandbox, Path::new(BIN), TOKEN, Some(&sock)).unwrap();
    let doc: serde_json::Value = serde_json::from_str(&fs::read_to_string(&cfg.files[0]).unwrap()).unwrap();
    assert_eq!(doc["mcp"]["kads"]["command"], serde_json::json!([BIN, "mcp", "--relay", sock.to_str().unwrap()]));
    // Without a socket: the stdio server, as before.
    let cfg = write_mcp_config("command", &l.sandbox, Path::new(BIN), TOKEN).unwrap();
    let doc: serde_json::Value = serde_json::from_str(&fs::read_to_string(&cfg.files[0]).unwrap()).unwrap();
    assert_eq!(doc["args"], serde_json::json!(["mcp", "--stdio"]));
    assert_nothing_outside_sandbox(&l);
}
