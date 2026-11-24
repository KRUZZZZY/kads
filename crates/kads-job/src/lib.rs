//! run_job, checks, review, rework, ledger.

pub mod agent_run;
pub mod brief;
pub mod check_run;
pub mod checks;
pub mod human;
pub mod infra;
pub mod intake;
pub mod diagnose;
pub mod decide;
pub mod dossier;
pub mod duet;
pub mod escalate;
pub mod glob;
pub mod ledger;
pub mod pipeline;
pub mod prevention;
pub mod proof;
pub mod review;
pub mod rest_scope;
pub mod review_job;
pub mod run;
pub mod scope_guard;
mod session_run;
pub mod solo;
pub mod status;
pub mod subagent;
pub mod task_card;

/// The pid recorded on a session row: the kads process that runs the session. The supervisor
/// reads it to tell a session whose process is gone (REL-b, D-46) from one still running.
pub(crate) fn owner_pid() -> u32 {
    std::process::id()
}
