//! Status snapshot, TUI and web view.
//!
//! * `snapshot::snapshot` reads a kads home without writing and returns the view model with a
//!   change probe (the largest event id) for the GUI.
//! * `viewmodel::build` turns the store, the world and a dispatch plan into the status view model
//!   (the old Zene Status JSON shape, plus a `kads` object).
//! * `panel::panel` turns the view model into the compact panel-widget read-out (`kads status --panel`).
//! * `text::render_text` prints that view model as four text sections.
//! * `tui::run_tui` shows it in a terminal with seven tabs; `tui::draw` and `tui::draw_screen` are the
//!   pure drawing steps.

pub mod agents;
pub mod health;
pub mod heartbeat;
pub mod machine;
pub mod panel;
pub mod snapshot;
pub mod text;
pub mod tui;
pub mod viewmodel;

pub use heartbeat::{heartbeat, Heartbeat};
pub use snapshot::{live_resources, snapshot, Snapshot};
pub use text::render_text;
pub use tui::{draw, draw_screen, run_tui, CardView, Screen, Tab};
pub use viewmodel::{build, pct_level};
