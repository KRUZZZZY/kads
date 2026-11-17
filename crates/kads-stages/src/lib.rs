//! Pluggable stage runtime.
//!
//! A stage is a named step with inputs, outputs, a `run` (built-in Rust code, or an external
//! command speaking JSON on stdin/stdout), a schedule, `needs` and an `on_fail` policy. The
//! external-command contract is documented in [`contract`]. Scheduling lives in [`schedule`],
//! execution and the kv/event side effects in [`runner`], and static checks of the stage and
//! policy graph in [`graph`].

pub mod analytics;
pub mod benchmark;
pub mod contract;
pub mod digest;
pub mod graph;
pub mod runner;
pub mod schedule;

pub use analytics::{compute as compute_stats, By, Stats};
pub use benchmark::{
    compute as compute_benchmark, fit_logit, markdown as benchmark_markdown, rejection_breakdown, Benchmark,
    BenchmarkStage, Logit, ModelRow,
};
pub use contract::{parse_output, StageEvent, StageInput, StageOutput};
pub use digest::{digest, DigestStage};
pub use graph::{check_graph, order, Problem};
pub use runner::{last_run, run_stage, InternalStage, Registry, StageRun};
pub use schedule::{due, job_when, next_due, parse_when, When};

use std::path::Path;

/// The built-in internal stages: `benchmark` and `digest`. Both read the store at `db`, since
/// `InternalStage::run` receives no store handle.
pub fn default_registry(db: &Path) -> Registry {
    let mut registry = Registry::new();
    registry.register(Box::new(BenchmarkStage::new(db)));
    registry.register(Box::new(DigestStage::new(db)));
    registry
}
