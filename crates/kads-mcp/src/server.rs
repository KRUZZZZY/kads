//! The MCP server: one request in, one reply out. Every request resolves its session token
//! first; every `tools/call` is checked against the registry, executed or refused, and audited
//! as one event (DESIGN-ROLES §8).

use std::fmt::Display;
use std::path::PathBuf;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use kads_core::config::ConfigSet;
use kads_core::model::{EventKind, UnitStatus};
use kads_core::records::EventRecord;
use kads_store::Store;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::protocol::{
    self, INVALID_PARAMS, INVALID_REQUEST, METHOD_NOT_FOUND, PARSE_ERROR, UNAUTHORIZED,
};
use crate::registry;
use crate::token::{self, Scope};
use crate::tools;

/// Tool calls allowed per run (refused calls count too). Constant for now; the `[mcp]` table in
/// policy.toml is deferred.
pub const RATE_LIMIT_PER_RUN: u64 = 200;

/// Hook for `kads_subagent_call`: receives the scope and the arguments. Absent means the tool
/// refuses with "subagent calls are not enabled for this session".
pub type SubagentHook = Box<dyn Fn(&Scope, &Value) -> Result<Value, String> + Send + Sync>;
/// Hook for `kads_train_action` (the only train tool that acts): receives the scope, the tool name
/// and the arguments, already checked against `tools::TRAIN_ACTIONS`. Absent means the action is
/// refused with "train actions are not enabled (R7)". `kads_train_status` is read-only and needs
/// no hook.
pub type TrainHook = Box<dyn Fn(&Scope, &str, &Value) -> Result<Value, String> + Send + Sync>;
pub type Clock = Box<dyn Fn() -> DateTime<Utc> + Send + Sync>;

/// A failed tool call: the text the agent sees, and optional structured detail (for example the
/// schema errors, each with its JSON pointer) so the agent can fix its output and resubmit.
#[derive(Debug, Clone, PartialEq)]
pub struct Failure {
    pub message: String,
    pub details: Option<Value>,
}

impl Failure {
    pub fn msg(message: impl Into<String>) -> Failure {
        Failure {
            message: message.into(),
            details: None,
        }
    }
}

/// Any store, config or I/O error inside a tool becomes a plain failure with its full chain.
pub(crate) fn internal(e: impl Display) -> Failure {
    Failure::msg(format!("{e:#}"))
}

pub struct Server {
    pub(crate) cfg: Arc<ConfigSet>,
    pub(crate) db_path: PathBuf,
    pub(crate) clock: Clock,
    pub(crate) subagent_hook: Option<SubagentHook>,
    pub(crate) train_hook: Option<TrainHook>,
}

impl Server {
    /// A server over `cfg` and the store at `db_path`, on the system clock, with no hooks.
    pub fn new(cfg: Arc<ConfigSet>, db_path: impl Into<PathBuf>) -> Server {
        Server {
            cfg,
            db_path: db_path.into(),
            clock: Box::new(Utc::now),
            subagent_hook: None,
            train_hook: None,
        }
    }

    pub fn with_clock(mut self, clock: Clock) -> Server {
        self.clock = clock;
        self
    }

    pub fn with_subagent_hook(mut self, hook: SubagentHook) -> Server {
        self.subagent_hook = Some(hook);
        self
    }

    pub fn with_train_hook(mut self, hook: TrainHook) -> Server {
        self.train_hook = Some(hook);
        self
    }

    pub(crate) fn now(&self) -> DateTime<Utc> {
        (self.clock)()
    }

    pub(crate) fn open(&self) -> Result<Store, Failure> {
        Store::open(&self.db_path).map_err(internal)
    }

    /// Resolve a token now. Used by the socket handshake and by every request.
    pub fn check_token(&self, token: &str) -> Result<Scope, String> {
        let store = self.open().map_err(|f| f.message)?;
        token::resolve(&store, &self.cfg, token, self.now()).map_err(|e| format!("{e:#}"))
    }

    /// One raw line in, one raw reply line out. `None` when the message needs no reply.
    pub fn handle_line(&self, token: &str, line: &str) -> Option<String> {
        let reply = match serde_json::from_str::<Value>(line) {
            Ok(message) => self.handle(token, message)?,
            Err(e) => protocol::error(&Value::Null, PARSE_ERROR, format!("parse error: {e}")),
        };
        Some(reply.to_string())
    }

