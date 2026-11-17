// SPDX-License-Identifier: GPL-2.0-or-later
//! Why: one row per lane from the dispatch plan (kads.why): its state, the gate that decided it,
//! the reason, when it clears, and the change that would unblock it.

use rune::{El, col, row};

use super::{card, dot, label};
use crate::data::{View, WhyRow, why_level};
use crate::theme::{T_BODY, T_NAME, T_SMALL, T_VALUE, Theme};

pub fn body(v: &View, t: &Theme) -> Vec<El> {
    let mut why = card(t, "Why", "dispatch explanations from the plan");
    if v.why.is_empty() {
        why = why.child(label("No dispatch explanations yet.", T_BODY, t.dim));
    }
    for w in &v.why {
        why = why.child(why_row(t, w));
    }
    vec![why]
}

fn why_row(t: &Theme, w: &WhyRow) -> El {
    let color = t.level(why_level(&w.state));
    let mut lines = col().grow(1.0).min_w(0.0).gap(3.0);
    let gate_line = match (w.gate.is_empty(), w.reason.is_empty()) {
        (true, true) => String::new(),
        (false, true) => format!("gate: {}", w.gate),
        (true, false) => w.reason.clone(),
        (false, false) => format!("gate {}: {}", w.gate, w.reason),
    };
    if !gate_line.is_empty() {
        lines = lines.child(label(gate_line, T_BODY, t.text).wrap());
    }
    if !w.clears.is_empty() {
        lines = lines.child(label(format!("clears: {}", w.clears), T_SMALL, t.dim).wrap());
    }
    if !w.change.is_empty() {
        lines = lines.child(label(format!("change: {}", w.change), T_SMALL, t.dim).wrap());
    }
    col().w_full().gap(6.0).padding(10.0).radius(10.0).fill(t.raised)
        .child(
            row().w_full().center_y().gap(10.0)
                .child(dot(color, 10.0))
                .child(label(w.lane.clone(), T_NAME, t.text).min_w(120.0))
                .child(label(w.state.clone(), T_VALUE, color)),
        )
        .child(lines)
}
