// SPDX-License-Identifier: GPL-2.0-or-later
//! Resources: plan quotas per account and window (bars), and this machine's RAM and disk.

use rune::{El, col, row};

use super::{bar, card, dot, label};
use crate::data::{QuotaBar, View};
use crate::theme::{T_BODY, T_LABEL, T_SMALL, T_VALUE, Theme};

pub fn body(v: &View, t: &Theme) -> Vec<El> {
    let mut out = Vec::new();

    let mut quotas = card(t, "Plan quotas", "amber from 75 %, red from 90 %");
    if v.quotas.is_empty() {
        quotas = quotas.child(label("No quota windows configured.", T_BODY, t.dim));
    }
    for q in &v.quotas {
        quotas = quotas.child(quota(t, q));
    }
    out.push(quotas);

    let mut machine = card(t, "This machine", "free now");
    if v.machine.is_empty() {
        machine = machine.child(label("No machine readings yet.", T_BODY, t.dim));
    }
    for m in &v.machine {
        machine = machine.child(
            row().w_full().center_y().gap(10.0)
                .child(dot(t.level(m.level), 9.0))
                .child(label(m.label.clone(), T_LABEL, t.dim).min_w(140.0))
                .child(label(m.note.clone(), T_BODY, t.text).wrap().grow(1.0).min_w(0.0)),
        );
    }
    out.push(machine);

    out
}

fn quota(t: &Theme, q: &QuotaBar) -> El {
    let color = t.level(q.level);
    match q.pct {
        Some(pct) => col().w_full().gap(6.0)
            .child(
                row().w_full().center_y().gap(10.0)
                    .child(label(q.label.clone(), T_VALUE, t.text).min_w(0.0).grow(1.0))
                    .child(label(format!("{pct:.1} %"), T_VALUE, color)),
            )
            .child(bar(t, pct, color))
            .child(label(q.note.clone(), T_SMALL, t.dim).wrap()),
        None => row().w_full().center_y().gap(10.0)
            .child(label(q.label.clone(), T_VALUE, t.text).min_w(0.0).grow(1.0))
            .child(label(q.note.clone(), T_SMALL, t.dim).wrap()),
    }
}
