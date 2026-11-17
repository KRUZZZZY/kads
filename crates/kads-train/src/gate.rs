//! Gates (area 05 §1 step 17). A gate is a shell command whose output carries one row per
//! gate id, matched by `row_regex` (group 1 = id, group 2 = PASS | FAIL | SKIP). [`compare`]
//! decides whether a run regresses against the last good run.

use kads_core::config::repo::GateCfg;
use kads_job::checks::sh_contained;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::time::Duration;

/// Exit code given to a run whose `row_regex` does not compile, so it never passes
/// `ok_exit` by accident.
const BAD_ROW_REGEX_RC: i32 = -2;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum GateStatus {
    Pass,
    Fail,
    Skip,
}

/// Result of one gate run: the command's exit code and the parsed rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GateRun {
    pub rc: i32,
    pub rows: BTreeMap<String, GateStatus>,
}

pub trait Gate {
    fn name(&self) -> &str;
    /// Runs the gate in `wt`, logging to `log` (truncated first).
    fn run(&self, wt: &Path, log: &Path) -> GateRun;
}

/// A gate defined by a `[[gate]]` entry in repo.toml. Its command is contained like every train
/// command (a timeout or leftover kills its session); `rss_mb` is the per-process memory budget
/// (0 = none).
pub struct CommandGate {
    cfg: GateCfg,
    rss_mb: u64,
}

impl CommandGate {
    pub fn new(cfg: GateCfg) -> Self {
        CommandGate { cfg, rss_mb: 0 }
    }

    /// Sets the per-process memory budget in MiB for this gate's command.
    pub fn with_rss_mb(mut self, rss_mb: u64) -> Self {
        self.rss_mb = rss_mb;
        self
    }
}

impl Gate for CommandGate {
    fn name(&self) -> &str {
        &self.cfg.name
    }

    fn run(&self, wt: &Path, log: &Path) -> GateRun {
        let _ = fs::remove_file(log);
        let cmd = sh_contained(&self.cfg.command, wt, Duration::from_secs(self.cfg.timeout_s), log, self.rss_mb).cmd;
        let re = match Regex::new(&self.cfg.row_regex) {
            Ok(re) => re,
            Err(_) => return GateRun { rc: BAD_ROW_REGEX_RC, rows: BTreeMap::new() },
        };
        let text = fs::read_to_string(log).unwrap_or_default();
        let mut rows = BTreeMap::new();
        for line in text.lines() {
            let Some(caps) = re.captures(line) else { continue };
            let (Some(id), Some(st)) = (caps.get(1), caps.get(2)) else { continue };
            if let Some(status) = parse_status(st.as_str()) {
                rows.insert(id.as_str().to_string(), status);
            }
        }
        GateRun { rc: cmd.rc, rows }
    }
}

fn parse_status(s: &str) -> Option<GateStatus> {
    match s {
        "PASS" => Some(GateStatus::Pass),
        "FAIL" => Some(GateStatus::Fail),
        "SKIP" => Some(GateStatus::Skip),
        _ => None,
    }
}

/// Regression check of one run against `last` (the gate statuses of the last promoted
/// train). Err when:
/// - the exit code is not in `cfg.ok_exit`;
/// - a gate present in `last` is missing from this run;
/// - a gate that PASSed in `last` now FAILs, unless its id is in `cfg.exclude`.
///
/// A gate that is new in this run and fails does not block (as built; area 05 §1 step 17).
pub fn compare(
    cfg: &GateCfg,
    run: &GateRun,
    last: &BTreeMap<String, GateStatus>,
) -> Result<(), String> {
    if !cfg.ok_exit.contains(&run.rc) {
        return Err(format!("gate run exited {} (ok: {:?})", run.rc, cfg.ok_exit));
    }
    if let Some(id) = last.keys().find(|id| !run.rows.contains_key(*id)) {
        return Err(format!("gate {id} ran last time and is missing now"));
    }
    for (id, status) in &run.rows {
        if cfg.exclude.contains(id) {
            continue;
        }
        if last.get(id) == Some(&GateStatus::Pass) && *status == GateStatus::Fail {
            return Err(format!("gate {id} passed last time and fails now"));
        }
    }
    Ok(())
}
