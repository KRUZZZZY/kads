// SPDX-License-Identifier: GPL-2.0-or-later
//! Log: the last 200 events from the store, newest first, as a scroll list.

use rune::El;

use super::{card, event_row, label};
use crate::data::EventRow;
use crate::theme::{T_BODY, Theme};

pub fn body(log: &[EventRow], t: &Theme) -> Vec<El> {
    let mut rows = card(t, "Log", &format!("last {} events, newest first", log.len()));
    if log.is_empty() {
        rows = rows.child(label("No events in the store yet.", T_BODY, t.dim));
    }
    for e in log.iter().rev() {
        rows = rows.child(event_row(t, e));
    }
    vec![rows]
}
