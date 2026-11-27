//! Agent selection for a generic role (DESIGN-ROLES §2.3). Moved here from `kads-job` (D-56) so
//! the dispatch engine can resolve the account a start will run under, with the same rule the job
//! uses when it runs the session.

use kads_core::config::{ConfigSet, Lane, Role, Select};
use kads_core::expr::{Expr, Value as ExprValue};
use kads_core::prompt::fnv1a;
use kads_core::records::Unit;
use kads_quota::admit::{admit, Admit};

use crate::expr_ctx::EvalCtx;
use crate::world::World;

/// The agent a role runs for a unit on a lane (DESIGN-ROLES §2.3). A role that names agents
/// selects among them: `ladder` uses the agent for the unit's round (the last one once the rounds
/// run out), `round-robin` hashes the unit id, `cheapest-available` takes the first agent whose
/// account admits a start now (D-177; the first agent when none does), and `expr`
/// evaluates `select_expr` to an agent name. A role that names none takes the lane's own runner as
/// the implicit agent `lane:<name>`. `None` when nothing matches.
///
/// The role's agents come first on purpose: a lane's runner used to hide them, and then their
/// subagents and MCP tool allowlist were never reachable from the session.
pub fn select_agent(cfg: &ConfigSet, role: &Role, unit: &Unit, lane: Option<&Lane>, world: &World) -> Option<String> {
    let n = role.agents.len();
    if n == 0 {
        let lane = lane?;
        let runner = lane.runner.as_ref()?;
        return (runner.pairing.is_some() || runner.model.is_some()).then(|| format!("lane:{}", lane.name));
    }
    match role.select {
        Select::Ladder => {
            let round = unit.round.max(1) as usize;
            Some(role.agents[(round - 1).min(n - 1)].clone())
        }
        Select::RoundRobin => Some(role.agents[(fnv1a(unit.id.as_bytes()) % n as u64) as usize].clone()),
        Select::CheapestAvailable => {
            // D-177: a failover list. The first agent whose account admits a start now (an agent with
            // no account of its own, or an account with no quota sample yet, counts as admitted); the
            // first agent when none does, so the lane's own admission still holds the start.
            let admitted = |name: &&String| match cfg.agent(name).and_then(|a| a.account.as_deref()) {
                Some(account) => matches!(admit(cfg, &world.quota, account, unit.urgent, world.now), Admit::Ok | Admit::Unknown),
                None => true,
            };
            Some(role.agents.iter().find(admitted).unwrap_or(&role.agents[0]).clone())
        }
        Select::Expr => {
            let expr = Expr::parse(&role.select_expr).ok()?;
            let ctx = EvalCtx { cfg, world, lane, unit: Some(unit), depth: 0, facts: None };
            match expr.eval(&ctx) {
                ExprValue::Str(name) => Some(name),
                _ => None,
            }
        }
    }
}
