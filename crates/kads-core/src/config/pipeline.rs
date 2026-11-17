//! pipeline.toml: the flow. `[pipeline]` names it, `[[trigger]]` says how units enter it,
//! `[[step]]` places a role in the flow and routes by outcome, and `[status_map]` maps the
//! classic `UnitStatus` values onto `(step, state)`. DESIGN-ROLES §4.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::model::{StepState, UnitStatus};

/// Step-part names that are not declared steps: a status-map value may use them (`hold:held`,
/// `complete:done`, ...). In `next` they appear as `complete`, `drop` or `hold:<reason>`.
pub const PSEUDO_STEPS: &[&str] = &["complete", "hold", "fail", "drop"];

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct PipelineFile {
    pub pipeline: Option<PipelineHead>,
    pub trigger: Vec<Trigger>,
    pub step: Vec<Step>,
    /// `UnitStatus` string -> `"step:state"`, e.g. `in-qa = "review:waiting"`.
    pub status_map: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct PipelineHead {
    pub name: String,
    #[serde(default = "version_one")]
    pub version: u32,
    /// Steps a new unit may start at.
    #[serde(default)]
    pub entry: Vec<String>,
}

/// How units enter the pipeline: `manual`, `schedule:<spec>`, `event:<name>` or `git:<pattern>`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Trigger {
    pub on: String,
    /// Fields for the unit a trigger creates. Values are copied as TOML.
    #[serde(default)]
    pub submit: BTreeMap<String, toml::Value>,
    /// The step a unit created by this trigger enters. Must be a declared step and listed in
    /// `[pipeline].entry`. Unset means `entry[0]`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Step {
    pub name: String,
    pub role: String,
    /// Pin the step to one lane; default is any lane that serves the role.
    #[serde(default)]
    pub lane: Option<String>,
    /// Boolean gate. Empty means always run.
    #[serde(default)]
    pub when: String,
    /// Taken when `when` is false.
    #[serde(default, rename = "else")]
    pub r#else: String,
    /// Outcome -> target (a step name, `complete`, `drop` or `hold:<reason>`).
    #[serde(default)]
    pub next: BTreeMap<String, String>,
    #[serde(default)]
    pub max_rounds: Option<u32>,
    #[serde(default)]
    pub prompt_extra: String,
    /// `all-children` for fan-in; empty means none.
    #[serde(default)]
    pub join: String,
    #[serde(default)]
    pub budget: StepBudget,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct StepBudget {
    pub usd: Option<f64>,
    pub sessions: Option<u32>,
}

/// The `[status_map]` table as typed pairs. Built with [`StatusMap::from_map`]; entries keep the
/// order of the source map (sorted by status string).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct StatusMap {
    entries: Vec<(UnitStatus, String, StepState)>,
}

impl StatusMap {
    /// Parse one `status = "step:state"` entry.
    pub fn parse_entry(status: &str, value: &str) -> Result<(UnitStatus, String, StepState), String> {
        let unit: UnitStatus = status.parse()?;
        let (step, state) = value
            .split_once(':')
            .ok_or_else(|| format!("status_map '{status}': '{value}' is not step:state"))?;
        let step = step.trim();
        if step.is_empty() {
            return Err(format!("status_map '{status}': step name is empty"));
        }
        let state: StepState = state.parse().map_err(|e| format!("status_map '{status}': {e}"))?;
        Ok((unit, step.to_string(), state))
    }

    /// Build from the raw table. Returns the first problem found.
    pub fn from_map(map: &BTreeMap<String, String>) -> Result<Self, String> {
        let entries = map
            .iter()
            .map(|(k, v)| Self::parse_entry(k, v))
            .collect::<Result<Vec<_>, String>>()?;
        Ok(StatusMap { entries })
    }

    pub(crate) fn from_entries(entries: Vec<(UnitStatus, String, StepState)>) -> Self {
        StatusMap { entries }
    }

    /// The `(step, state)` a unit status maps to, if the map has an entry for it.
    pub fn position(&self, status: UnitStatus) -> Option<(String, StepState)> {
        self.entries.iter().find(|(s, _, _)| *s == status).map(|(_, step, state)| (step.clone(), *state))
    }