    /// One JSON-RPC message in, its reply out. `None` for notifications (no `id`).
    pub fn handle(&self, token: &str, message: Value) -> Option<Value> {
        let Some(obj) = message.as_object() else {
            return Some(protocol::error(
                &Value::Null,
                INVALID_REQUEST,
                "message must be a JSON object",
            ));
        };
        let id = obj.get("id").cloned();
        let Some(method) = obj
            .get("method")
            .and_then(Value::as_str)
            .map(str::to_string)
        else {
            return id.map(|id| protocol::error(&id, INVALID_REQUEST, "missing method"));
        };
        let params = obj.get("params").cloned().unwrap_or(Value::Null);

        let scope = match self.check_token(token) {
            Ok(scope) => scope,
            Err(reason) => return id.map(|id| protocol::error(&id, UNAUTHORIZED, reason)),
        };

        // Notifications (no id) get no reply, `notifications/initialized` included.
        let Some(id) = id else {
            if method == "tools/call" {
                // Still executed and audited; only the reply is dropped.
                let _ = self.call_tool(&scope, &Value::Null, &params);
            }
            return None;
        };
        let reply = match method.as_str() {
            "initialize" => protocol::result(&id, protocol::initialize_result()),
            "ping" => protocol::result(&id, json!({})),
            "tools/list" => protocol::result(&id, json!({"tools": self.list_tools(&scope)})),
            "tools/call" => self.call_tool(&scope, &id, &params),
            _ => protocol::error(&id, METHOD_NOT_FOUND, format!("method not found: {method}")),
        };
        Some(reply)
    }

    fn list_tools(&self, scope: &Scope) -> Vec<Value> {
        registry::table()
            .into_iter()
            .filter(|t| registry::allowed(scope, t.name).is_ok())
            .map(|t| json!({"name": t.name, "description": t.description, "inputSchema": t.input_schema}))
            .collect()
    }

    fn call_tool(&self, scope: &Scope, id: &Value, params: &Value) -> Value {
        let Some(name) = params.get("name").and_then(Value::as_str) else {
            return protocol::error(id, INVALID_PARAMS, "tools/call needs params.name");
        };
        let args = params
            .get("arguments")
            .cloned()
            .unwrap_or_else(|| json!({}));
        if !args.is_object() {
            return protocol::error(id, INVALID_PARAMS, "params.arguments must be an object");
        }

        let outcome = self.run_tool(scope, name, &args);
        let (text, is_error) = match &outcome {
            Ok(value) => (value.to_string(), false),
            Err(failure) => match &failure.details {
                None => (failure.message.clone(), true),
                Some(details) => (
                    json!({"error": failure.message, "details": details}).to_string(),
                    true,
                ),
            },
        };
        // The audit row is part of the call: if it cannot be written, the call is reported as failed.
        if let Err(e) = self.audit(scope, name, &args, &outcome) {
            return protocol::result(
                id,
                protocol::tool_result(&format!("audit write failed: {e:#}"), true),
            );
        }
        protocol::result(id, protocol::tool_result(&text, is_error))
    }

    /// Rate limit, then the registry checks, then the tool itself.
    fn run_tool(&self, scope: &Scope, name: &str, args: &Value) -> Result<Value, Failure> {
        let mut store = self.open()?;
        let key = format!("mcp.calls.run{}", scope.run);
        let used: u64 = store
            .kv_get(&key)
            .map_err(internal)?
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        store
            .kv_set(&key, &(used + 1).to_string(), self.now())
            .map_err(internal)?;
        if used >= RATE_LIMIT_PER_RUN {
            return Err(Failure::msg(format!(
                "rate limit: {RATE_LIMIT_PER_RUN} tool calls per run"
            )));
        }
        registry::allowed(scope, name).map_err(Failure::msg)?;
        tools::call(self, &mut store, scope, name, args)
    }

    /// One Supervisor event per tools/call: who, which tool, the argument digest, and the outcome.
    fn audit(
        &self,
        scope: &Scope,
        tool: &str,
        args: &Value,
        outcome: &Result<Value, Failure>,
    ) -> anyhow::Result<()> {
        let store = Store::open(&self.db_path)?;
        let (ok, summary) = match outcome {
            Ok(_) => (true, format!("tool {tool} ok")),
            Err(f) => (false, format!("tool {tool} refused: {}", f.message)),
        };
        let args_sha256 = hex(&Sha256::digest(args.to_string().as_bytes()));
        let ev = EventRecord::new(
            EventKind::Supervisor,
            &format!("mcp:{}", scope.agent),
            summary,
        )
        .at(self.now())
        .unit(scope.unit.clone())
        .data(json!({"tool": tool, "args_sha256": args_sha256, "ok": ok, "run": scope.run}));
        store.append_event(&ev)?;
        Ok(())
    }
}

/// The `unit_status` reason used by `kads_hold` and `kads_ask_human`.
pub(crate) fn park(
    store: &mut Store,
    scope: &Scope,
    reason: &str,
    actor: &str,
    now: DateTime<Utc>,
) -> Result<(), Failure> {
    store
        .set_status(&scope.unit, UnitStatus::Held, reason, actor, now)
        .map_err(internal)?;
    if let Some(mut unit) = store.get_unit(&scope.unit).map_err(internal)? {
        unit.state = Some(kads_core::model::StepState::Held);
        unit.updated_at = now;
        store.upsert_unit(&unit).map_err(internal)?;
    }
    Ok(())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
