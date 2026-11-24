//! KADS MCP server (DESIGN-ROLES §8): the way an agent session talks to KADS. JSON-RPC 2.0 over
//! newline-delimited stdio or a unix socket, scoped per session by a single-run token, with every
//! tool call checked against the agent's allowlist and the role kind, then audited.
//!
//! UNVERIFIED (D-33): the MCP protocol version and the `initialize` shape are written from
//! memory; no real CLI has been run against this server.

pub mod protocol;
pub mod relay;
pub mod registry;
pub mod server;
pub mod token;
mod tools;
pub mod transport;

pub use server::{Clock, Failure, Server, SubagentHook, TrainHook, RATE_LIMIT_PER_RUN};
pub use token::{issue, resolve, revoke, Scope};
pub use tools::OWNED_KEYS;
pub use transport::{relay_session, serve_lines, serve_listener, serve_socket, serve_stdio};
