// SPDX-License-Identifier: GPL-2.0-or-later
//! Read-only model benchmark, using the same calculation as `kads bench`.
//!
//! One card per unit kind; inside it one block per model, best acceptance first: the model
//! name with its acceptance and its difference from the difficulty-adjusted expectation, a bar
//! (acceptance, with a tick at the expected rate), then a wrapping grid of fixed-width cells so
//! the secondary figures line up like table columns and never run off a narrow window.

use kads_stages::Benchmark;
use kads_stages::benchmark::ModelRow;
use rune::{Color, El, col, el, row};

use super::{card, dot, label};
use crate::theme::{T_BODY, T_FIGURE, T_NAME, T_SMALL, T_STAT, Theme};

/// Fewer decided attempts than this: the row is marked low confidence and sorts last.
const MIN_SAMPLE: u32 = 5;
/// A difference from expected inside this many points (as a fraction) is shown as neutral.
const NEUTRAL: f64 = 0.02;
/// Width of one secondary-figure cell, so cells line up between models.
const CELL_W: f32 = 104.0;

const DASH: &str = "–";

fn pct(value: Option<f64>) -> String {
    value.map_or_else(|| DASH.into(), |v| format!("{:.1}%", v * 100.0))
}

fn num(value: Option<f64>, digits: usize) -> String {
    value.map_or_else(|| DASH.into(), |v| format!("{v:.digits$}"))
}

fn tokens(value: Option<f64>) -> String {
    value.map_or_else(
        || DASH.into(),
        |v| match v {
            v if v >= 1e6 => format!("{:.2}M", v / 1e6),
            v if v >= 1e3 => format!("{:.1}k", v / 1e3),
            v => format!("{v:.0}"),
        },
    )
}

fn rate(r: &ModelRow) -> Option<f64> {
    (r.decided > 0).then(|| r.accepted as f64 / r.decided as f64)
}

fn first_pass(r: &ModelRow) -> Option<f64> {
    (r.decided > 0).then(|| r.first_pass as f64 / r.decided as f64)
}

fn low_sample(r: &ModelRow) -> bool {
    r.decided < MIN_SAMPLE
}

/// The colour of a difference from expected: good, bad, or neutral when small or low-sample.
fn delta_color(t: &Theme, r: &ModelRow) -> Color {
    match r.diff_from_expected {
        Some(d) if !low_sample(r) && d >= NEUTRAL => t.ok,
        Some(d) if !low_sample(r) && d <= -NEUTRAL => t.bad,
        _ => t.dim,
    }
}

pub fn body(benchmark: Option<&Benchmark>, error: Option<&str>, t: &Theme) -> Vec<El> {
    let mut result = Vec::new();
    if let Some(e) = error {
        result.push(
            card(
                t,
                "Benchmark unavailable",
                if benchmark.is_some() {
                    "last successful data shown below"
                } else {
                    "no data available"
                },
            )
            .child(label(e.to_string(), T_BODY, t.bad).wrap()),
        );
    }
    let Some(b) = benchmark else {
        if error.is_none() {
            result.push(card(t, "Benchmarks", "all time").child(label("Loading…", T_BODY, t.dim)));
        }
        return result;
    };
    let mut info = card(t, "Model benchmarks", &format!("all time · {} decided attempts", b.fit.n)).child(
        label(
            format!(
                "Acceptance is accepted ÷ decided attempts; the white tick marks the rate expected for the model's task difficulty, \
                 and pp is the difference from it. Faded rows have fewer than {MIN_SAMPLE} decided attempts. Missing figures show –."
            ),
            T_SMALL,
            t.dim,
        )
        .wrap(),
    );
    if b.rows.is_empty() {
        info = info.child(label("No fix attempts yet.", T_BODY, t.dim));
    }
    result.push(info);

    for (kind, title) in [("bug", "Bug fixes"), ("feature", "Features")] {
        let mut rows: Vec<&ModelRow> = b.rows.iter().filter(|r| r.kind == kind).collect();
        if rows.is_empty() {
            continue;
        }
        rows.sort_by(|a, b| {
            low_sample(a)
                .cmp(&low_sample(b))
                .then(rate(b).unwrap_or(-1.0).total_cmp(&rate(a).unwrap_or(-1.0)))
                .then(b.decided.cmp(&a.decided))
                .then(a.model.cmp(&b.model))
        });
        let lo = scale_floor(&rows);
        let hint = format!("{} models · bar {:.0}–100 %", rows.len(), lo * 100.0);
        let mut group = card(t, title, &hint);
        for r in rows {
            group = group.child(model_block(t, r, lo));
        }
        result.push(group);
    }
    result
}

