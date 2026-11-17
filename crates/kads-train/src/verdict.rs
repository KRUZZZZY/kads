//! Outcome of one train attempt. Every outcome is its own variant; there are no exit codes
//! (area 05 pitfall 4).

use serde::Serialize;

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(tag = "verdict", rename_all = "snake_case")]
pub enum TrainVerdict {
    /// Nothing is due yet. Work keeps accumulating; this is not a postponement.
    NotDue { reason: String },
    /// Due, but blocked for now. `clears` says what unblocks it.
    Postponed { reason: String, clears: String },
    /// The fix base moved to `train` at `sha`, carrying the units in `merged`.
    Promoted { train: String, sha: String, merged: Vec<String> },
    /// A check blocked promotion. The fix base did not move.
    Failed { reason: String },
    /// Something broke mid-train (git or store error). The worktree was switched back to
    /// the fix base on a best-effort basis.
    Aborted { error: String },
}

impl TrainVerdict {
    /// Label stored in the `trains.verdict` column.
    pub fn label(&self) -> &'static str {
        match self {
            TrainVerdict::NotDue { .. } => "not_due",
            TrainVerdict::Postponed { .. } => "postponed",
            TrainVerdict::Promoted { .. } => "promoted",
            TrainVerdict::Failed { .. } => "failed",
            TrainVerdict::Aborted { .. } => "aborted",
        }
    }
}
