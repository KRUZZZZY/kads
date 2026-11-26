// SPDX-License-Identifier: GPL-2.0-or-later
//! Work: lane cards, the sessions running now, and the queue line.

use rune::{El, col, row};

use super::{card, dot, label};
use crate::data::{LaneCard, View};
use crate::theme::{T_BODY, T_NAME, T_SMALL, T_VALUE, Theme};

pub fn body(v: &View, t: &Theme) -> Vec<El> {
    let mut out = Vec::new();

    let mut sessions = card(t, "Sessions", &format!("{} running", v.sessions.len()));
    if v.sessions.is_empty() {
        sessions = sessions.child(label("Nothing running.", T_BODY, t.dim));
    }
    for s in &v.sessions {
        let line = format!("{} · {} · {} · {} · {} min", s.lane, s.who, s.item, s.detail, s.min);
        let line = if s.phase.is_empty() { line } else { format!("{} · {line}", s.phase) };
        let line = if s.account.is_empty() { line } else { format!("{line} · {}", s.account) };
        sessions = sessions.child(label(line, T_BODY, t.text).wrap());
    }
    if !v.queue_line.is_empty() {
        sessions = sessions.child(label(v.queue_line.clone(), T_SMALL, t.dim).wrap());
    }
    out.push(sessions);

    // Enabled lanes first, then the off ones, each group in the view model's order.
    let mut lanes = card(t, "Lanes", &format!("{} configured", v.lanes.len()));
    if v.lanes.is_empty() {
        lanes = lanes.child(label("No lanes configured.", T_BODY, t.dim));
    }
    for lane in v.lanes.iter().filter(|l| l.enabled).chain(v.lanes.iter().filter(|l| !l.enabled)) {
        lanes = lanes.child(lane_card(t, lane));
    }
    out.push(lanes);

    out
}

fn lane_card(t: &Theme, lane: &LaneCard) -> El {
    let (name_color, state_color) = if lane.enabled {
        (t.text, t.level(lane.level))
    } else {
        (t.dim, t.dim)
    };
    let state = if lane.enabled { lane.state.clone() } else { "off".to_string() };
    let mut card = col().w_full().gap(4.0).padding(10.0).radius(10.0).fill(t.raised)
        .child(
            row().w_full().center_y().gap(10.0)
                .child(dot(state_color, 10.0))
                .child(label(lane.name.clone(), T_NAME, name_color).min_w(120.0))
                .child(label(state, T_VALUE, state_color).wrap().grow(1.0).min_w(0.0)),
        );
    let mut facts = vec![lane.role.clone()];
    if !lane.model.is_empty() {
        facts.push(if lane.effort.is_empty() {
            lane.model.clone()
        } else {
            format!("{} ({})", lane.model, lane.effort)
        });
    }
    if !lane.pairing.is_empty() {
        facts.push(format!("pair {}", lane.pairing));
    }
    if !lane.account.is_empty() {
        facts.push(format!("account {}", lane.account));
    }
    if !lane.tiers.is_empty() {
        facts.push(format!("tiers {}", lane.tiers));
    }
    if lane.running > 0 {
        facts.push(format!("{} running", lane.running));
    }
    card = card.child(label(facts.join(" · "), T_SMALL, t.dim).wrap());
    if !lane.reason.is_empty() {
        card = card.child(label(lane.reason.clone(), T_SMALL, t.text).wrap());
    }
    card
}
