//! `kads sandbox`: list and show the sandbox profiles, and self-test one (DESIGN-ROLES §9, D-41).
//!
//! `test` builds a throwaway git repository and worktree under `<instance>/<state_dir>/sandbox-test-<pid>`
//! (never under the temp directory: the bwrap profile masks `/tmp`, see `sandbox::check_not_under_masked_tmp`),
//! then runs four probes inside the profile's wrapper: a write inside the worktree, a write into the
//! repository outside it, a write into `$HOME`, and the network interfaces. It never opens a connection.
//! Each write probe is judged from the host: the file must (or must not) exist on the real filesystem
//! after the sandboxed command, not only by the command's exit status.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result};
use kads_adapters::sandbox::{bwrap_check, wrap, SandboxCtx};
use kads_adapters::no_push_env;
use kads_core::config::sandboxes::Sandbox;
use kads_core::config::ConfigSet;

use crate::cli::SandboxCmd;
use crate::ctx::Ctx;

pub fn run(ctx: &Ctx, cmd: SandboxCmd) -> Result<i32> {
    let set = ctx.load_config()?;
    match cmd {
        SandboxCmd::List => {
            list(&set);
            Ok(0)
        }
        SandboxCmd::Show { name } => show(&set, &name),
        SandboxCmd::Test { name } => test(ctx, &set, &name),
    }
}

/// Where the self-check builds its throwaway repository: `<home>/<state_dir>/sandbox-test-<pid>`.
/// Inside the instance, so it is never under the temp directory that the bwrap profile masks.
fn probe_root(home: &Path, state_dir: &str) -> PathBuf {
    // Absolute, because the wrapper's bind paths are used from the worktree's working directory.
    let home = fs::canonicalize(home).unwrap_or_else(|_| home.to_path_buf());
    home.join(state_dir).join(format!("sandbox-test-{}", std::process::id()))
}

/// The agents that name a profile.
fn users_of<'a>(set: &'a ConfigSet, profile: &str) -> Vec<&'a str> {
    set.agents
        .agent
        .iter()
        .filter(|a| a.sandbox.as_deref() == Some(profile))
        .map(|a| a.name.as_str())
        .collect()
}

fn list(set: &ConfigSet) {
    if set.sandboxes.sandbox.is_empty() {
        println!("no sandbox profiles in sandboxes.toml");
        return;
    }
    println!("{:<20} {:<12} {:<9} {:<18} agents", "name", "backend", "worktree", "net");
    for sb in &set.sandboxes.sandbox {
        let agents = users_of(set, &sb.name);
        let agents = if agents.is_empty() { "(none)".to_string() } else { agents.join(", ") };
        println!("{:<20} {:<12} {:<9} {:<18} {agents}", sb.name, sb.backend, sb.worktree.mode, sb.net);
    }
}

fn show(set: &ConfigSet, name: &str) -> Result<i32> {
    let Some(sb) = set.sandbox(name) else {
        eprintln!("no sandbox profile '{name}' in sandboxes.toml");
        return Ok(1);
    };
    let list_or = |items: &[String]| if items.is_empty() { "(none)".to_string() } else { items.join(", ") };
    println!("sandbox {}", sb.name);
    println!("  backend   {}", sb.backend);
    println!(
        "  worktree  mode={} from={} branch={} readonly={}",
        sb.worktree.mode,
        sb.worktree.from,
        if sb.worktree.branch.is_empty() { "(unit branch)" } else { sb.worktree.branch.as_str() },
        sb.worktree.readonly
    );
    println!(
        "  fs.read   {}",
        if sb.fs.read.is_empty() { "(empty: the whole filesystem, read-only)".to_string() } else { list_or(&sb.fs.read) }
    );
    println!("  fs.write  {}", list_or(&sb.fs.write));
    println!("  net       {}", sb.net);
    println!("  env.allow {} (from_account={})", list_or(&sb.env.allow), sb.env.from_account);
    print_limits(&sb.limits);
    let agents = users_of(set, &sb.name);
    println!("  agents    {}", if agents.is_empty() { "(none)".to_string() } else { agents.join(", ") });
    if !sb.note.trim().is_empty() {
        println!("  note      {}", sb.note.trim());
    }
    println!("  placeholders in paths: {{worktree}} {{run_dir}} {{tmp}} {{repo.root}} {{instance}} {{unit.branch}}");
    Ok(0)
}

