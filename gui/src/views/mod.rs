// SPDX-License-Identifier: GPL-2.0-or-later
//! The window frame (header, tab bar, scrolling body, footer) and the widgets every tab uses.
//! Each tab's body lives in its own module and draws from `data::View` only.

mod activity;
mod benchmarks;
mod log;
mod overview;
mod pipeline;
mod resources;
mod tasks;
mod why;
mod work;

use chrono::Local;
use rune::{Color, Cursor, Cx, El, ScrollSpec, TextStyle, col, el, row, text};

use crate::data::{EventRow, Level, View};
use crate::theme::{DARK, T_BODY, T_HEAD, T_LABEL, T_MONO, T_SECTION, T_SMALL, TARGET, Theme};
use crate::State;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tab {
    Overview,
    Work,
    Resources,
    Activity,
    Why,
    Log,
    Pipeline,
    Tasks,
    Benchmarks,
}

impl Tab {
    pub const ALL: [Tab; 9] = [
        Tab::Overview,
        Tab::Work,
        Tab::Resources,
        Tab::Activity,
        Tab::Why,
        Tab::Log,
        Tab::Pipeline,
        Tab::Tasks,
        Tab::Benchmarks,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Tab::Overview => "Overview",
            Tab::Work => "Work",
            Tab::Resources => "Resources",
            Tab::Activity => "Activity",
            Tab::Why => "Why",
            Tab::Log => "Log",
            Tab::Pipeline => "Pipeline",
            Tab::Tasks => "Tasks",
            Tab::Benchmarks => "Benchmarks",
        }
    }

    /// Zero-based position in `ALL`. Out-of-range indexes clamp to the last tab.
    pub fn from_index(i: usize) -> Tab {
        Tab::ALL[i.min(Tab::ALL.len() - 1)]
    }

    pub fn index(self) -> usize {
        Tab::ALL.iter().position(|t| *t == self).unwrap_or(0)
    }

    pub fn next(self) -> Tab {
        Tab::from_index((self.index() + 1) % Tab::ALL.len())
    }

    pub fn prev(self) -> Tab {
        Tab::from_index((self.index() + Tab::ALL.len() - 1) % Tab::ALL.len())
    }
}

// ---- widgets ---------------------------------------------------------------------------

pub fn label(s: impl Into<String>, style: TextStyle, c: Color) -> El {
    text(s).font(style).color(c)
}

/// A filled circle: the status dot.
pub fn dot(c: Color, size: f32) -> El {
    el().size(size, size).radius(size / 2.0).fill(c)
}

/// A card with an uppercase title and a right-hand hint. Callers add the rows with `.child`.
pub fn card(t: &Theme, title: &str, hint: &str) -> El {
    col()
        .w_full()
        .radius(20.0)
        .fill(t.card)
        .border(1.0, t.line)
        .padding(18.0)
        .gap(12.0)
        .child(
            row()
                .center_y()
                .gap(8.0)
                .child(label(title.to_uppercase(), T_SECTION, t.dim))
                .child(el().grow(1.0))
                .child(label(hint, T_SMALL, t.dim)),
        )
}

/// A bar: a track filled to `pct` (0-100) in `color`. The fill is at least 8 px when `pct` > 0.
pub fn bar(t: &Theme, pct: f64, color: Color) -> El {
    let p = pct.clamp(0.0, 100.0) as f32;
    let mut fill = el().grow(p).h(8.0).radius(4.0).fill(color);
    if p > 0.0 {
        fill = fill.min_w(8.0);
    }
    row()
        .w_full()
        .h(8.0)
        .radius(4.0)
        .clip_rounded(4.0)
        .fill(t.raised)
        .child(fill)
        .child(el().grow(100.0 - p).h(8.0))
}

/// One event line: time, kind, message. Noise lines are dimmed.
pub fn event_row(t: &Theme, e: &EventRow) -> El {
    let msg_color = if e.noise { t.dim } else { t.text };
    row()
        .w_full()
        .gap(12.0)
        .child(label(e.t.clone(), T_MONO, t.dim).min_w(60.0))
        .child(label(e.kind.clone(), T_SMALL, t.dim).min_w(110.0))
        .child(label(e.msg.clone(), T_BODY, msg_color).wrap().grow(1.0).min_w(0.0))
}

// ---- frame -----------------------------------------------------------------------------

pub fn view(s: &State, cx: &mut Cx<State>) -> El {
    let t: Theme = *DARK;
    cx.focus_ring(2.0, 1.0, t.busy);
    let body = match &s.view {
        None => no_data(s.error.as_deref(), &t),
        Some(v) => tab_body(s, v, &t),
    };
    let mut scroll = col().key("body").grow(1.0).min_h(0.0).w_full().gap(14.0).scroll(ScrollSpec { stick_bottom: false });
    for e in body {
        scroll = scroll.child(e);
    }
    col()
        .w_full()
        .h_full()
        .fill(t.bg)
        .padding(24.0)
        .gap(14.0)
        .child(header(s, &t))
        .child(tab_bar(s, &t))
        .child(scroll)
        .child(footer(s, &t))
}

