// SPDX-License-Identifier: GPL-2.0-or-later
//! Pipeline: the steps of the flow in order, each with its role, its engine, the lanes that serve it
//! and the units at it by state; then the roles with their agents and the lanes that serve them.

use rune::{El, col, row};

use super::{card, label};
use crate::data::{PipelineStep, PipelineView, RoleRow};
use crate::theme::{T_BODY, T_NAME, T_SMALL, T_VALUE, Theme};

pub fn body(p: &PipelineView, roles: &[RoleRow], t: &Theme) -> Vec<El> {
    let hint = if p.name.is_empty() {
        "no pipeline".to_string()
    } else if p.classic_default {
        format!("{} v{}, classic default", p.name, p.version)
    } else {
        format!("{} v{}", p.name, p.version)
    };
    let mut steps = card(t, "Pipeline", &hint);
    if p.steps.is_empty() {
        steps = steps.child(label("No steps in the pipeline.", T_BODY, t.dim));
    }
    for s in &p.steps {
        steps = steps.child(step_row(t, s));
    }

    let mut role_card = card(t, "Roles", &format!("{} roles", roles.len()));
    if roles.is_empty() {
        role_card = role_card.child(label("No roles configured.", T_BODY, t.dim));
    }
    for r in roles {
        role_card = role_card.child(role_row(t, r));
    }
    vec![steps, role_card]
}

fn step_row(t: &Theme, s: &PipelineStep) -> El {
    let engine = if s.engine.is_empty() { "-" } else { s.engine.as_str() };
    let lanes = if s.lanes.is_empty() {
        "no lane serves this step".to_string()
    } else {
        format!("lanes: {}", s.lanes.join(", "))
    };
    let counts = format!("waiting {}  running {}  held {}  done {}", s.waiting, s.running, s.held, s.done);
    let busy = if s.running > 0 { t.busy } else { t.text };
    col()
        .w_full()
        .gap(6.0)
        .padding(10.0)
        .radius(10.0)
        .fill(t.raised)
        .child(
            row()
                .w_full()
                .center_y()
                .gap(10.0)
                .child(label(s.name.clone(), T_NAME, t.text).min_w(120.0))
                .child(
                    label(format!("{} · {} · {}", s.role, s.kind, engine), T_SMALL, t.dim)
                        .grow(1.0)
                        .min_w(0.0)
                        .wrap(),
                ),
        )
        .child(label(counts, T_VALUE, busy))
        .child(label(lanes, T_SMALL, t.dim).wrap())
}

fn role_row(t: &Theme, r: &RoleRow) -> El {
    let agents = if r.agents.is_empty() { "none listed".to_string() } else { r.agents.join(", ") };
    let served = if r.served_by.is_empty() {
        "served by no lane".to_string()
    } else {
        format!("served by {}", r.served_by.join(", "))
    };
    col()
        .w_full()
        .gap(4.0)
        .padding(10.0)
        .radius(10.0)
        .fill(t.raised)
        .child(
            row()
                .w_full()
                .center_y()
                .gap(10.0)
                .child(label(r.name.clone(), T_NAME, t.text).min_w(120.0))
                .child(label(r.kind.clone(), T_SMALL, t.dim)),
        )
        .child(label(format!("agents: {agents}"), T_BODY, t.text).wrap())
        .child(label(served, T_SMALL, t.dim).wrap())
}
