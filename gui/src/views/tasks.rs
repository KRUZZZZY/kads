// SPDX-License-Identifier: GPL-2.0-or-later
//! Tasks: the newest runs, one row each (click or Up/Down to select, Enter for the card). With a card
//! open, the card replaces the list: the unit's text dossier, built by the worker through the shared
//! `kads_job::task_card` (Esc closes it).

use rune::{Color, Cursor, El, col, row};

use super::{card, label};
use crate::State;
use crate::data::{CardPane, Level, RunRow};
use crate::theme::{T_BODY, T_MONO, T_NAME, T_SMALL, T_VALUE, Theme};

pub fn body(runs: &[RunRow], selected: usize, open: Option<&CardPane>, t: &Theme) -> Vec<El> {
    if let Some(pane) = open {
        return vec![card_view(t, pane)];
    }
    let mut list = card(t, "Tasks", &format!("{} runs, newest first", runs.len()));
    if runs.is_empty() {
        list = list.child(label("No runs yet.", T_BODY, t.dim));
    }
    let on = selected.min(runs.len().saturating_sub(1));
    for (i, r) in runs.iter().enumerate() {
        list = list.child(run_row(t, i, r, i == on));
    }
    vec![list]
}

fn run_row(t: &Theme, index: usize, r: &RunRow, selected: bool) -> El {
    let duration = match r.duration_s {
        Some(secs) => format!("{secs} s"),
        None => "running".to_string(),
    };
    let cost = r.cost_usd.map_or("-".to_string(), |c| format!("${c:.2}"));
    let outcome = if r.outcome.is_empty() { "-".to_string() } else { r.outcome.clone() };
    let fill = if selected { t.raised } else { Color::TRANSPARENT };
    row()
        .key(format!("run-{}", index + 1))
        .w_full()
        .center_y()
        .gap(10.0)
        .padding(8.0)
        .radius(8.0)
        .fill(fill)
        .hover(t.hover)
        .cursor(Cursor::Pointer)
        .role("row")
        .checked(selected)
        .on_press(move |s: &mut State| s.selected = index)
        .child(label(format!("#{}", r.run_id), T_MONO, t.dim).min_w(56.0))
        .child(label(r.unit.clone(), T_NAME, t.text).min_w(110.0))
        // The one flexible column: it wraps, so a long agent name never pushes the cost off a
        // narrow window (the 880 px minimum cut it by up to 11 px, 2026-11-26).
        .child(label(format!("{} · {}", r.step, r.agent), T_BODY, t.text).wrap().grow(1.0).min_w(0.0))
        .child(label(r.state.clone(), T_VALUE, t.level(state_level(&r.state))).min_w(80.0))
        .child(label(outcome, T_SMALL, t.dim).min_w(80.0))
        .child(label(duration, T_SMALL, t.dim).min_w(80.0))
        .child(label(cost, T_SMALL, t.dim))
}

fn state_level(state: &str) -> Level {
    match state {
        "running" => Level::Busy,
        "done" => Level::Ok,
        "failed" | "cancelled" => Level::Bad,
        _ => Level::Off,
    }
}

fn card_view(t: &Theme, pane: &CardPane) -> El {
    let mut text = card(t, &format!("Task card: {}", pane.unit), "Esc: close");
    for line in pane.text.lines() {
        let shown = if line.is_empty() { " ".to_string() } else { line.to_string() };
        text = text.child(label(shown, T_MONO, t.text).wrap());
    }
    col().w_full().child(text)
}
