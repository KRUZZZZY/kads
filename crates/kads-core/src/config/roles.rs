//! roles.toml: reusable jobs (`[[role]]`). A role says what kind of work it is, which agents may
//! fill it, its prompt, its output schema and its outcome vocabulary. DESIGN-ROLES §3.
//! Loaded only when present; without roles.toml and pipeline.toml the classic roles apply.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::agents::OneOrMany;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct RolesFile {
    pub role: Vec<Role>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Role {
    pub name: String,
    pub kind: RoleKind,
    /// Agent names, or `pairing:<p>` / `lane:<l>` for an implicit agent.
    #[serde(default)]
    pub agents: Vec<String>,
    #[serde(default)]
    pub select: Select,
    /// Expression used when `select = "expr"`.
    #[serde(default)]
    pub select_expr: String,
    #[serde(default)]
    pub prompt: OneOrMany,
    /// Prompt files added after the role's prompt when the session's adapter kind is the key (for
    /// example `claude`), rendered the same way (D-61). Empty keeps the prompt as it is.
    #[serde(default)]
    pub prompt_by_adapter: BTreeMap<String, OneOrMany>,
    #[serde(default)]
    pub variant: String,
    /// Which units the role consumes (expression; checked by the engine, not here).
    #[serde(default)]
    pub input: String,
    /// JSON Schema path, relative to the config directory.
    #[serde(default)]
    pub output: String,
    /// `unit` (fields on the unit) or the name of a channel that receives child units.
    #[serde(default = "unit_target")]
    pub output_to: String,
    /// Declared outcome strings. Empty means the kind's defaults (see [`Role::declared_outcomes`]).
    #[serde(default)]
    pub outcomes: Vec<String>,
    /// Duration such as `45m`.
    #[serde(default = "forty_five_minutes")]
    pub timeout: String,
    #[serde(default)]
    pub on_invalid: OnInvalid,
    /// Deterministic fallback when the role's output stays invalid (`keep`, `route:<x>`, ...).
    #[serde(default)]
    pub fallback: String,
    /// Executor: `generic` (default), `builtin:<name>`, `internal:<name>` or `command`.
    #[serde(default = "generic_engine")]
    pub engine: String,
    /// Checks the engine runs on a `work` or `integrate` result after the session. Names:
    /// `internal:submit_check`, `internal:negctl`. Any other name is a validation error.
    #[serde(default)]
    pub checks: Vec<String>,
    /// A `review` rejection or rework must cite founded evidence (file:line or an exit code).
    /// Set `false` to accept any blocking entry as is.
    #[serde(default = "evidence_required")]
    pub evidence: bool,
    /// D-184: read-only KADS MCP tools this role may call beyond those its kind is listed for
    /// (`spec/mcp-tools.md`, column *who*). Only names in [`READ_GRANTABLE_TOOLS`] are accepted
    /// (validation); the agent's `tools` allowlist must still match each one.
    #[serde(default)]
    pub read_tools: Vec<String>,
    /// argv for `engine = "command"`.
    #[serde(default)]
    pub command: Vec<String>,
    #[serde(default)]
    pub needs: RoleNeeds,
    /// Built-in two-stage review selector (classic feature review).
    #[serde(default)]
    pub two_stage: String,
    /// Export file name for the classic exporter (empty means none).
    #[serde(default)]
    pub export: String,
    #[serde(default)]
    pub max_rounds: Option<u32>,
    #[serde(default)]
    pub note: String,
    /// `[role.supervise]`: the long-lived session policy of a `supervise` role (DESIGN-ROLES §3, D-47).
    /// Only valid on a role of kind `supervise`.
    #[serde(default)]
    pub supervise: Option<SuperviseCfg>,
}

/// `[role.supervise]`: how a long-lived supervisor session is kept alive. A session that answers
/// `continue`, or that grows past `max_session_tokens` (the compaction budget), is followed by a
/// fresh session with a digest of the last one. A session silent for `heartbeat` is stopped by the
/// adapter watchdog and restarted. Restarts per day and spend per day are capped; reaching a cap
/// holds the unit and notifies (category `ceiling`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct SuperviseCfg {
    /// Silence allowed before the watchdog stops a session. A duration such as `10m`.
    pub heartbeat: String,
    /// Tokens one session may reach before it is replaced (the compaction budget).
    pub max_session_tokens: u64,
    /// Restarts allowed per role per UTC day; 0 = no cap (D-179).
    pub max_restarts_per_day: u32,
    /// Spend allowed per role per UTC day, in USD (sum of the role's session costs).
    pub cost_ceiling_usd_per_day: f64,
    /// Concurrent sessions of this role. The serving lane's `max_open` must not exceed it.
    pub max_sessions: u32,
}

impl Default for SuperviseCfg {
    fn default() -> Self {
        SuperviseCfg {
            heartbeat: "10m".into(),
            max_session_tokens: 254_000,
            max_restarts_per_day: 5,
            cost_ceiling_usd_per_day: 20.0,
            max_sessions: 1,
        }
    }
}

impl SuperviseCfg {
    /// The heartbeat as a duration; the default when the text does not parse (validation refuses
    /// such a file, so the fallback only serves configs built without it).
    pub fn heartbeat(&self) -> chrono::Duration {
        crate::timeutil::parse_duration(&self.heartbeat)
            .or_else(|_| crate::timeutil::parse_duration("10m"))
            .unwrap_or_else(|_| chrono::Duration::minutes(10))
    }
}