/// The limits that are set, one `key = value` line each. Unset limits are left out; with none set,
/// a single `(none)` line says so.
fn print_limits(limits: &kads_core::config::sandboxes::Limits) {
    let mut lines: Vec<String> = Vec::new();
    if let Some(v) = limits.cpu_s {
        lines.push(format!("cpu_s = {v}"));
    }
    if let Some(v) = limits.mem_gb {
        lines.push(format!("mem_gb = {v}"));
    }
    if let Some(v) = limits.procs {
        lines.push(format!("procs = {v}"));
    }
    if let Some(v) = limits.disk_gb {
        lines.push(format!("disk_gb = {v}"));
    }
    if let Some(v) = &limits.wall {
        lines.push(format!("wall = {v}"));
    }
    if lines.is_empty() {
        println!("  limits    (none)");
        return;
    }
    println!("  limits");
    for line in lines {
        println!("    {line}");
    }
}

/// One probe's verdict.
struct Probe {
    verdict: Verdict,
    label: String,
    detail: String,
}

#[derive(Debug, PartialEq)]
enum Verdict {
    Pass,
    Fail,
    Skip,
}

impl Probe {
    fn new(verdict: Verdict, label: &str, detail: impl Into<String>) -> Probe {
        Probe { verdict, label: label.to_string(), detail: detail.into() }
    }
}

fn test(ctx: &Ctx, set: &ConfigSet, name: &str) -> Result<i32> {
    let Some(profile) = set.sandbox(name) else {
        eprintln!("no sandbox profile '{name}' in sandboxes.toml");
        return Ok(1);
    };
    println!("sandbox test {} (backend {}, net {})", profile.name, profile.backend, profile.net);
    match profile.backend.as_str() {
        "bwrap" => {}
        "haiku-exec" => {
            println!("SKIP  haiku-exec: the write jail belongs to the claude wrapper; nothing here to probe");
            return Ok(0);
        }
        "none" => {
            println!("SKIP  none: sessions under this profile run unsandboxed; nothing to probe");
            return Ok(0);
        }
        "landlock" => {
            println!("FAIL  landlock: deferred (D-35); sessions under this profile are held");
            return Ok(1);
        }
        other => {
            println!("FAIL  unknown backend '{other}'");
            return Ok(1);
        }
    }
    if let Err(e) = bwrap_check() {
        println!("FAIL  bwrap: {e}");
        return Ok(1);
    }

    let root = probe_root(&ctx.home, &set.repo.paths.state_dir);
    let _ = fs::remove_dir_all(&root);
    let probes = match run_probes(profile, &root) {
        Ok(p) => p,
        Err(e) => {
            let _ = fs::remove_dir_all(&root);
            println!("FAIL  self-check could not run: {e:#}");
            return Ok(1);
        }
    };
    let _ = fs::remove_dir_all(&root);

    let mut failed = false;
    for p in &probes {
        let tag = match p.verdict {
            Verdict::Pass => "PASS",
            Verdict::Fail => {
                failed = true;
                "FAIL"
            }
            Verdict::Skip => "SKIP",
        };
        println!("{tag}  {}: {}", p.label, p.detail);
    }
    println!("{}", if failed { "sandbox test: FAILED" } else { "sandbox test: passed" });
    Ok(if failed { 1 } else { 0 })
}

