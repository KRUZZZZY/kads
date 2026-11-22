//! Quota probes, windows, account admission.

pub mod admit;
pub mod autoscale;
pub mod budget;
pub mod limits;
pub mod pace;
pub mod probe;
pub mod rate_limit;
pub mod resources;

pub mod protect;

pub use admit::{admit, admit_session, choose_account, choose_account_session, is_quota_block, AccountChoice, Admit, ExternalUsage, QuotaView};
pub use limits::{apply_sample, clear_limits, notice_dead_probes};
pub use probe::{
    build_probes, parse_probe_json, should_poll, CommandProbe, FileProbe, JsonFileProbe, QuotaProbe, SessionLogProbe,
};

#[derive(Debug, thiserror::Error)]
pub enum QuotaError {
    #[error(transparent)]
    Store(#[from] kads_store::StoreError),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

pub type Result<T> = std::result::Result<T, QuotaError>;
