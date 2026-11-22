//! The external-command contract for stages.
//!
//! A stage with `command = [...]` is spawned without a shell. The runner writes one JSON object
//! to its stdin and reads its stdout.
//!
//! **stdin** (one object, then EOF):
//!
//! ```text
//! {"stage": "<name>", "kind": "<kind>",
//!  "inputs": {"<input name>": <value of kv "artifact.<input name>", or null if unset>},
//!  "now": "<RFC3339 UTC>",
//!  "params": {}}
//! ```
//!
//! **stdout**: any number of lines; the *last line that starts with `{` and ends with `}`* is the
//! result, and it must be a single-line JSON object:
//!
//! ```text
//! {"ok": true, "summary": "text",
//!  "outputs": {"<name>": <json value>},
//!  "signals": {"<name>": true},
//!  "events": [{"kind": "stage", "summary": "text"}],
//!  "retry_after_s": 300}
//! ```
//!
//! * `ok` is required. `summary`, `outputs`, `signals`, `events` default to empty and
//!   `retry_after_s` to absent.
//! * Each output is stored as kv `artifact.<name>` (its JSON text). Outputs are used only when
//!   the run succeeds (exit status 0 and `ok: true`).
//! * A signal is stored as kv `signal.<name>` = `"true"`/`"false"` only when the stage declares
//!   `"signal:<name>"` in its `outputs`. Undeclared signals are ignored and reported.
//! * Each event is appended to the audit log as kind `stage`, actor `stage:<name>`.
//! * `retry_after_s` (D-111): the stage is not run again before that many seconds from now, whether
//!   the run succeeded or failed (kv `stage.<name>.not_before`; capped at 30 days).
//!
//! Anything else on stdout is ignored. Stderr and stdout are both written to
//! `<log dir>/<stage>.log`. A non-zero exit, a timeout, an unparsable result or `ok: false` is a
//! failure (see `runner`).

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// What the runner sends to a stage (stdin of a command, argument of an internal stage).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct StageInput {
    pub stage: String,
    pub kind: String,
    pub inputs: BTreeMap<String, Value>,
    pub now: DateTime<Utc>,
    #[serde(default)]
    pub params: BTreeMap<String, Value>,
}

/// What a stage reports back.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct StageOutput {
    pub ok: bool,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub outputs: BTreeMap<String, Value>,
    #[serde(default)]
    pub signals: BTreeMap<String, bool>,
    #[serde(default)]
    pub events: Vec<StageEvent>,
    #[serde(default)]
    pub retry_after_s: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct StageEvent {
    #[serde(default = "stage_kind")]
    pub kind: String,
    pub summary: String,
}

fn stage_kind() -> String {
    "stage".into()
}

/// Parse a command's stdout: the last line that is a JSON object is the result.
pub fn parse_output(stdout: &str) -> Result<StageOutput, String> {
    let line = stdout
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| l.starts_with('{') && l.ends_with('}'))
        .ok_or_else(|| "no JSON object line in stage output".to_string())?;
    serde_json::from_str::<StageOutput>(line).map_err(|e| format!("bad stage output JSON: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn last_object_line_wins() {
        let out = "starting\n{\"ok\": false, \"summary\": \"early\"}\nnoise\n{\"ok\": true, \"summary\": \"late\"}\nbye\n";
        let parsed = parse_output(out).unwrap();
        assert!(parsed.ok);
        assert_eq!(parsed.summary, "late");
    }

    #[test]
    fn missing_or_bad_result_is_an_error() {
        assert!(parse_output("just text\n").is_err());
        assert!(parse_output("{\"summary\": \"no ok field\"}\n").is_err());
        assert!(parse_output("").is_err());
    }

    #[test]
    fn optional_fields_default() {
        let parsed = parse_output("{\"ok\": true}").unwrap();
        assert!(parsed.outputs.is_empty() && parsed.signals.is_empty() && parsed.events.is_empty());
        assert_eq!(parsed.retry_after_s, None);
    }
}