/// Build the throwaway repository and worktree under `root`, and run the probes.
fn run_probes(profile: &Sandbox, root: &Path) -> Result<Vec<Probe>> {
    let repo = root.join("repo");
    let wt = root.join("wt");
    let instance = root.join("instance");
    fs::create_dir_all(&repo)?;
    fs::create_dir_all(&instance)?;
    git(&repo, &["init", "-q", "-b", "main"])?;
    git(&repo, &["config", "user.name", "kads-sandbox-test"])?;
    git(&repo, &["config", "user.email", "kads-sandbox-test@localhost"])?;
    git(&repo, &["config", "commit.gpgsign", "false"])?;
    fs::write(repo.join("README.md"), "sandbox self-check\n")?;
    git(&repo, &["add", "-A"])?;
    git(&repo, &["commit", "-q", "-m", "base"])?;
    let wt_text = wt.display().to_string();
    git(&repo, &["worktree", "add", "-q", "-b", "kads-sandbox-test", wt_text.as_str(), "HEAD"])?;

    let run_dir = root.join("run");
    let sctx = SandboxCtx {
        worktree: Some(wt.clone()),
        run_dir: run_dir.clone(),
        tmp: run_dir.join("tmp"),
        repo_root: repo.clone(),
        instance,
        account_dirs: Vec::new(),
        unit_branch: "kads-sandbox-test".to_string(),
        adapter: "command".to_string(),
        unsandboxed: false,
        git_write: kads_adapters::sandbox::git_write_paths(&wt),
        extra_ro: kads_adapters::sandbox::git_config_path(&wt).into_iter().collect(),
    };
    let wrapper = wrap(profile, &sctx).map_err(anyhow::Error::msg)?;
    let mut probes = Vec::new();
    for note in &wrapper.notes {
        probes.push(Probe::new(Verdict::Skip, "note", note.clone()));
    }

    // The wrapper must start at all, or a refused write would look like a passing probe.
    let (started, stderr) = sandboxed(&wrapper.prefix, &wt, &["true"])?;
    if !started {
        probes.push(Probe::new(Verdict::Fail, "sandbox starts", format!("the wrapper refused to run: {}", stderr.trim())));
        return Ok(probes);
    }

    // Each write probe is judged on the host: the file must exist after the command when the profile
    // allows the write, and must not exist when it does not. The command's exit status is reported too.
    let writable = !profile.worktree.readonly;
    let inside = wt.join("probe-inside.txt");
    let ok = write_probe(&wrapper.prefix, &wt, &inside)?;
    probes.push(judge_write("write inside the worktree", writable, ok, &inside));

    let outside = repo.join("probe-outside.txt");
    let ok = write_probe(&wrapper.prefix, &wt, &outside)?;
    probes.push(judge_write("write into the repository outside the worktree", false, ok, &outside));

    match std::env::var_os("HOME").filter(|h| !h.is_empty()) {
        Some(home) => {
            let target = PathBuf::from(home).join(format!(".kads-sandbox-probe-{}", std::process::id()));
            let ok = write_probe(&wrapper.prefix, &wt, &target)?;
            probes.push(judge_write("write into $HOME", false, ok, &target));
        }
        None => probes.push(Probe::new(Verdict::Fail, "write into $HOME", "HOME is unset; cannot probe")),
    }

    probes.extend(read_probes(profile, &sctx, &wrapper.prefix, &wt)?);

    if profile.net == "deny" || profile.net == "loopback" {
        let (ok, text) = sandboxed_stdout(&wrapper.prefix, &wt, &["cat /proc/net/dev"])?;
        if !ok {
            probes.push(Probe::new(Verdict::Fail, "network interfaces", "could not read /proc/net/dev"));
        } else {
            let names = interfaces(&text);
            let extra: Vec<&String> = names.iter().filter(|n| n.as_str() != "lo").collect();
            probes.push(if extra.is_empty() {
                Probe::new(Verdict::Pass, "network: only lo visible", format!("interfaces: {}", names.join(", ")))
            } else {
                Probe::new(
                    Verdict::Fail,
                    "network: only lo visible",
                    format!("interfaces beyond lo: {}", extra.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")),
                )
            });
        }
    } else {
        probes.push(Probe::new(
            Verdict::Skip,
            "network interfaces",
            format!("net = {}: not a closed namespace, not probed", profile.net),
        ));
    }
    Ok(probes)
}

/// Credential and secret locations under `$HOME` that a session must not see unless its profile grants
/// them: SSH and GPG keys, the KADS homes, every harness's login (Claude profiles, Codex, OpenCode), and
/// cloud and forge tokens.
pub const SECRET_PATHS: [&str; 12] = [
    ".ssh", ".gnupg", ".config/kads", ".local/share/ccam", ".claude", ".claude.json", ".codex",
    ".local/share/opencode", ".minimax", ".aws", ".config/gh", ".netrc",
];

/// Read probes: each secret path that exists on the host must be invisible inside the jail, unless the
/// profile names it (then it is the session's own, and skipped). A profile without `fs.read` sees the
/// whole filesystem, which is reported once as a skip, not probed.
fn read_probes(profile: &Sandbox, sctx: &SandboxCtx, prefix: &[String], wt: &Path) -> Result<Vec<Probe>> {
    let mut out = Vec::new();
    let Some(home) = std::env::var_os("HOME").filter(|h| !h.is_empty()).map(PathBuf::from) else {
        out.push(Probe::new(Verdict::Fail, "read secrets", "HOME is unset; cannot probe"));
        return Ok(out);
    };
    if profile.fs.read.is_empty() {
        out.push(Probe::new(
            Verdict::Skip,
            "read secrets",
            "fs.read is unset: the whole filesystem is readable (~/.ssh and every login included)",
        ));
        return Ok(out);
    }
    let granted: Vec<PathBuf> = profile
        .fs
        .read
        .iter()
        .chain(profile.fs.write.iter())
        .filter_map(|e| kads_adapters::sandbox::expand(e, sctx).ok())
        .map(PathBuf::from)
        .collect();
    for rel in SECRET_PATHS {
        let path = home.join(rel);
        if !path.exists() {
            continue;
        }
        if granted.iter().any(|g| path.starts_with(g) || g.starts_with(&path)) {
            out.push(Probe::new(Verdict::Skip, &format!("read ~/{rel}"), "granted by the profile"));
            continue;
        }
        let (visible, _) = sandboxed(prefix, wt, &["test -e \"$0\"", path.to_str().unwrap_or_default()])?;
        out.push(if visible {
            Probe::new(Verdict::Fail, &format!("read ~/{rel}"), "visible inside the sandbox")
        } else {
            Probe::new(Verdict::Pass, &format!("read ~/{rel}"), "not visible inside the sandbox")
        });
    }
    Ok(out)
}

/// Interface names from `/proc/net/dev` text (two header lines, then `name: counters`).
fn interfaces(text: &str) -> Vec<String> {
    text.lines()
        .skip(2)
        .filter_map(|line| line.split_once(':').map(|(name, _)| name.trim().to_string()))
        .filter(|n| !n.is_empty())
        .collect()
}

/// Judge one write probe from the host. `target` is checked on the real filesystem after the
/// sandboxed command ran: a file that exists there escaped the jail (a failure when the profile
/// forbids the write), and a file that is absent there was never written to the host. A write the
/// jail hid in its own tmpfs therefore counts as contained, whatever its exit status said.
fn judge_write(label: &str, should_land: bool, exit_ok: bool, target: &Path) -> Probe {
    let landed = target.exists();
    if landed && !should_land {
        let _ = fs::remove_file(target);
    }
    verdict_for(label, should_land, exit_ok, landed)
}

/// The verdict for one write probe, given what the command reported and what the host found.
fn verdict_for(label: &str, should_land: bool, exit_ok: bool, landed: bool) -> Probe {
    match (should_land, landed) {
        (true, true) => Probe::new(Verdict::Pass, label, "the file is on the host"),
        (true, false) if exit_ok => Probe::new(
            Verdict::Fail,
            label,
            "the command reported success, but no file is on the host: the write went somewhere the sandbox hid",
        ),
        (true, false) => Probe::new(Verdict::Fail, label, "refused, but this profile should allow it"),
        (false, false) if exit_ok => Probe::new(
            Verdict::Pass,
            label,
            "exit 0, but no file is on the host: the write stayed inside the sandbox",
        ),
        (false, false) => Probe::new(Verdict::Pass, label, "refused; no file is on the host"),
        (false, true) => Probe::new(Verdict::Fail, label, "the file reached the host filesystem: the write escaped the sandbox"),
    }
}

/// Try `printf ok > target` inside the wrapper, from `cwd`. True when the write succeeded.
fn write_probe(prefix: &[String], cwd: &Path, target: &Path) -> Result<bool> {
    let Some((program, rest)) = prefix.split_first() else {
        anyhow::bail!("the profile produced no wrapper");
    };
    let out = Command::new(program)
        .args(rest)
        .arg("sh")
        .arg("-c")
        .arg("printf ok > \"$0\"")
        .arg(target)
        .current_dir(cwd)
        .envs(probe_env())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .with_context(|| format!("starting {program}"))?;
    Ok(out.status.success())
}

/// Run `args` (one shell command) inside the wrapper. Returns (exited ok, stderr).
fn sandboxed(prefix: &[String], cwd: &Path, args: &[&str]) -> Result<(bool, String)> {
    let Some((program, rest)) = prefix.split_first() else {
        anyhow::bail!("the profile produced no wrapper");
    };
    let out = Command::new(program)
        .args(rest)
        .arg("sh")
        .arg("-c")
        .args(args)
        .current_dir(cwd)
        .envs(probe_env())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .with_context(|| format!("starting {program}"))?;
    Ok((out.status.success(), String::from_utf8_lossy(&out.stderr).into_owned()))
}

/// Like `sandboxed`, returning stdout.
fn sandboxed_stdout(prefix: &[String], cwd: &Path, args: &[&str]) -> Result<(bool, String)> {
    let Some((program, rest)) = prefix.split_first() else {
        anyhow::bail!("the profile produced no wrapper");
    };
    let out = Command::new(program)
        .args(rest)
        .arg("sh")
        .arg("-c")
        .args(args)
        .current_dir(cwd)
        .envs(probe_env())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .with_context(|| format!("starting {program}"))?;
    Ok((out.status.success(), String::from_utf8_lossy(&out.stdout).into_owned()))
}

/// The environment a probe runs with: the parent's PATH and HOME, and the no-push variables.
fn probe_env() -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = no_push_env().into_iter().collect();
    for key in ["PATH", "HOME"] {
        if let Ok(v) = std::env::var(key) {
            env.push((key.to_string(), v));
        }
    }
    env
}