/// The bar's left edge: ten points under the lowest acceptance or expectation, floored to a
/// multiple of ten, so close rates still differ visibly. The card hint states the scale.
fn scale_floor(rows: &[&ModelRow]) -> f64 {
    let lowest = rows
        .iter()
        .flat_map(|r| [rate(r), r.expected_rate])
        .flatten()
        .fold(1.0_f64, f64::min);
    ((lowest * 10.0).floor() / 10.0 - 0.1).clamp(0.0, 0.9)
}

fn model_block(t: &Theme, r: &ModelRow, lo: f64) -> El {
    let low = low_sample(r);
    let accent = if low { t.dim } else { t.busy };
    let name_color = if low { t.dim } else { t.text };
    let dc = delta_color(t, r);

    let mut head = row()
        .w_full()
        .center_y()
        .gap(10.0)
        .child(dot(dc, 10.0))
        .child(label(r.model.clone(), T_NAME, name_color).wrap().grow(1.0).min_w(0.0));
    if low {
        head = head.child(
            row()
                .center_y()
                .h(22.0)
                .px(9.0)
                .radius(11.0)
                .border(1.0, t.warn)
                .child(label(format!("low sample · {} decided", r.decided), T_SMALL, t.warn)),
        );
    }
    let delta = r
        .diff_from_expected
        .map_or_else(|| DASH.into(), |d| format!("{:+.1} pp", d * 100.0));
    head = head
        .child(label(pct(rate(r)), T_FIGURE, name_color))
        .child(
            row()
                .center_y()
                .gap(6.0)
                .h(26.0)
                .px(10.0)
                .radius(13.0)
                .fill(t.card)
                .child(label(delta, T_STAT, dc))
                .child(label("vs expected", T_SMALL, t.dim)),
        );

    let mut cells = row().w_full().gap(8.0).flex_wrap();
    let mut stats: Vec<(String, &str)> = vec![
        (format!("{} / {}", r.accepted, r.decided), "accepted"),
        (pct(first_pass(r)), "first pass"),
        (pct(r.expected_rate), "expected"),
        (num(r.accepted_per_hour, 2), "accepted / hour"),
        (r.cost_per_accept.map_or_else(|| DASH.into(), |c| format!("${c:.2}")), "cost / accept"),
        (num(r.minutes_per_attempt, 1), "min / attempt"),
        (tokens(r.output_tokens_per_accept), "tokens / accept"),
        (r.attempts.to_string(), "attempts"),
        (
            r.mean_pct.map_or_else(|| DASH.into(), |p| format!("{p:.2}")),
            "difficulty",
        ),
    ];
    let coverage = r.token_coverage.min(r.cost_coverage);
    if coverage < 1.0 {
        stats.push((pct(Some(coverage)), "data coverage"));
    }
    for (value, name) in stats {
        let warn = name == "data coverage";
        cells = cells.child(
            col()
                .w(CELL_W)
                .gap(1.0)
                .child(label(value, T_STAT, if warn { t.warn } else { name_color }).truncate())
                .child(label(name, T_SMALL, t.dim).truncate()),
        );
    }

    let mut bar = rate_bar(t, rate(r), r.expected_rate, lo, accent);
    if low {
        bar = bar.opacity(0.55);
    }
    col()
        .w_full()
        .gap(10.0)
        .padding(14.0)
        .radius(12.0)
        .fill(t.raised)
        .child(head)
        .child(bar)
        .child(cells)
}

/// A 10 px track from `lo` to 100 %, filled to the acceptance, with a 2 px tick at the expected
/// rate (light on the empty track, a notch of the window colour inside the fill). Built from
/// weighted segments, so it needs no overlay and scales with the card.
fn rate_bar(t: &Theme, rate: Option<f64>, expected: Option<f64>, lo: f64, color: Color) -> El {
    let span = (1.0 - lo).max(1e-6);
    let at = |v: f64| (((v - lo) / span).clamp(0.0, 1.0) * 100.0) as f32;
    let seg = |w: f32, c: Option<Color>| {
        let s = el().grow(w.max(0.0)).h(10.0);
        match c {
            Some(c) => s.fill(c),
            None => s,
        }
    };
    let tick = |c: Color| el().w(2.0).h(10.0).fill(c);
    let a = rate.map_or(0.0, at);
    let mut track = row().w_full().h(10.0).radius(5.0).clip_rounded(5.0).fill(t.card);
    match expected.map(at) {
        None => {
            track = track.child(seg(a, Some(color))).child(seg(100.0 - a, None));
        }
        Some(e) if a <= e => {
            track = track
                .child(seg(a, Some(color)))
                .child(seg(e - a, None))
                .child(tick(t.text))
                .child(seg(100.0 - e, None));
        }
        Some(e) => {
            track = track
                .child(seg(e, Some(color)))
                .child(tick(t.bg))
                .child(seg(a - e, Some(color)))
                .child(seg(100.0 - a, None));
        }
    }
    track
}
