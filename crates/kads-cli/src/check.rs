//! `kads config check`: load and validate the config set.

use anyhow::Result;

use kads_core::config::ConfigSet;

use crate::ctx::Ctx;
use crate::lane::runner_label;

/// Errors go to stderr, one `file:line:col: message` each, and the result is 1. Otherwise prints
/// `config ok (<first 12 hex of the fingerprint>)` and each warning, and the result is 0. With
/// `explain_legacy`, each lane's roles, steps and agent follow.
pub fn run(ctx: &Ctx, explain_legacy: bool) -> Result<i32> {
    match ctx.load_set() {
        Err(errs) => {
            for e in &errs {
                eprintln!("{e}");
            }
            Ok(1)
        }
        Ok(set) => {
            // A train list file that is set but missing is read as no list by nobody: the train
            // refuses to start on it, so the check reports it as an error (D-99).
            let missing = set.repo.train.missing_list_files(std::path::Path::new(&set.repo.repo.path));
            if !missing.is_empty() {
                for m in &missing {
                    eprintln!("repo.toml: {m}");
                }
                return Ok(1);
            }
            let fingerprint = set.fingerprint();
            println!("config ok ({})", &fingerprint[..12]);
            for w in &set.warnings {
                println!("warning: {w}");
            }
            if explain_legacy {
                explain_lanes(&set);
            }
            Ok(0)
        }
    }
}

/// One line per lane (D-28): the legacy `role` and `kind`, then what the roles model makes of
/// the lane: the roles it serves, the steps they run, and the agent. A lane's agent is the agents
/// its roles name; when they name none, the lane's own runner stands in as `lane:<name>`.
fn explain_lanes(set: &ConfigSet) {
    for lane in &set.lanes.lane {
        let roles = set.lane_roles(lane);
        let steps = set.lane_steps(lane);
        let mut agents: Vec<String> = Vec::new();
        for role in roles.iter().filter_map(|r| set.role(r)) {
            for agent in &role.agents {
                if !agents.contains(agent) {
                    agents.push(agent.clone());
                }
            }
        }
        let agent = if agents.is_empty() { format!("lane:{}", lane.name) } else { agents.join(", ") };
        println!(
            "lane {}: legacy role={} kind={} runner={} → serves roles [{}], steps [{}], agent {}",
            lane.name,
            lane.role,
            lane.kind,
            runner_label(lane),
            roles.join(", "),
            steps.join(", "),
            agent
        );
    }
}