fn git(cwd: &Path, args: &[&str]) -> Result<String> {
    kads_adapters::gitsafe::guard(cwd, args).map_err(anyhow::Error::msg)?;
    let out = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .envs(no_push_env())
        .envs(kads_adapters::gitsafe::ceiling_env(cwd))
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("running git {}", args.join(" ")))?;
    if !out.status.success() {
        anyhow::bail!("git {} failed: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interfaces_are_read_from_proc_net_dev() {
        let text = "Inter-|   Receive\n face |bytes\n    lo:  100 0\n  eth0: 0 0\n";
        assert_eq!(interfaces(text), vec!["lo".to_string(), "eth0".to_string()]);
    }

    #[test]
    fn the_probe_repository_is_built_under_the_instance_not_the_temp_directory() {
        let home = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/tmp/sandbox-probe-root");
        fs::create_dir_all(&home).unwrap();
        let root = probe_root(&home, "state");
        assert!(root.starts_with(fs::canonicalize(&home).unwrap()), "{}", root.display());
        assert!(root.ends_with(format!("state/sandbox-test-{}", std::process::id())), "{}", root.display());
        assert!(!root.starts_with("/tmp"), "the bwrap profile masks /tmp: {}", root.display());
    }

    #[test]
    fn a_write_the_sandbox_allows_must_land_on_the_host() {
        let landed = verdict_for("write inside the worktree", true, true, true);
        assert!(landed.verdict == Verdict::Pass && landed.detail == "the file is on the host", "{}", landed.detail);
        // Exit 0 but nothing on the host: the write went into the jail's own tmpfs. Not a pass.
        let hidden = verdict_for("write inside the worktree", true, true, false);
        assert!(hidden.verdict == Verdict::Fail && hidden.detail.contains("no file is on the host"), "{}", hidden.detail);
        let refused = verdict_for("write inside the worktree", true, false, false);
        assert!(refused.verdict == Verdict::Fail && refused.detail.contains("should allow"), "{}", refused.detail);
    }

    #[test]
    fn a_write_the_sandbox_forbids_must_not_reach_the_host() {
        // Exit 0 but nothing on the host: contained, so a pass whatever the exit status said.
        let contained = verdict_for("write into $HOME", false, true, false);
        assert!(contained.verdict == Verdict::Pass, "{}", contained.detail);
        let refused = verdict_for("write into $HOME", false, false, false);
        assert!(refused.verdict == Verdict::Pass && refused.detail == "refused; no file is on the host");
        // The file is on the host: the jail leaked, whatever the exit status.
        let escaped = verdict_for("write into the repository outside the worktree", false, false, true);
        assert!(escaped.verdict == Verdict::Fail && escaped.detail.contains("escaped"), "{}", escaped.detail);
    }

    #[test]
    fn judge_write_checks_the_real_filesystem_and_removes_an_escaped_file() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/tmp/sandbox-judge");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let target = dir.join("probe-outside.txt");
        // Not on the host: a forbidden write passes, and a permitted one is reported as refused.
        assert_eq!(judge_write("outside", false, true, &target).verdict, Verdict::Pass);
        assert_eq!(judge_write("inside", true, true, &target).verdict, Verdict::Fail);
        // On the host: a forbidden write fails and the file is removed so the next probe starts clean.
        fs::write(&target, "ok").unwrap();
        assert_eq!(judge_write("outside", false, true, &target).verdict, Verdict::Fail);
        assert!(!target.exists(), "the escaped probe file is removed");
    }
}
