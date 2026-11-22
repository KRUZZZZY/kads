//! `[sessions]` in policy.toml (D-115): how the supervisor runs a session.
//!
//! `mode = "unit"` (the default) runs each session as a transient systemd user unit
//! (`systemd-run --user --unit <unit_prefix><id> --slice <slice>`) executing `kads session-run <id>`,
//! so a supervisor restart, update or crash no longer stops or loses running sessions, and each
//! session has its own memory limit and peak. `mode = "thread"` is the rollback: sessions are
//! supervisor threads, as before D-115.

use serde::{Deserialize, Serialize};

/// Values `mode` takes.
pub const SESSION_MODES: &[&str] = &["unit", "thread"];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct SessionsCfg {
    /// `"unit"` or `"thread"`. Unit mode needs a reachable user manager; a supervisor that is not
    /// the process a systemd service started (`SYSTEMD_EXEC_PID` is not its pid, e.g. `kads run` in
    /// a terminal or a test) runs threads, and says so once. The environment variable `KADS_SESSIONS_MODE` overrides both.
    pub mode: String,
    /// The slice the session units go in.
    pub slice: String,
    /// Unit name prefix; the unit is `<unit_prefix><launch id>.service`.
    pub unit_prefix: String,
    /// `MemoryMax` of a session unit whose sandbox profile sets no `limits.mem_gb`. 0: no limit.
    pub memory_max_gb: f64,
    /// `MemoryHigh` (the throttle point) as a fraction of the unit's `MemoryMax`.
    pub memory_high_fraction: f64,
    /// The programs used, by name on PATH or as a path (tests put stubs here).
    pub systemd_run: String,
    pub systemctl: String,
}

impl Default for SessionsCfg {
    fn default() -> Self {
        SessionsCfg {
            mode: "unit".to_string(),
            slice: "kads-sessions.slice".to_string(),
            unit_prefix: "kads-s-".to_string(),
            memory_max_gb: 0.0,
            memory_high_fraction: 0.85,
            systemd_run: "systemd-run".to_string(),
            systemctl: "systemctl".to_string(),
        }
    }
}

impl SessionsCfg {
    /// Problems with the table, each as (key, message).
    pub fn problems(&self) -> Vec<(&'static str, String)> {
        let mut out = Vec::new();
        if !SESSION_MODES.contains(&self.mode.as_str()) {
            out.push(("mode", format!("sessions: mode '{}' is not one of {}", self.mode, SESSION_MODES.join(", "))));
        }
        let unit_char = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':');
        if self.unit_prefix.is_empty() || !self.unit_prefix.chars().all(unit_char) {
            out.push(("unit_prefix", format!("sessions: unit_prefix '{}' must be letters, digits, '-', '_', '.' or ':'", self.unit_prefix)));
        }
        if !self.slice.ends_with(".slice") || !self.slice.chars().all(unit_char) {
            out.push(("slice", format!("sessions: slice '{}' must be a unit name ending in .slice", self.slice)));
        }
        if !(self.memory_max_gb >= 0.0 && self.memory_max_gb.is_finite()) {
            out.push(("memory_max_gb", format!("sessions: memory_max_gb {} must be 0 or more", self.memory_max_gb)));
        }
        if !(self.memory_high_fraction > 0.0 && self.memory_high_fraction <= 1.0) {
            out.push(("memory_high_fraction", format!("sessions: memory_high_fraction {} must be in (0, 1]", self.memory_high_fraction)));
        }
        if self.systemd_run.trim().is_empty() || self.systemctl.trim().is_empty() {
            out.push(("systemd_run", "sessions: systemd_run and systemctl must name programs".to_string()));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::parse_file;

    #[derive(Deserialize)]
    struct Doc {
        sessions: SessionsCfg,
    }

    #[test]
    fn defaults_to_units_in_the_sessions_slice() {
        let d = SessionsCfg::default();
        assert_eq!((d.mode.as_str(), d.slice.as_str(), d.unit_prefix.as_str()), ("unit", "kads-sessions.slice", "kads-s-"));
        assert!(d.problems().is_empty());
    }

    #[test]
    fn a_bad_mode_and_fraction_are_named() {
        let d: Doc = parse_file("policy.toml", "[sessions]\nmode = \"proc\"\nmemory_high_fraction = 1.5\n").unwrap();
        let keys: Vec<&str> = d.sessions.problems().iter().map(|p| p.0).collect();
        assert_eq!(keys, vec!["mode", "memory_high_fraction"]);
    }
}
