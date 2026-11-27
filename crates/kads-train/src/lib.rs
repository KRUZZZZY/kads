//! Merge train, gates, doctor, backup.
//!
//! Autopilot rules (area 05 §4) are in [`autopilot`]. The merge train (area 05 §1, simplified)
//! is in [`train`], the gate runner and regression comparison in [`gate`], and the verdict type
//! in [`verdict`]. The conflict forecast and freshness gate are in [`forecast`]. Port jobs are in [`port`],
//! the train doctor in [`doctor`], the CI gate and submission in [`ci`], the "fixes first" submit gate (D-152) in [`ci_gate`], the CI watch in
//! [`ci_watch`], accepted CI repairs in [`ci_repair`], and the local backup with its secret scan in
//! [`backup`]. The worktree garbage collector (D-104) is in [`worktree_gc`], run-folder retention (D-164) in
//! [`runs_gc`].

pub mod autopilot;
pub mod backup;
pub mod ci;
pub mod ci_gate;
pub mod ci_repair;
pub mod ci_watch;
pub mod doctor;
pub mod forecast;
pub mod gate;
pub mod handoff;
pub mod integrated;
pub mod port;
pub mod repair;
pub mod repair_trees_gc;
pub mod review;
pub mod runs_gc;
pub mod sweep;
pub mod train;
pub mod verdict;
pub mod versions;
pub mod watch;
pub mod worktree_gc;

pub use autopilot::{run_autopilot, AutopilotReport};
pub use backup::{backup, secret_scan, train_record, verify_train_record, BackupReport, TrainRecordReport};
pub use ci::{ci_allowed, submit_ci, watch_allowed, CiEnv, Step};
pub use doctor::{
    apply_diagnosis, doctor_brief, ladder_next, note_failure, note_promoted, signature,
    verify_diagnosis, DoctorRequest,
};
pub use gate::{compare, CommandGate, Gate, GateRun, GateStatus};
pub use port::queue_port;
pub use train::{
    current_fix_base, exclude_member, is_oom_kill, last_train_oom, rerun_gates, run_train, why_train, GateCheck,
    TrainCtx, OOM_REASON,
};
pub use verdict::TrainVerdict;
