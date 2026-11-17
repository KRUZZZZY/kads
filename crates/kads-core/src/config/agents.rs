//! agents.toml: reusable "who" entries (`[[agent]]`), each with optional subagents
//! (`[[agent.subagent]]`). DESIGN-ROLES §2. Optional: a config without the file has no agents.

use serde::{Deserialize, Deserializer, Serialize};

use super::lanes::Runner;

/// A list of strings written either as one string or as an array of strings. Deserializes to
/// `Vec<String>` in both forms; the empty default means "no prompt files" or "no tools".
#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
#[serde(transparent)]
pub struct OneOrMany(pub Vec<String>);

impl<'de> Deserialize<'de> for OneOrMany {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            One(String),
            Many(Vec<String>),
        }
        Ok(OneOrMany(match Raw::deserialize(d)? {
            Raw::One(s) => vec![s],
            Raw::Many(v) => v,
        }))
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct AgentsFile {
    pub agent: Vec<Agent>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Agent {
    pub name: String,
    /// Required in practice: `runner = { pairing = "p" }` or `runner = { model = "m" }`.
    #[serde(default)]
    pub runner: Runner,
    /// Required for claude runners (checked by validation, as for lanes).
    #[serde(default)]
    pub account: Option<String>,
    /// Agent-level prompt files, prepended to the role prompt.
    #[serde(default)]
    pub prompt: OneOrMany,
    /// MCP/tool allowlist handed to the session.
    #[serde(default)]
    pub tools: Vec<String>,
    /// Name of a `[[sandbox]]` in sandboxes.toml.
    #[serde(default)]
    pub sandbox: Option<String>,
    #[serde(default)]
    pub unsandboxed: bool,
    #[serde(default)]
    pub context_cap: Option<u64>,
    #[serde(default)]
    pub max_requests: Option<u32>,
    #[serde(default)]
    pub cost_cap_usd: Option<f64>,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub subagent: Vec<Subagent>,
    /// Prompt files a duet runner renders for its lead and worker turns instead of its built-in
    /// templates (D-61). Read only when the agent's runner names a pairing.
    #[serde(default)]
    pub duet_prompts: DuetPrompts,
}

/// `duet_prompts` of an agent (D-61): one minijinja template per duet turn, each a path relative to
/// the config directory. A template is rendered with the unit's prompt context and the `duet`
/// object the runner sets for that turn. An absent key keeps the built-in text of that turn.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, default)]
pub struct DuetPrompts {
    /// The lead's planning turn.
    pub plan: Option<String>,
    /// The lead's review of one packet.
    pub review: Option<String>,
    /// The lead's second ask after a reply that did not parse.
    pub retry: Option<String>,
    /// The lead's final report (TOML key `final`).
    #[serde(rename = "final")]
    pub final_report: Option<String>,
    /// The worker's turn on one packet.
    pub worker: Option<String>,
}

impl DuetPrompts {
    /// Every configured `(key, path)` in a fixed order.
    pub fn entries(&self) -> Vec<(&'static str, &str)> {
        [
            ("plan", self.plan.as_deref()),
            ("review", self.review.as_deref()),
            ("retry", self.retry.as_deref()),
            ("final", self.final_report.as_deref()),
            ("worker", self.worker.as_deref()),
        ]
        .into_iter()
        .filter_map(|(key, path)| path.map(|p| (key, p)))
        .collect()
    }

    /// The configured paths, in the order of [`DuetPrompts::entries`].
    pub fn paths(&self) -> Vec<String> {
        self.entries().into_iter().map(|(_, p)| p.to_string()).collect()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Subagent {
    pub name: String,
    pub runner: Runner,
    #[serde(default)]
    pub prompt: OneOrMany,
    #[serde(default)]
    pub mode: SubagentMode,
    #[serde(default = "five")]
    pub max_calls: u32,
    #[serde(default)]
    pub budget: Budget,
    /// Boolean expression; the subagent is offered only when it is true. Empty means always.
    #[serde(default)]
    pub when: String,
    #[serde(default)]
    pub tools: Vec<String>,
}

/// How a parent agent uses a subagent (DESIGN-ROLES §2.2).
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum SubagentMode {
    #[default]
    Delegate,
    Verify,
    Scout,
    Parallel,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct Budget {
    pub tokens: Option<u64>,
    pub usd: Option<f64>,
}

fn five() -> u32 {
    5
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::parse_file;

    #[test]
    fn one_or_many_accepts_a_string_or_an_array() {
        let text = "[[agent]]\nname = \"a\"\nprompt = \"p.md\"\n\n[[agent]]\nname = \"b\"\nprompt = [\"x.md\", \"y.md\"]\n";
        let f: AgentsFile = parse_file("agents.toml", text).unwrap();
        assert_eq!(f.agent[0].prompt, OneOrMany(vec!["p.md".to_string()]));
        assert_eq!(f.agent[1].prompt, OneOrMany(vec!["x.md".to_string(), "y.md".to_string()]));
        assert!(f.agent[0].tools.is_empty());
        assert!(!f.agent[0].unsandboxed);
    }

    #[test]
    fn subagent_defaults_and_its_required_runner() {
        let text = "[[agent]]\nname = \"lead\"\n\n[[agent.subagent]]\nname = \"s\"\nrunner = { model = \"m\" }\n";
        let f: AgentsFile = parse_file("agents.toml", text).unwrap();
        let s = &f.agent[0].subagent[0];
        assert_eq!(s.mode, SubagentMode::Delegate);
        assert_eq!(s.max_calls, 5);
        assert_eq!(s.budget, Budget::default());
        assert_eq!(s.runner.model.as_deref(), Some("m"));

        let missing = "[[agent]]\nname = \"lead\"\n\n[[agent.subagent]]\nname = \"s\"\n";
        let err = parse_file::<AgentsFile>("agents.toml", missing).unwrap_err();
        assert!(err.message.contains("runner"), "{err}");
    }

    #[test]
    fn unknown_subagent_mode_is_rejected() {
        let text = "[[agent]]\nname = \"lead\"\n\n[[agent.subagent]]\nname = \"s\"\nrunner = { model = \"m\" }\nmode = \"boss\"\n";
        let err = parse_file::<AgentsFile>("agents.toml", text).unwrap_err();
        assert!(err.message.contains("boss"), "{err}");
        assert_eq!(err.line, 7, "{err}");
    }

    #[test]
    fn duet_prompts_are_optional_and_name_their_turns() {
        let text = "[[agent]]\nname = \"a\"\nduet_prompts = { plan = \"p.md\", final = \"f.md\" }\n\n[[agent]]\nname = \"b\"\n";
        let f: AgentsFile = parse_file("agents.toml", text).unwrap();
        let d = &f.agent[0].duet_prompts;
        assert_eq!(d.entries(), vec![("plan", "p.md"), ("final", "f.md")]);
        assert_eq!(d.final_report.as_deref(), Some("f.md"));
        assert!(f.agent[1].duet_prompts.entries().is_empty());
        let err = parse_file::<AgentsFile>("agents.toml", "[[agent]]\nname = \"a\"\nduet_prompts = { lead = \"x.md\" }\n").unwrap_err();
        assert!(err.message.contains("lead"), "{err}");
    }

    #[test]
    fn unknown_agent_key_is_rejected() {
        let err = parse_file::<AgentsFile>("agents.toml", "[[agent]]\nname = \"a\"\nbogus = 1\n").unwrap_err();
        assert!(err.message.contains("bogus"), "{err}");
    }
}
