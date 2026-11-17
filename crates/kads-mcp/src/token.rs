//! Session tokens live in `kads-store` (the table is there); this module re-exports them so the
//! MCP server keeps its paths. See `kads_store::token`.

pub use kads_store::token::{hash_token, issue, resolve, revoke, Scope};
