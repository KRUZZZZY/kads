//! Session tokens (DESIGN-ROLES §8, D-29): an unguessable, single-run, expiring bearer token
//! that resolves to one run's scope. Only the SHA-256 of the token is stored. The table lives in
//! this crate; `kads-mcp` re-exports these functions, and `kads-job` issues tokens through them.

use std::fs::File;
use std::io::Read;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use chrono::{DateTime, Utc};
use kads_core::config::{ConfigSet, RoleKind};
use kads_core::records::SessionToken;
use crate::Store;
use sha2::{Digest, Sha256};

/// What a valid session token lets its holder do: the run it belongs to, and the role kind and
/// tools allowlist that the config gives its role and agent.
#[derive(Debug, Clone, PartialEq)]
pub struct Scope {
    pub run: i64,
    pub unit: String,
    pub step: String,
    pub role: String,
    pub role_kind: RoleKind,
    pub agent: String,
    /// The agent's `tools` allowlist (agents.toml), as written.
    pub tools_allow: Vec<String>,
    /// The role's `read_tools` (roles.toml, D-184): read-only tools granted beyond its kind's list.
    pub role_grants: Vec<String>,
}

/// Mint a token for one run and store its hash. Returns the raw token; it is not kept anywhere
/// else, so the caller hands it to the session and forgets it.
#[allow(clippy::too_many_arguments)]
pub fn issue(
    store: &Store,
    run: i64,
    unit: &str,
    step: &str,
    role: &str,
    agent: &str,
    ttl: Duration,
    now: DateTime<Utc>,
) -> Result<String> {
    let token = random_token()?;
    let expires = now + chrono::Duration::from_std(ttl).context("token ttl out of range")?;
    store.add_session_token(&SessionToken {
        token_hash: hash_token(&token),
        run,
        unit: unit.to_string(),
        step: step.to_string(),
        role: role.to_string(),
        agent: agent.to_string(),
        expires,
        revoked: false,
    })?;
    Ok(token)
}

/// Resolve a raw token to its scope at `now`. Unknown, revoked and expired tokens are errors.
/// The role kind and tools come from the config, so a config edit applies to the next call.
pub fn resolve(store: &Store, cfg: &ConfigSet, token: &str, now: DateTime<Utc>) -> Result<Scope> {
    let row = store
        .session_token(&hash_token(token))?
        .ok_or_else(|| anyhow!("unknown session token"))?;
    if row.revoked {
        bail!("session token revoked");
    }
    if now >= row.expires {
        bail!("session token expired at {}", row.expires.to_rfc3339());
    }
    let role = cfg
        .role(&row.role)
        .ok_or_else(|| anyhow!("role `{}` is not in the config", row.role))?;
    let agent = cfg
        .agent_view(&row.agent)
        .ok_or_else(|| anyhow!("agent `{}` is not in the config", row.agent))?;
    Ok(Scope {
        run: row.run,
        unit: row.unit,
        step: row.step,
        role: row.role,
        role_kind: role.kind,
        agent: row.agent,
        tools_allow: agent.tools,
        role_grants: role.read_tools.clone(),
    })
}

/// Revoke a token. Returns `false` when no token has this value.
pub fn revoke(store: &Store, token: &str) -> Result<bool> {
    Ok(store.revoke_session_token(&hash_token(token))?)
}

/// SHA-256 of the token, hex. The only form the store keeps.
pub fn hash_token(token: &str) -> String {
    hex(&Sha256::digest(token.as_bytes()))
}

/// 32 bytes from the kernel RNG, hex-encoded (64 characters). `read_exact` on the device, not
/// `std::fs::read`, which would never return for an endless device.
fn random_token() -> Result<String> {
    let mut bytes = [0u8; 32];
    File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .context("reading 32 bytes from /dev/urandom")?;
    Ok(hex(&bytes))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_are_64_hex_and_distinct() {
        let a = random_token().unwrap();
        let b = random_token().unwrap();
        assert_eq!(a.len(), 64);
        assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, b);
    }

    #[test]
    fn hash_is_sha256_hex() {
        // SHA-256("abc")
        assert_eq!(
            hash_token("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
