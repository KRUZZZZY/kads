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

    out.push(working_now(v, t));

    // Chips wrap onto a second line rather than running off the window; a long value is cut
    // with "…" inside its pill.
    let mut chips = row().w_full().gap(10.0).flex_wrap();
    for c in &v.health {
        chips = chips.child(
            row().center_y().gap(7.0).h(32.0).px(12.0).radius(16.0).border(1.0, t.line)
                .max_w(460.0).min_w(0.0).shrink()
                .child(dot(t.level(c.level), 9.0))
                .child(label(c.label.clone(), T_SMALL, t.dim))
                .child(label(c.value.clone(), T_VALUE, t.text).truncate().min_w(0.0).shrink()),
        );
    }
    out.push(chips);

    if !v.numbers.is_empty() {
        let mut tiles = row().w_full().gap(10.0);
        for n in &v.numbers {
            tiles = tiles.child(
                col().grow(1.0).min_w(0.0).radius(14.0).fill(t.card).border(1.0, t.line).padding(14.0).gap(4.0)
                    .child(label(n.value.clone(), T_NUMBER, t.text).truncate())
                    .child(label(n.label.clone(), T_VALUE, t.text).wrap())
                    .child(label(n.sub.clone(), T_SMALL, t.dim).wrap()),
            );
        }
        out.push(tiles);
    }

    let mut progress = card(t, "Progress", "all-time verdicts");
    progress = progress.child(tracker_row(t, "Bugs", &v.bugs)).child(tracker_row(t, "Features", &v.features));
    out.push(progress);

    out
}

/// The agents working right now: one line each, lane and model first, then the unit and how long.
fn working_now(v: &View, t: &Theme) -> El {
    let mut c = card(t, "Working now", &format!("{} running", v.sessions.len()));
    if v.sessions.is_empty() {
        return c.child(label("No agent is working right now.", T_BODY, t.dim));
    }
    for s in &v.sessions {
        let mut head = s.lane.clone();
        if !s.who.is_empty() {
            head = format!("{head} · {}", s.who);
        }
        let mut tail = vec![s.item.clone()];
        if !s.detail.is_empty() {
            tail.push(s.detail.clone());
        }
        if !s.phase.is_empty() {
            tail.push(s.phase.clone());
        }
        tail.push(format!("{} min", s.min));
        if !s.account.is_empty() {
            tail.push(s.account.clone());
        }
        c = c.child(
            row().w_full().center_y().gap(10.0)
                .child(dot(t.busy, 8.0))
                .child(label(head, T_VALUE, t.text).wrap().min_w(0.0).shrink())
                .child(label(tail.join(" · "), T_SMALL, t.dim).wrap().grow(1.0).min_w(0.0)),
        );
    }
    c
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
