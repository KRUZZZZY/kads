//! sandboxes.toml: named execution profiles (`[[sandbox]]`) that agents refer to. DESIGN-ROLES §9.
//! Backends and limits are declared here; enforcement lives in the adapters (later milestone).

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct SandboxesFile {
    pub sandbox: Vec<Sandbox>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Sandbox {
    pub name: String,
    /// `bwrap`, `landlock`, `haiku-exec` or `none` (`none` is flagged by doctor).
    #[serde(default = "backend_none")]
    pub backend: String,
    #[serde(default)]
    pub worktree: WorktreeSpec,
    #[serde(default)]
    pub fs: FsSpec,
    /// `deny`, `loopback`, `allow` or `allowlist:[...]`.
    #[serde(default = "net_deny")]
    pub net: String,
    #[serde(default)]
    pub env: EnvSpec,
    #[serde(default)]
    pub limits: Limits,
    #[serde(default)]
    pub note: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct WorktreeSpec {
    /// `fresh`, `reuse`, `detached` or `none`.
    pub mode: String,
    /// `unit-base`, `integration-tip` or `fix-base`.
    pub from: String,
    pub branch: String,
    pub readonly: bool,
}

impl Default for WorktreeSpec {
    fn default() -> Self {
        WorktreeSpec { mode: "fresh".into(), from: "unit-base".into(), branch: String::new(), readonly: false }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct FsSpec {
    pub read: Vec<String>,
    pub write: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct EnvSpec {
    pub allow: Vec<String>,
    /// Mount the account's credential directory read-only.
    pub from_account: bool,
}

impl Default for EnvSpec {
    fn default() -> Self {
        EnvSpec { allow: Vec::new(), from_account: true }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct Limits {
    pub cpu_s: Option<u64>,
    pub mem_gb: Option<f64>,
    pub procs: Option<u32>,
    pub disk_gb: Option<f64>,
    /// Wall-clock limit such as `90m`.
    pub wall: Option<String>,
}

fn backend_none() -> String {
    "none".to_string()
}

fn net_deny() -> String {
    "deny".to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::parse_file;

    #[test]
    fn defaults_are_fresh_unit_base_deny_and_no_backend() {
        let f: SandboxesFile = parse_file("sandboxes.toml", "[[sandbox]]\nname = \"s\"\n").unwrap();
        let s = &f.sandbox[0];
        assert_eq!(s.backend, "none");
        assert_eq!(s.net, "deny");
        assert_eq!(s.worktree, WorktreeSpec::default());
        assert_eq!((s.worktree.mode.as_str(), s.worktree.from.as_str()), ("fresh", "unit-base"));
        assert!(s.env.from_account);
        assert_eq!(s.limits, Limits::default());
    }

    #[test]
    fn design_section_9_example_parses() {
        let text = "\
[[sandbox]]
name    = \"worktree-rw\"
backend = \"bwrap\"
worktree = { mode = \"fresh\", from = \"unit-base\", branch = \"{unit.branch}\" }
fs.read  = [\"/usr\", \"{repo.root}/.git/objects\"]
fs.write = [\"{worktree}\", \"{run_dir}\", \"{tmp}\"]
net      = \"deny\"
env      = { allow = [\"PATH\", \"HOME\"], from_account = true }
limits   = { cpu_s = 7200, mem_gb = 6, procs = 512, disk_gb = 40, wall = \"90m\" }

[[sandbox]]
name = \"read-only-scan\"
backend = \"bwrap\"
worktree = { mode = \"detached\", from = \"integration-tip\", readonly = true }
fs.write = [\"{run_dir}\", \"{tmp}\"]
net = \"loopback\"
";
        let f: SandboxesFile = parse_file("sandboxes.toml", text).unwrap();
        assert_eq!(f.sandbox.len(), 2);
        assert_eq!(f.sandbox[0].limits.cpu_s, Some(7200));
        assert_eq!(f.sandbox[0].fs.write.len(), 3);
        assert!(f.sandbox[1].worktree.readonly);
        assert_eq!(f.sandbox[1].worktree.from, "integration-tip");
    }

    #[test]
    fn unknown_key_is_rejected() {
        let err = parse_file::<SandboxesFile>("sandboxes.toml", "[[sandbox]]\nname = \"s\"\nfoo = 1\n").unwrap_err();
        assert!(err.message.contains("foo"), "{err}");
    }
}
