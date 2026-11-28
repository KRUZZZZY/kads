//! The tool table (DESIGN-ROLES §8) and the two checks every call passes: the role kind must be
//! listed for the tool, and the agent's `tools` allowlist must match the tool name.

use kads_core::config::RoleKind;
use serde_json::{json, Value};

use crate::token::Scope;

/// One MCP tool. `roles` lists the role kinds that may call it; empty means every kind.
#[derive(Debug, Clone)]
pub struct Tool {
    pub name: &'static str,
    pub roles: &'static [RoleKind],
    pub description: &'static str,
    pub input_schema: Value,
}

const SCAN_DECIDE: &[RoleKind] = &[RoleKind::Scan, RoleKind::Decide];
const WORK_REVIEW_SCAN_DECIDE: &[RoleKind] = &[
    RoleKind::Work,
    RoleKind::Review,
    RoleKind::Scan,
    RoleKind::Decide,
    RoleKind::Integrate,
];
const DECIDE_SUPERVISE: &[RoleKind] = &[RoleKind::Decide, RoleKind::Supervise];
const SUPERVISE: &[RoleKind] = &[RoleKind::Supervise];
const SUPERVISE_HUMAN: &[RoleKind] = &[RoleKind::Supervise, RoleKind::Human];
const ANY: &[RoleKind] = &[];
const DECIDE: &[RoleKind] = &[RoleKind::Decide];

/// Every tool of DESIGN-ROLES §8, in the order the table lists them. Names are fixed by the spec.
pub fn table() -> Vec<Tool> {
    vec![
        Tool {
            name: "kads_task_get",
            roles: ANY,
            description: "The unit, its dossier summary, prior outputs and the rendered brief.",
            input_schema: json!({"type": "object", "properties": {}, "additionalProperties": false}),
        },
        Tool {
            name: "kads_progress",
            roles: ANY,
            description: "Heartbeat with a one-line note, shown in `kads tui`.",
            input_schema: json!({
                "type": "object",
                "properties": {"note": {"type": "string", "maxLength": 500}},
                "required": ["note"],
            }),
        },
        Tool {
            name: "kads_finding_submit",
            roles: SCAN_DECIDE,
            description: "Add finding(s), each validated against the role's output schema; all or nothing.",
            input_schema: json!({
                "type": "object",
                "properties": {"findings": {"type": "array", "minItems": 1, "maxItems": 50, "items": {"type": "object"}}},
                "required": ["findings"],
            }),
        },
        Tool {
            name: "kads_findings_list",
            roles: SCAN_DECIDE,
            description: "List existing findings (for de-duplication), optionally filtered by a title substring.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "query": {"type": "string"},
                    "limit": {"type": "integer", "minimum": 1, "maximum": 100},
                },
            }),
        },
        Tool {
            name: "kads_decision_submit",
            roles: DECIDE,
            description: "Submit the structured decision, validated against the role's output schema like a final answer; stored as the run's submitted_result.",
            input_schema: json!({
                "type": "object",
                "properties": {"decision": {"type": "object"}},
                "required": ["decision"],
            }),
        },
        Tool {
            name: "kads_result_submit",
            roles: WORK_REVIEW_SCAN_DECIDE,
            description: "Submit the role's final structured output (work, review, scan, decide, integrate); validated on the spot so it can be fixed and resubmitted.",
            input_schema: json!({
                "type": "object",
                "properties": {"result": {"type": "object"}},
                "required": ["result"],
            }),
        },
        Tool {
            name: "kads_evidence_attach",
            roles: ANY,
            description: "Attach text content, or a file inside the run directory or the unit worktree, to the run.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "name": {"type": "string", "maxLength": 120},
                    "content": {"type": "string"},
                    "path": {"type": "string"},
                },
                "required": ["name"],
            }),
        },
        Tool {
            name: "kads_subagent_call",
            roles: ANY,
            description: "Call a configured subagent (DESIGN-ROLES §2.2): it runs `task` with `inputs` in a recorded child run and returns its result. Capped by max_calls and budget.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "name": {"type": "string"},
                    "task": {"type": "string"},
                    "inputs": {"type": "object"},
                },
                "required": ["name", "task"],
            }),
        },
        Tool {
            name: "kads_unit_query",
            roles: DECIDE_SUPERVISE,
            description: "Filtered, read-only, capped listing of units (id, kind, title, step, state, status, tier, pct, lane). Every filter is an exact match; all are optional.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "status": {"type": "string"},
                    "step": {"type": "string"},
                    "state": {"type": "string"},
                    "kind": {"type": "string"},
                    "parent": {"type": "string"},
                    "limit": {"type": "integer", "minimum": 1, "maximum": 200},
                },
                "additionalProperties": false,
            }),
        },
        Tool {
            name: "kads_hold",
            roles: ANY,
            description: "Park the unit with a reason (status held).",
            input_schema: json!({
                "type": "object",
                "properties": {"reason": {"type": "string", "maxLength": 500}},
                "required": ["reason"],
            }),
        },
        Tool {
            name: "kads_ask_human",
            roles: ANY,
            description: "Park the unit with a question for a person and notify the owner.",
            input_schema: json!({
                "type": "object",
                "properties": {"question": {"type": "string", "maxLength": 500}},
                "required": ["question"],
            }),
        },
        Tool {
            name: "kads_train_status",
            roles: SUPERVISE,
            description: "The merge train: recent Train events, the lock, and the candidate count (read-only).",
            input_schema: json!({"type": "object", "properties": {"train": {"type": "string", "description": "optional: keep only events whose summary mentions this name"}}}),
        },
        Tool {
            name: "kads_train_action",
            roles: SUPERVISE,
            description: "Act on the train through the declared action list (rerun-gate, drop-member, bisect, promote-request, repair-queue). Refused unless the supervisor enables train actions.",
            input_schema: json!({
                "type": "object",
                "properties": {"action": {"type": "string"}, "args": {"type": "object"}},
                "required": ["action"],
            }),
        },
        Tool {
            name: "kads_why",
            roles: SUPERVISE_HUMAN,
            description: "The explain engine output for a unit or lane, or the train state (give exactly one of unit, lane, train).",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "unit": {"type": "string"},
                    "lane": {"type": "string"},
                    "train": {"type": "boolean"},
                },
            }),
        },
    ]
}