    /// The unit status written for a unit that arrives at `step:state`, if the map has an entry.
    /// Several statuses may map to one position (the classic map sends queued, rework, retry and
    /// precheck to `fix:waiting`). The plain one of each group wins (D-72), so a unit that arrives
    /// at a step is never written as a check bounce (`precheck`), a blocked build or a feature
    /// re-verify. Without a plain status in the group, the first entry in map order is used.
    pub fn status_for(&self, step: &str, state: StepState) -> Option<UnitStatus> {
        const PLAIN: [UnitStatus; 10] = [
            UnitStatus::Queued,
            UnitStatus::Fixing,
            UnitStatus::InQa,
            UnitStatus::Reviewing,
            UnitStatus::Accepted,
            UnitStatus::Integrating,
            UnitStatus::Integrated,
            UnitStatus::Held,
            UnitStatus::DriverError,
            UnitStatus::Dropped,
        ];
        let mut group = self.entries.iter().filter(|(_, s, st)| s == step && *st == state).map(|(status, _, _)| *status);
        let first = group.next()?;
        if PLAIN.contains(&first) {
            return Some(first);
        }
        Some(group.find(|s| PLAIN.contains(s)).unwrap_or(first))
    }

    pub fn entries(&self) -> &[(UnitStatus, String, StepState)] {
        &self.entries
    }
}

fn version_one() -> u32 {
    1
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::parse_file;

    #[test]
    fn parse_entry_accepts_step_and_state() {
        let (u, step, state) = StatusMap::parse_entry("in-qa", "review:waiting").unwrap();
        assert_eq!((u, step.as_str(), state), (UnitStatus::InQa, "review", StepState::Waiting));
        assert!(StatusMap::parse_entry("nonsense", "review:waiting").unwrap_err().contains("nonsense"));
        assert!(StatusMap::parse_entry("queued", "review").unwrap_err().contains("step:state"));
        assert!(StatusMap::parse_entry("queued", "review:sleeping").unwrap_err().contains("sleeping"));
        assert!(StatusMap::parse_entry("queued", ":waiting").unwrap_err().contains("empty"));
    }

    #[test]
    fn position_and_status_for_are_inverses_for_one_to_one_entries() {
        let map: BTreeMap<String, String> =
            [("fixing", "fix:running"), ("in-qa", "review:waiting")].iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        let sm = StatusMap::from_map(&map).unwrap();
        assert_eq!(sm.position(UnitStatus::Fixing), Some(("fix".to_string(), StepState::Running)));
        assert_eq!(sm.position(UnitStatus::Queued), None);
        assert_eq!(sm.status_for("review", StepState::Waiting), Some(UnitStatus::InQa));
        assert_eq!(sm.status_for("review", StepState::Done), None);
    }

    #[test]
    fn from_map_reports_the_first_bad_entry() {
        let map: BTreeMap<String, String> = [("queued".to_string(), "fix".to_string())].into_iter().collect();
        assert!(StatusMap::from_map(&map).is_err());
    }

    #[test]
    fn next_key_else_and_triggers_parse() {
        let text = "\
[pipeline]
name = \"p\"
version = 3
entry = [\"triage\"]

[[trigger]]
on = \"manual\"
submit = { kind = \"code-review\", n = 2 }

[[step]]
name = \"triage\"
role = \"decide\"
when = \"channel.findings.count > 0\"
else = \"complete\"
next = { done = \"fix\" }
join = \"all-children\"
budget = { sessions = 3 }
";
        let f: PipelineFile = parse_file("pipeline.toml", text).unwrap();
        let head = f.pipeline.unwrap();
        assert_eq!((head.name.as_str(), head.version), ("p", 3));
        assert_eq!(f.trigger[0].submit["n"], toml::Value::Integer(2));
        let step = &f.step[0];
        assert_eq!(step.r#else, "complete");
        assert_eq!(step.next.get("done").map(String::as_str), Some("fix"));
        assert_eq!(step.budget.sessions, Some(3));
        assert_eq!(step.lane, None);
    }

    #[test]
    fn pipeline_version_defaults_to_one() {
        let f: PipelineFile = parse_file("pipeline.toml", "[pipeline]\nname = \"p\"\n").unwrap();
        assert_eq!(f.pipeline.unwrap().version, 1);
    }
}
