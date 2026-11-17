// SPDX-License-Identifier: GPL-2.0-or-later
//! Overview: needs attention, health chips, number tiles, and the bug and feature progress.

use rune::{El, col, el, row};

use super::{bar, card, dot, label};
use crate::data::{Tracker, View};
use crate::theme::{T_BODY, T_NUMBER, T_SMALL, T_VALUE, Theme};

pub fn body(v: &View, t: &Theme) -> Vec<El> {
    let mut out = Vec::new();

    let mut attention = card(t, "Needs attention", &format!("{} items", v.attention.len()));
    if v.attention.is_empty() {
        attention = attention.child(label("Nothing needs you right now.", T_BODY, t.dim));
    }
    for item in &v.attention {
        attention = attention.child(
            row().w_full().center_y().gap(8.0)
                .child(dot(t.level(item.level), 8.0))
                .child(label(item.text.clone(), T_BODY, t.text).wrap().grow(1.0).min_w(0.0)),
        );
    }
    out.push(attention);

    let mut chips = row().w_full().gap(10.0);
    for c in &v.health {
        chips = chips.child(
            row().center_y().gap(7.0).h(32.0).px(12.0).radius(16.0).border(1.0, t.line)
                .child(dot(t.level(c.level), 9.0))
                .child(label(c.label.clone(), T_SMALL, t.dim))
                .child(label(c.value.clone(), T_VALUE, t.text)),
        );
    }
    out.push(chips);

    if !v.numbers.is_empty() {
        let mut tiles = row().w_full().gap(10.0);
        for n in &v.numbers {
            tiles = tiles.child(
                col().grow(1.0).min_w(0.0).radius(14.0).fill(t.card).border(1.0, t.line).padding(14.0).gap(4.0)
                    .child(label(n.value.clone(), T_NUMBER, t.text))
                    .child(label(n.label.clone(), T_VALUE, t.text))
                    .child(label(n.sub.clone(), T_SMALL, t.dim)),
            );
        }
        out.push(tiles);
    }

    let mut progress = card(t, "Progress", "all-time verdicts");
    progress = progress.child(tracker_row(t, "Bugs", &v.bugs)).child(tracker_row(t, "Features", &v.features));
    out.push(progress);

    out
}

fn tracker_row(t: &Theme, name: &str, tr: &Tracker) -> El {
    let mut detail = format!("{} done · {} left · {:.1} %", tr.done, tr.left, tr.pct);
    if !tr.done_word.is_empty() {
        detail = format!("{} {}", detail, tr.done_word);
    }
    if !tr.extra.is_empty() {
        detail = format!("{detail} · {}", tr.extra);
    }
    col().w_full().gap(6.0)
        .child(row().w_full().center_y().gap(10.0)
            .child(label(name.to_string(), T_VALUE, t.text).min_w(80.0))
            .child(el().grow(1.0).min_w(0.0).child(bar(t, tr.pct, t.busy)))
        )
        .child(label(detail, T_SMALL, t.dim))
}