/// The body before the first good build. A failure is shown in full here, not only in the footer:
/// an empty window with one red line at the bottom read as "the whole UI was deleted".
fn no_data(error: Option<&str>, t: &Theme) -> Vec<El> {
    let Some(e) = error else {
        return vec![label("loading…", T_BODY, t.dim)];
    };
    vec![
        card(t, "Cannot read KADS", "retrying every few seconds")
            .child(label(e.to_string(), T_BODY, t.bad).wrap())
            .child(
                label(
                    "The window keeps trying and fills in as soon as a read succeeds. `kads status` in a terminal \
                     reads the same store.",
                    T_SMALL,
                    t.dim,
                )
                .wrap(),
            ),
    ]
}

fn tab_body(s: &State, v: &View, t: &Theme) -> Vec<El> {
    match s.tab {
        Tab::Overview => overview::body(v, t),
        Tab::Work => work::body(v, t),
        Tab::Resources => resources::body(v, t),
        Tab::Activity => activity::body(v, t),
        Tab::Why => why::body(v, t),
        Tab::Log => log::body(&s.log, t),
        Tab::Pipeline => pipeline::body(&v.pipeline, &v.roles, t),
        Tab::Tasks => tasks::body(&v.runs, s.selected, s.card.as_ref(), t),
        Tab::Benchmarks => benchmarks::body(s.benchmark.as_ref(), s.benchmark_error.as_deref(), t),
    }
}

fn header(s: &State, t: &Theme) -> El {
    let (text_line, sub, level) = match &s.view {
        Some(v) => (v.headline.text.clone(), v.headline.sub.clone(), v.headline.level),
        None if s.error.is_some() => ("No status yet".to_string(), "the last read failed; retrying".to_string(), Level::Bad),
        None => ("loading…".to_string(), "reading the store".to_string(), Level::Off),
    };
    let updated = s.view.as_ref().map(|v| v.updated.clone()).unwrap_or_default();
    row()
        .w_full()
        .center_y()
        .gap(14.0)
        .child(dot(t.level(level), 16.0))
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .child(label(text_line, T_HEAD, t.text).truncate())
                .child(label(sub, T_BODY, t.dim).truncate()),
        )
        .child(label(format!("Updated {updated}"), T_SMALL, t.dim))
}

fn tab_bar(s: &State, t: &Theme) -> El {
    let mut bar = row().w_full().gap(4.0).border_sides([0.0, 0.0, 1.0, 0.0], t.line);
    for (i, tab) in Tab::ALL.into_iter().enumerate() {
        let on = s.tab == tab;
        let item = row()
            .key(format!("tab-{}", i + 1))
            .center_y()
            .h(TARGET + 6.0)
            .px(8.0)
            .role("tab")
            .checked(on)
            .cursor(Cursor::Pointer)
            .hover(t.hover)
            .border_sides([0.0, 0.0, 2.0, 0.0], if on { t.busy } else { Color::TRANSPARENT })
            .on_press(move |s: &mut State| s.set_tab(tab))
            .child(label(tab.label(), T_LABEL, if on { t.text } else { t.dim }));
        bar = bar.child(item);
    }
    bar
}

fn footer(s: &State, t: &Theme) -> El {
    let mut line = row().w_full().gap(14.0).center_y();
    let built = match s.built_at {
        Some(at) => format!("built {} ({} ms)", at.with_timezone(&Local).format("%H:%M:%S"), s.build_ms),
        None => "not built yet".to_string(),
    };
    line = line.child(label(built, T_SMALL, t.dim));
    if s.is_stale() {
        line = line.child(label("stale", T_SMALL, t.warn));
    }
    if let Some(e) = &s.error {
        // One line only: the full text is in the body while there is no data.
        let first = e.lines().next().unwrap_or_default();
        line = line.child(label(format!("error: {first}"), T_SMALL, t.bad).truncate().grow(1.0).min_w(0.0));
    } else {
        line = line.child(el().grow(1.0));
    }
    let keys = match (s.tab, &s.card) {
        (Tab::Tasks, Some(_)) => "Esc: close card · 1-9 or Tab: tabs · r: refresh · q: close",
        (Tab::Tasks, None) => "Up/Down: select · Enter: card · 1-9 or Tab: tabs · r: refresh · q: close",
        _ => "1-9 or Tab: tabs · r: refresh · q: close",
    };
    line.child(label(keys, T_SMALL, t.dim))
}
