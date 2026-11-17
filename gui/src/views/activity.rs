// SPDX-License-Identifier: GPL-2.0-or-later
//! Activity: the most recent events, newest first (the view model's 14).

use rune::El;

use super::{card, event_row, label};
use crate::data::View;
use crate::theme::{T_BODY, Theme};

pub fn body(v: &View, t: &Theme) -> Vec<El> {
    let noise = v.events.iter().filter(|e| e.noise).count();
    let hint = format!("{} shown · {} autoscale", v.events.len(), noise);
    let mut recent = card(t, "Recent events", &hint);
    if v.events.is_empty() {
        recent = recent.child(label("No events yet.", T_BODY, t.dim));
    }
    for e in &v.events {
        recent = recent.child(event_row(t, e));
    }
    vec![recent]
}