/// Lowercase config spelling of a role kind, as roles.toml writes it.
pub fn kind_name(kind: RoleKind) -> &'static str {
    match kind {
        RoleKind::Scan => "scan",
        RoleKind::Decide => "decide",
        RoleKind::Work => "work",
        RoleKind::Review => "review",
        RoleKind::Check => "check",
        RoleKind::Integrate => "integrate",
        RoleKind::Supervise => "supervise",
        RoleKind::Human => "human",
    }
}

/// Whether an allowlist pattern matches a tool name. A trailing `*` is a prefix match; `.` and
/// `_` are the same separator, so `kads.*`, `kads_*` and `kads_task_get` all work as written.
pub fn pattern_matches(pattern: &str, tool: &str) -> bool {
    let p = pattern.replace('.', "_");
    let t = tool.replace('.', "_");
    match p.strip_suffix('*') {
        Some(prefix) => t.starts_with(prefix),
        None => p == t,
    }
}

/// `Ok` when the session may call `tool`; otherwise the reason, which becomes the refusal text.
pub fn allowed(scope: &Scope, tool: &str) -> Result<(), String> {
    let table = table();
    let Some(entry) = table.iter().find(|t| t.name == tool) else {
        return Err(format!("unknown tool `{tool}`"));
    };
    // D-184: a role may be granted a read-only tool its kind is not listed for (`read_tools`).
    let granted = kads_core::config::roles::READ_GRANTABLE_TOOLS.contains(&tool) && scope.role_grants.iter().any(|g| g == tool);
    if !entry.roles.is_empty() && !entry.roles.contains(&scope.role_kind) && !granted {
        let listed: Vec<&str> = entry.roles.iter().map(|k| kind_name(*k)).collect();
        return Err(format!(
            "role kind `{}` may not call `{tool}` (allowed for: {})",
            kind_name(scope.role_kind),
            listed.join(", ")
        ));
    }
    if !scope.tools_allow.iter().any(|p| pattern_matches(p, tool)) {
        return Err(format!(
            "agent `{}` does not allow `{tool}` (tools = {:?})",
            scope.agent, scope.tools_allow
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scope(kind: RoleKind, tools: &[&str]) -> Scope {
        Scope {
            run: 1,
            unit: "u".into(),
            step: "s".into(),
            role: "r".into(),
            role_kind: kind,
            agent: "a".into(),
            tools_allow: tools.iter().map(|s| s.to_string()).collect(),
            role_grants: Vec::new(),
        }
    }

    #[test]
    fn spec_table_is_complete() {
        let names: Vec<&str> = table().iter().map(|t| t.name).collect();
        assert_eq!(names.len(), 14);
        assert!(names.contains(&"kads_why"));
    }

    #[test]
    fn globs_and_exact_names() {
        assert!(pattern_matches("kads.*", "kads_task_get"));
        assert!(pattern_matches("kads_*", "kads_task_get"));
        assert!(pattern_matches("kads_task_get", "kads_task_get"));
        assert!(!pattern_matches("kads_task_get", "kads_progress"));
        assert!(!pattern_matches("bash", "kads_task_get"));
    }

    #[test]
    fn empty_allowlist_grants_no_kads_tool() {
        let s = scope(RoleKind::Work, &[]);
        assert!(allowed(&s, "kads_task_get").is_err());
    }

    #[test]
    fn role_kind_gates_before_the_allowlist_is_read() {
        let s = scope(RoleKind::Scan, &["kads.*"]);
        let err = allowed(&s, "kads_train_action").unwrap_err();
        assert!(err.contains("role kind `scan`"), "{err}");
        assert!(allowed(&s, "kads_finding_submit").is_ok());
    }

    #[test]
    fn a_role_grant_opens_read_only_tools_only() {
        let mut s = scope(RoleKind::Review, &["kads.*"]);
        assert!(allowed(&s, "kads_why").is_err());
        s.role_grants = vec!["kads_why".into(), "kads_unit_query".into(), "kads_train_status".into(), "kads_train_action".into()];
        assert!(allowed(&s, "kads_why").is_ok());
        assert!(allowed(&s, "kads_unit_query").is_ok());
        assert!(allowed(&s, "kads_train_status").is_ok());
        // A write tool is never opened by a grant, even when the config names it.
        assert!(allowed(&s, "kads_train_action").is_err());
        // The agent allowlist still applies to a granted tool.
        let mut narrow = scope(RoleKind::Review, &["kads_task_get"]);
        narrow.role_grants = vec!["kads_why".into()];
        assert!(allowed(&narrow, "kads_why").unwrap_err().contains("does not allow"));
    }
}
