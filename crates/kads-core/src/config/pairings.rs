//! pairings.toml: duet limits, lean tool sets, model profiles (`[profile.<name>]`) and
//! lead/worker pairings (`[pairing.<name>]`).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::agents::DuetPrompts;
use crate::model::Effort;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct PairingsFile {
    pub limits: DuetLimits,
    pub lean_tools: LeanTools,
    pub profile: BTreeMap<String, Profile>,
    pub pairing: BTreeMap<String, Pairing>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct DuetLimits {
    pub max_cycles: u32,
    pub max_packets_per_plan: u32,
    pub worker_max_requests: u32,
    pub lead_max_requests: u32,
    pub review_diff_chars: u32,
    pub handoff_chars: u32,
    pub json_retries: u32,
}

impl Default for DuetLimits {
    fn default() -> Self {
        DuetLimits {
            max_cycles: 12,
            max_packets_per_plan: 6,
            worker_max_requests: 60,
            lead_max_requests: 60,
            review_diff_chars: 30000,
            handoff_chars: 4000,
            json_retries: 1,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct LeanTools {
    pub worker: Vec<String>,
    pub lead: Vec<String>,
}

impl Default for LeanTools {
    fn default() -> Self {
        LeanTools {
            worker: ["Read", "Edit", "Write", "Bash", "Grep", "Glob", "WebSearch", "WebFetch"].iter().map(|s| s.to_string()).collect(),
            lead: ["Read", "Grep", "Glob"].iter().map(|s| s.to_string()).collect(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    pub model: String,
    #[serde(default)]
    pub effort: Option<Effort>,
    #[serde(default)]
    pub context_cap: Option<u64>,
    #[serde(default)]
    pub autocompact: Option<u64>,
    #[serde(default)]
    pub max_requests: Option<u32>,
    #[serde(default)]
    pub provider_route: Option<String>,
    #[serde(default = "yes")]
    pub lean: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Pairing {
    /// Name of a `[profile.*]` entry.
    pub lead: String,
    /// Name of a `[profile.*]` entry.
    pub worker: String,
    #[serde(default)]
    pub why: String,
    #[serde(default)]
    pub max_cycles: Option<u32>,
    /// Strength override (D-106). Unset: the stronger of the lead's and the worker's profile.
    #[serde(default)]
    pub strength: Option<f64>,
    /// Prompt files a duet of this pairing renders for its turns instead of the built-in text (D-65).
    /// The agent that runs the pairing overrides this table when it names one of its own (D-61).
    #[serde(default)]
    pub duet_prompts: DuetPrompts,
}

fn yes() -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::parse_file;

    #[test]
    fn pairing_duet_prompts_are_optional_and_name_their_turns() {
        let text = "[pairing.a]\nlead = \"l\"\nworker = \"w\"\nduet_prompts = { plan = \"p.md\", final = \"f.md\" }\n\n[pairing.b]\nlead = \"l\"\nworker = \"w\"\n";
        let f: PairingsFile = parse_file("pairings.toml", text).unwrap();
        let d = &f.pairing["a"].duet_prompts;
        assert_eq!(d.entries(), vec![("plan", "p.md"), ("final", "f.md")]);
        assert!(f.pairing["b"].duet_prompts.entries().is_empty());
        let err = parse_file::<PairingsFile>("pairings.toml", "[pairing.a]\nlead = \"l\"\nworker = \"w\"\nduet_prompts = { lead = \"x.md\" }\n").unwrap_err();
        assert!(err.message.contains("lead"), "{err}");
    }
}