impl Role {
    /// The outcome strings this role may report. `outcomes` wins when set; otherwise the kind's
    /// defaults apply.
    pub fn declared_outcomes(&self) -> Vec<String> {
        if !self.outcomes.is_empty() {
            return self.outcomes.clone();
        }
        if self.kind == RoleKind::Supervise && self.supervise.is_some() {
            return vec!["done".to_string(), "continue".to_string()];
        }
        let defaults: &[&str] = match self.kind {
            RoleKind::Work | RoleKind::Integrate => &["pass", "fail", "escalate", "hold"],
            RoleKind::Review => &["accept", "rework", "reject", "escalate"],
            RoleKind::Scan => &["done", "empty"],
            RoleKind::Decide => &["done"],
            RoleKind::Check => &["pass", "fail"],
            RoleKind::Supervise => &["done"],
            RoleKind::Human => &["resolved"],
        };
        defaults.iter().map(|s| s.to_string()).collect()
    }
}

/// The KADS MCP tools a role may be granted by `read_tools` (D-184): the read-only ones only.
/// Nothing that writes (`kads_train_action`, `kads_hold`, submissions) can be granted this way.
pub const READ_GRANTABLE_TOOLS: &[&str] = &["kads_why", "kads_unit_query", "kads_train_status"];

/// What a role does (DESIGN-ROLES §3). The engine has no special case keyed on a role name.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum RoleKind {
    Scan,
    Decide,
    Work,
    Review,
    Check,
    Integrate,
    Supervise,
    Human,
}

/// How a role picks among its agents (DESIGN-ROLES §2.3).
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum Select {
    /// Attempt N uses agent N, reusing the tier and escalation machinery.
    #[default]
    Ladder,
    RoundRobin,
    CheapestAvailable,
    Expr,
}

/// What to do when a role's output fails its schema (DESIGN-ROLES §3).
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum OnInvalid {
    #[default]
    RetryOnce,
    Fail,
    Hold,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct RoleNeeds {
    pub account: Option<String>,
    pub ram_gb: Option<f64>,
}

fn unit_target() -> String {
    "unit".to_string()
}

fn forty_five_minutes() -> String {
    "45m".to_string()
}

fn generic_engine() -> String {
    "generic".to_string()
}

fn evidence_required() -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::parse_file;

    fn role(text: &str) -> Role {
        let f: RolesFile = parse_file("roles.toml", &format!("[[role]]\n{text}")).unwrap();
        f.role.into_iter().next().unwrap()
    }

    #[test]
    fn prompt_by_adapter_names_the_files_for_each_adapter_kind() {
        let r = role("name = \"fix\"\nkind = \"work\"\nprompt_by_adapter = { claude = [\"a.md\", \"b.md\"], opencode = \"c.md\" }\n");
        assert_eq!(r.prompt_by_adapter.get("claude"), Some(&OneOrMany(vec!["a.md".into(), "b.md".into()])));
        assert_eq!(r.prompt_by_adapter.get("opencode"), Some(&OneOrMany(vec!["c.md".into()])));
        assert!(role("name = \"x\"\nkind = \"work\"\n").prompt_by_adapter.is_empty());
    }

    #[test]
    fn declared_outcomes_follow_the_kind_unless_overridden() {
        let cases = [
            ("work", vec!["pass", "fail", "escalate", "hold"]),
            ("integrate", vec!["pass", "fail", "escalate", "hold"]),
            ("review", vec!["accept", "rework", "reject", "escalate"]),
            ("scan", vec!["done", "empty"]),
            ("decide", vec!["done"]),
            ("check", vec!["pass", "fail"]),
            ("supervise", vec!["done"]),
            ("human", vec!["resolved"]),
        ];
        for (kind, want) in cases {
            let r = role(&format!("name = \"r\"\nkind = \"{kind}\"\n"));
            assert_eq!(r.declared_outcomes(), want, "kind {kind}");
        }
        let custom = role("name = \"r\"\nkind = \"review\"\noutcomes = [\"ok\", \"no\"]\n");
        assert_eq!(custom.declared_outcomes(), vec!["ok".to_string(), "no".to_string()]);
    }

    #[test]
    fn defaults_are_the_documented_ones() {
        let r = role("name = \"r\"\nkind = \"work\"\n");
        assert_eq!(r.select, Select::Ladder);
        assert_eq!(r.on_invalid, OnInvalid::RetryOnce);
        assert_eq!(r.output_to, "unit");
        assert_eq!(r.timeout, "45m");
        assert_eq!(r.engine, "generic");
        assert!(r.checks.is_empty());
        assert!(r.evidence);
        assert!(r.agents.is_empty() && r.prompt.0.is_empty());
        assert_eq!(r.max_rounds, None);
    }

    #[test]
    fn enum_spellings_parse() {
        let r = role("name = \"r\"\nkind = \"work\"\nselect = \"round-robin\"\non_invalid = \"hold\"\n");
        assert_eq!(r.select, Select::RoundRobin);
        assert_eq!(r.on_invalid, OnInvalid::Hold);
        let r = role("name = \"r\"\nkind = \"work\"\nselect = \"cheapest-available\"\non_invalid = \"fail\"\n");
        assert_eq!(r.select, Select::CheapestAvailable);
        assert_eq!(r.on_invalid, OnInvalid::Fail);
    }

    #[test]
    fn unknown_kind_is_rejected_with_its_line() {
        let text = "[[role]]\nname = \"r\"\nkind = \"wizard\"\n";
        let err = parse_file::<RolesFile>("roles.toml", text).unwrap_err();
        assert!(err.message.contains("wizard"), "{err}");
        assert_eq!(err.line, 3, "{err}");
    }

    #[test]
    fn roles_file_rejects_unknown_keys() {
        let err = parse_file::<RolesFile>("roles.toml", "[[role]]\nname = \"r\"\nkind = \"work\"\nnope = 1\n").unwrap_err();
        assert!(err.message.contains("nope"), "{err}");
    }
}
