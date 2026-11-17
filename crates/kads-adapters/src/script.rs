//! Generic adapter for providers whose adapter is `command`: the configured
//! command runs with the prompt on stdin and reports progress as JSON lines.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use kads_core::model::WindowKind;
use serde_json::Value;

use crate::adapter::{check_account, Adapter, CommandSpec, StreamState};
use crate::types::{AccountProof, AdapterError, Caps, Outcome, SessionRequest, StopReason};
use crate::{session_argv, template_vars};

/// Recognised stdout lines (anything else is ignored):
/// `{"type":"usage","input":N,"output":N,"cache_read":N,"cache_write":N,"cost_usd":F}`
/// (one line per request), `{"type":"session","id":"..."}`, `{"type":"text","text":"..."}`,
/// and `{"type":"limit","until":"RFC3339","window":"five_hour","reason":"..."}`.
pub struct ScriptAdapter;

impl Adapter for ScriptAdapter {
    fn id(&self) -> &str {
        "command"
    }

    fn effective_account(&self, req: &SessionRequest) -> Result<Option<AccountProof>, AdapterError> {
        match &req.account {
            Some(spec) => check_account(spec).map(Some),
            None => Ok(None),
        }
    }

    /// The command template is expanded like the other adapters' (`{model} {effort} {cwd} {out}
    /// {mode} {mode_sandbox} {readonly_flag} {session_out} {resume}`), so `["clef-run", "{model}"]`
    /// starts `clef-run clef-flash`. There is no default tail: the argv is the template as written.
    fn command(&self, req: &SessionRequest) -> CommandSpec {
        let effort = req.effort.map(|e| e.to_string()).unwrap_or_default();
        let session_out = req.run_dir.join("command-session.json");
        let vars = template_vars(req, effort, &session_out);
        let (program, mut args) = session_argv(req, &vars, &[]);
        if let Some(id) = &req.resume {
            args.push("--resume".to_string());
            args.push(id.clone());
        }
        let mut env = BTreeMap::new();
        if let Some(acc) = &req.account {
            env.insert(
                "CLAUDE_CONFIG_DIR".to_string(),
                acc.config_dir.display().to_string(),
            );
            env.insert("KADS_ACCOUNT".to_string(), acc.name.clone());
        }
        CommandSpec {
            program,
            args,
            env,
            stdin: req.prompt.clone(),
        }
    }

    fn on_line(&self, line: &str, st: &mut StreamState, caps: &Caps) -> Option<StopReason> {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            return None;
        };
        match v.get("type").and_then(Value::as_str) {
            Some("usage") => {
                let input = u64_field(&v, "input");
                let output = u64_field(&v, "output");
                let cache_read = u64_field(&v, "cache_read");
                let cache_write = u64_field(&v, "cache_write");
                let usage = &mut st.usage;
                usage.requests = usage.requests.saturating_add(1);
                usage.input = usage.input.saturating_add(input);
                usage.output = usage.output.saturating_add(output);
                usage.cache_read = usage.cache_read.saturating_add(cache_read);
                usage.cache_write = usage.cache_write.saturating_add(cache_write);
                usage.cost_usd += f64_field(&v, "cost_usd");
                // Context of this request: everything it read, fresh or cached.
                let ctx = input.saturating_add(cache_read).saturating_add(cache_write);
                usage.peak_ctx = usage.peak_ctx.max(ctx);
                if let Some(cap) = caps.context_cap {
                    if ctx > cap {
                        return Some(StopReason::ContextCap { got: ctx, cap });
                    }
                }
                if let Some(cap) = caps.max_requests {
                    if usage.requests > cap {
                        return Some(StopReason::RequestCap { cap });
                    }
                }
                if let Some(cap) = caps.cost_cap_usd {
                    if usage.cost_usd > cap {
                        return Some(StopReason::CostCap {
                            usd: usage.cost_usd,
                            cap,
                        });
                    }
                }
                None
            }
            Some("session") => {
                if let Some(id) = v.get("id").and_then(Value::as_str) {
                    st.session_id = Some(id.to_string());
                }
                None
            }
            Some("text") => {
                if let Some(t) = v.get("text").and_then(Value::as_str) {
                    st.last_text = t.to_string();
                }
                None
            }
            Some("limit") => {
                let until: Option<DateTime<Utc>> = v
                    .get("until")
                    .and_then(Value::as_str)
                    .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                    .map(|d| d.with_timezone(&Utc));
                let window = v
                    .get("window")
                    .and_then(|w| serde_json::from_value::<WindowKind>(w.clone()).ok());
                let reason = v
                    .get("reason")
                    .and_then(Value::as_str)
                    .unwrap_or("limit reached")
                    .to_string();
                st.limit_hint = Some(Outcome::Limit {
                    reason,
                    until,
                    window,
                });
                None
            }
            _ => None,
        }
    }

    fn detect_limit(
        &self,
        _rc: i32,
        st: &StreamState,
        _log_tail: &str,
        _elapsed_s: u64,
        _caps: &Caps,
    ) -> Option<Outcome> {
        st.limit_hint.clone()
    }
}

fn u64_field(v: &Value, key: &str) -> u64 {
    v.get(key).and_then(Value::as_u64).unwrap_or(0)
}

fn f64_field(v: &Value, key: &str) -> f64 {
    v.get(key).and_then(Value::as_f64).unwrap_or(0.0)
}
