//! Terminal view of the status view model: seven tabs, Overview, Work, Resources, Activity, Why,
//! Pipeline and Tasks.
//!
//! `draw` and `draw_screen` are pure (view model in, frame out) so they can be tested on a
//! `TestBackend`. `run_tui` owns the terminal: raw mode and the alternate screen, a key loop, and a
//! reload on each refresh interval or `r`. The loader is cheap by contract (one store read and one
//! evaluation), and a failed load keeps the last good view and shows the error on the footer line.
//! On the Tasks tab, Enter opens the selected unit's task card (text form), built by the card
//! loader that `run_tui` is given; Esc closes it.

use std::io;
use std::time::{Duration, Instant};

use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Gauge, List, ListItem, ListState, Paragraph, Tabs, Wrap};
use ratatui::{Frame, Terminal};
use kads_core::timeutil::fmt_duration;
use serde_json::Value;

/// Palette of the old Zene Status window (spec/areas/09 section b).
pub const BG: Color = Color::Rgb(0x0c, 0x15, 0x1a);
pub const CARD: Color = Color::Rgb(0x13, 0x1f, 0x26);
pub const RAISED: Color = Color::Rgb(0x1a, 0x29, 0x31);
pub const LINE: Color = Color::Rgb(0x22, 0x34, 0x3d);
pub const TEXT: Color = Color::Rgb(0xe3, 0xea, 0xe8);
pub const DIM: Color = Color::Rgb(0x8a, 0x9a, 0xa0);
pub const FAINT: Color = Color::Rgb(0x5d, 0x6e, 0x75);
pub const OK: Color = Color::Rgb(0x7f, 0xb7, 0xa6);
pub const BUSY: Color = Color::Rgb(0xb4, 0xe0, 0x5c);
pub const WARN: Color = Color::Rgb(0xe6, 0xb4, 0x50);
pub const BAD: Color = Color::Rgb(0xef, 0x6b, 0x73);
pub const INFO: Color = Color::Rgb(0x7a, 0xa7, 0xd6);

/// One tab of the terminal view.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Tab {
    #[default]
    Overview,
    Work,
    Resources,
    Activity,
    Why,
    Pipeline,
    Tasks,
}

impl Tab {
    pub const ALL: [Tab; 7] =
        [Tab::Overview, Tab::Work, Tab::Resources, Tab::Activity, Tab::Why, Tab::Pipeline, Tab::Tasks];

    pub fn title(self) -> &'static str {
        match self {
            Tab::Overview => "Overview",
            Tab::Work => "Work",
            Tab::Resources => "Resources",
            Tab::Activity => "Activity",
            Tab::Why => "Why",
            Tab::Pipeline => "Pipeline",
            Tab::Tasks => "Tasks",
        }
    }

    fn index(self) -> usize {
        Tab::ALL.iter().position(|t| *t == self).unwrap_or(0)
    }

    fn next(self) -> Tab {
        Tab::ALL[(self.index() + 1) % Tab::ALL.len()]
    }

    fn prev(self) -> Tab {
        Tab::ALL[(self.index() + Tab::ALL.len() - 1) % Tab::ALL.len()]
    }
}

/// Colour of a level word. `off` and anything unknown render faint.
pub fn level_color(level: &str) -> Color {
    match level {
        "ok" => OK,
        "busy" => BUSY,
        "warn" => WARN,
        "bad" => BAD,
        "info" => INFO,
        _ => FAINT,
    }
}

/// The task card the Tasks tab shows in place of its list.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CardView {
    pub unit: String,
    /// The card text, or the reason it could not be built.
    pub text: String,
    /// The first visible line.
    pub scroll: u16,
}

/// What the screen shows: the tab, the Tasks selection (an index into `kads.recent_runs`), an open
/// task card, and an error for the footer. `draw_screen` draws it; it is plain data.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Screen {
    pub tab: Tab,
    pub selected: usize,
    pub card: Option<CardView>,
    pub error: Option<String>,
}

/// Draw the whole screen for one tab. Pure: no I/O, no state kept.
pub fn draw(frame: &mut Frame, vm: &Value, tab: Tab) {
    draw_screen(frame, vm, &Screen { tab, ..Screen::default() });
}

/// `draw`, plus an error line on the footer when the last reload failed.
pub fn draw_with(frame: &mut Frame, vm: &Value, tab: Tab, error: Option<&str>) {
    draw_screen(frame, vm, &Screen { tab, error: error.map(str::to_string), ..Screen::default() });
}

/// Draw the whole screen. Pure: no I/O, no state kept.
pub fn draw_screen(frame: &mut Frame, vm: &Value, screen: &Screen) {
    let tab = screen.tab;
    let area = frame.area();
    frame.render_widget(Block::default().style(Style::default().bg(BG).fg(TEXT)), area);
    let [head, tabs_area, body, footer] = Layout::vertical([
        Constraint::Length(3),
        Constraint::Length(1),
        Constraint::Min(0),
        Constraint::Length(1),
    ])
    .areas(area);

    frame.render_widget(header(vm), head);

    let labels: Vec<String> = Tab::ALL
        .iter()
        .enumerate()
        .map(|(i, t)| format!("{} {}", i + 1, t.title()))
        .collect();
    let tabs = Tabs::new(labels)
        .select(tab.index())
        .style(Style::default().fg(DIM))
        .highlight_style(Style::default().fg(TEXT).add_modifier(Modifier::BOLD))
        .divider("  ");
    frame.render_widget(tabs, tabs_area);

    match tab {
        Tab::Overview => frame.render_widget(overview(vm), body),
        Tab::Work => frame.render_widget(work(vm), body),
        Tab::Resources => resources(frame, vm, body),
        Tab::Activity => frame.render_widget(activity(vm), body),
        Tab::Why => frame.render_widget(why(vm), body),
        Tab::Pipeline => frame.render_widget(pipeline(vm), body),
        Tab::Tasks => tasks(frame, vm, screen, body),
    }

    let (line, color) = match &screen.error {
        Some(e) => (format!("load failed: {e}"), BAD),
        None => {
            let keys = match (tab, &screen.card) {
                (Tab::Tasks, Some(_)) => "  Up/Down scroll  Esc back",
                (Tab::Tasks, None) => "  Up/Down select  Enter card",
                _ => "",
            };
            (
                format!(
                    "q quit  Tab/Left/Right switch  1-7 tab  r refresh{keys}    updated {}",
                    text_of(vm, "at")
                ),
                FAINT,
            )
        }
    };
    frame.render_widget(Paragraph::new(Span::styled(line, Style::default().fg(color))), footer);
}

fn header(vm: &Value) -> Paragraph<'static> {
    let head = vm.get("headline").unwrap_or(&Value::Null);
    let level = text_of(head, "level");
    let title = Line::from(vec![
        Span::styled(
            format!("● {}", text_of(head, "text")),
            Style::default().fg(level_color(level)).add_modifier(Modifier::BOLD),
        ),
        Span::styled(format!("   {}", text_of(head, "sub")), Style::default().fg(DIM)),
    ]);
    let chips: Vec<Span<'static>> = arr(vm, "health")
        .iter()
        .flat_map(|c| {
            [
                Span::styled(format!("● {} ", text_of(c, "label")), Style::default().fg(DIM)),
                Span::styled(
                    format!("{}   ", dash(text_of(c, "value"))),
                    Style::default().fg(level_color(text_of(c, "level"))),
                ),
            ]
        })
        .collect();
    let mut rows = vec![title, Line::from(chips)];
    // The health verdict (stream/observe): GREEN, DRAINING (amber) or RED with the first bad check.
    if let Some(h) = vm.get("kads").and_then(|k| k.get("health")).filter(|h| h.is_object()) {
        let level = if h.get("green").and_then(Value::as_bool) == Some(true) {
            "ok"
        } else if h.get("state").and_then(Value::as_str) == Some("draining") {
            "warn"
        } else {
            "bad"
        };
        rows.push(Line::from(vec![Span::styled(
            format!("health: {}", text_of(h, "line")),
            Style::default().fg(level_color(level)),
        )]));
    }
    Paragraph::new(rows)
}

fn overview(vm: &Value) -> Paragraph<'static> {
    let mut lines: Vec<Line<'static>> = vec![section_title("Needs attention")];
    let attention = arr(vm, "attention");
    if attention.is_empty() {
        lines.push(dim_line("Nothing needs you right now."));
    }
    for a in attention {
        lines.push(Line::from(vec![dot(text_of(a, "level")), text(text_of(a, "text"))]));
    }
    lines.push(Line::raw(""));
    lines.push(section_title("Numbers"));
    for tile in arr(vm, "numbers") {
        lines.push(Line::from(vec![
            text(format!("{}: ", text_of(tile, "label"))),
            Span::styled(number(tile, "value"), Style::default().fg(TEXT).add_modifier(Modifier::BOLD)),
            dim(format!("   {}", text_of(tile, "sub"))),
        ]));
    }
    lines.push(Line::raw(""));
    lines.push(section_title("Progress"));
    let progress = vm.get("progress").unwrap_or(&Value::Null);
    for (key, label) in [("bugs", "Bugs"), ("features", "Features")] {
        let p = progress.get(key).unwrap_or(&Value::Null);
        let pct = p.get("pct").and_then(Value::as_f64).unwrap_or(0.0);
        lines.push(Line::from(vec![
            text(format!("{label}: ")),
            Span::styled(format!("{} done", number(p, "done")), Style::default().fg(BUSY)),
            dim(format!(", {} left, {pct:.1}%", number(p, "left"))),
        ]));
    }
    lines.push(Line::raw(""));
    lines.push(dim_line(format!("queue: {}", text_of(vm, "queue_line"))));
    panel("Overview", lines)
}

fn work(vm: &Value) -> Paragraph<'static> {
    let mut lines: Vec<Line<'static>> = vec![section_title("Lanes")];
    for l in arr(vm, "lanes") {
        let engine = match text_of(l, "pairing") {
            "" => format!("{} {}", text_of(l, "model"), text_of(l, "effort")),
            pairing => format!("pair {pairing}"),
        };
        lines.push(Line::from(vec![
            dot(text_of(l, "level")),
            Span::styled(format!("{:<16}", text_of(l, "name")), Style::default().fg(TEXT).add_modifier(Modifier::BOLD)),
            Span::styled(
                format!("{:<34}", text_of(l, "state")),
                Style::default().fg(level_color(text_of(l, "level"))),
            ),
            dim(format!("{:<26}", engine.trim())),
            dim(dash(text_of(l, "account")).to_string()),
        ]));
    }
    lines.push(Line::raw(""));
    let sessions = arr(vm, "sessions");
    lines.push(section_title(&format!("Running sessions ({})", sessions.len())));
    if sessions.is_empty() {
        lines.push(dim_line("(none)"));
    }
    for se in sessions {
        // `phase` (stream/observe): dispatched, preparing, running or reviewing.
        let phase = text_of(se, "phase");
        let tokens = match (se.get("input_tokens").and_then(Value::as_u64), se.get("output_tokens").and_then(Value::as_u64)) {
            (Some(i), Some(o)) => format!("  {}/{} tok", crate::agents::short_tokens(i), crate::agents::short_tokens(o)),
            _ => String::new(),
        };
        lines.push(Line::from(vec![
            text(format!("{:<10} {:<14} {:<22} ", dash(phase), text_of(se, "lane"), text_of(se, "item"))),
            dim(format!(
                "{:<20} {:<10} {:<12} {} min{tokens}",
                text_of(se, "detail"),
                dash(text_of(se, "harness")),
                dash(text_of(se, "account")),
                number(se, "min")
            )),
        ]));
    }
    lines.push(Line::raw(""));
    lines.push(section_title("Accounts"));
    for a in arr(vm, "accounts") {
        lines.push(Line::from(vec![
            dot(text_of(a, "level")),
            text(format!("{:<12} ", text_of(a, "name"))),
            dim(format!("{}  lanes: {}", text_of(a, "status"), text_of(a, "lanes"))),
        ]));
    }
    for row in arr(vm, "schedule") {
        lines.push(Line::from(vec![
            dot(text_of(row, "level")),
            dim(format!("{}: {}", text_of(row, "model"), text_of(row, "text"))),
        ]));
    }
    lines.push(Line::raw(""));
    let tiers = text_of(vm, "tiers");
    if !tiers.is_empty() {
        lines.push(dim_line(tiers.to_string()));
    }
    let ladder: Vec<String> = arr(vm, "ladder")
        .iter()
        .map(|t| format!("{} {}", text_of(t, "label"), number(t, "value")))
        .collect();
    if !ladder.is_empty() {
        lines.push(text_line(format!("ladder: {}", ladder.join(", "))));
    }
    panel("Work", lines)
}

fn resources(frame: &mut Frame, vm: &Value, area: Rect) {
    let quotas = arr(vm, "quotas");
    let quota_height = u16::try_from(quotas.len()).unwrap_or(u16::MAX / 2).saturating_add(2);
    let [quota_area, machine_area] =
        Layout::vertical([Constraint::Length(quota_height.max(3)), Constraint::Min(0)]).areas(area);

    let block = card("Plan quotas");
    let inner = block.inner(quota_area);
    frame.render_widget(block, quota_area);
    if quotas.is_empty() {
        frame.render_widget(Paragraph::new(dim_line("(no quotas configured)")), inner);
    } else {
        let rows = Layout::vertical(vec![Constraint::Length(1); quotas.len()]).split(inner);
        for (q, row) in quotas.iter().zip(rows.iter()) {
            match q.get("pct").and_then(Value::as_f64) {
                Some(pct) => {
                    let color = level_color(text_of(q, "level"));
                    let note = text_of(q, "note");
                    let gauge = Gauge::default()
                        .gauge_style(Style::default().fg(color).bg(RAISED))
                        .ratio((pct / 100.0).clamp(0.0, 1.0))
                        .label(format!("{}  {pct:.1}%  {note}", text_of(q, "name")));
                    frame.render_widget(gauge, *row);
                }
                None => {
                    frame.render_widget(
                        Paragraph::new(dim_line(format!("{}  no sample", text_of(q, "name")))),
                        *row,
                    );
                }
            }
        }
    }

    let mut lines: Vec<Line<'static>> = Vec::new();
    for m in arr(vm, "machine") {
        lines.push(Line::from(vec![
            dot(text_of(m, "level")),
            text(format!("{}: ", text_of(m, "name"))),
            dim(text_of(m, "note").to_string()),
        ]));
    }
    if let Some(m) = vm.get("kads").and_then(|k| k.get("machine")).filter(|m| m.is_object()) {
        for l in crate::machine::render_machine(m).lines() {
            lines.push(dim_line(l.trim_start().to_string()));
        }
    }
    let top = text_of(vm, "top");
    if !top.is_empty() {
        lines.push(dim_line(format!("busiest other programs (cores): {top}")));
    }
    frame.render_widget(panel("This machine", lines), machine_area);
}

fn activity(vm: &Value) -> Paragraph<'static> {
    let mut lines: Vec<Line<'static>> = vec![section_title("Last 24 hours")];
    for kv in arr(vm, "v24") {
        lines.push(text_line(format!("{}: {}", text_of(kv, "label"), number(kv, "value"))));
    }
    lines.push(Line::raw(""));
    let events = arr(vm, "events");
    lines.push(section_title("Recent events"));
    for e in events.iter().filter(|e| e.get("noise").and_then(Value::as_bool) != Some(true)) {
        lines.push(Line::from(vec![
            Span::styled(format!("{} ", text_of(e, "t")), Style::default().fg(DIM)),
            dim(format!("{:<14} ", text_of(e, "kind"))),
            text(text_of(e, "msg").to_string()),
        ]));
    }
    if events.is_empty() {
        lines.push(dim_line("(no events)"));
    }
    panel("Activity", lines)
}

fn why(vm: &Value) -> Paragraph<'static> {
    let kads = vm.get("kads").unwrap_or(&Value::Null);
    let mut lines: Vec<Line<'static>> = vec![section_title("Why each lane starts or waits")];
    let rows = kads.get("why").and_then(Value::as_array).map_or(&[][..], Vec::as_slice);
    if rows.is_empty() {
        lines.push(dim_line("(no lanes)"));
    }
    for r in rows {
        lines.push(Line::from(vec![
            Span::styled(
                format!("{:<16}", text_of(r, "lane")),
                Style::default().fg(TEXT).add_modifier(Modifier::BOLD),
            ),
            Span::styled(text_of(r, "state").to_string(), Style::default().fg(state_color(text_of(r, "state")))),
            dim(format!("  {}", text_of(r, "gate"))),
        ]));
        for (label, value) in [("why", "reason"), ("clears", "clears"), ("change", "change")] {
            let v = text_of(r, value);
            if !v.is_empty() {
                lines.push(dim_line(format!("    {label:<8}{v}")));
            }
        }
    }
    panel("Why", lines)
}

fn pipeline(vm: &Value) -> Paragraph<'static> {
    let kads = vm.get("kads").unwrap_or(&Value::Null);
    let p = kads.get("pipeline").unwrap_or(&Value::Null);
    let mut lines: Vec<Line<'static>> = vec![section_title("Pipeline")];
    if text_of(p, "name").is_empty() {
        lines.push(dim_line("(no pipeline)"));
    } else {
        let classic = if flag(p, "classic_default") { " (classic default)" } else { "" };
        lines.push(text_line(format!("{} v{}{classic}", text_of(p, "name"), number(p, "version"))));
    }
    lines.push(Line::raw(""));
    lines.push(section_title("Steps"));
    let steps = p.get("steps").and_then(Value::as_array).map_or(&[][..], Vec::as_slice);
    if steps.is_empty() {
        lines.push(dim_line("(no steps)"));
    }
    for step in steps {
        lines.push(Line::from(vec![
            Span::styled(format!("{:<14}", text_of(step, "name")), Style::default().fg(TEXT).add_modifier(Modifier::BOLD)),
            dim(format!("{:<14}{:<10}", text_of(step, "role"), text_of(step, "kind"))),
            text(format!(
                " waiting {:>4}  running {:>3}  held {:>3}  done {:>5}",
                number(step, "waiting"),
                number(step, "running"),
                number(step, "held"),
                number(step, "done")
            )),
        ]));
        lines.push(dim_line(format!("    engine {}  lanes {}", dash(text_of(step, "engine")), joined(step, "lanes"))));
    }
    lines.push(Line::raw(""));
    lines.push(section_title("Roles"));
    let roles = arr(kads, "roles");
    if roles.is_empty() {
        lines.push(dim_line("(no roles)"));
    }
    for role in roles {
        lines.push(Line::from(vec![
            Span::styled(format!("{:<14}", text_of(role, "name")), Style::default().fg(TEXT).add_modifier(Modifier::BOLD)),
            dim(format!("{:<10} agents {}", text_of(role, "kind"), joined(role, "agents"))),
        ]));
        lines.push(dim_line(format!("    served by {}", joined(role, "served_by"))));
    }
    panel("Pipeline", lines)
}

fn tasks(frame: &mut Frame, vm: &Value, screen: &Screen, area: Rect) {
    if let Some(open) = &screen.card {
        let block = card(&format!("Task card: {}", open.unit));
        let body = Paragraph::new(open.text.clone()).block(block).wrap(Wrap { trim: false }).scroll((open.scroll, 0));
        frame.render_widget(body, area);
        return;
    }
    let kads = vm.get("kads").unwrap_or(&Value::Null);
    let runs = arr(kads, "recent_runs");
    if runs.is_empty() {
        frame.render_widget(panel("Recent runs", vec![dim_line("(no runs yet)")]), area);
        return;
    }
    let items: Vec<ListItem<'static>> = runs.iter().map(|r| ListItem::new(run_line(r))).collect();
    let list = List::new(items)
        .block(card("Recent runs"))
        .style(Style::default().fg(TEXT))
        .highlight_style(Style::default().fg(TEXT).bg(RAISED).add_modifier(Modifier::BOLD))
        .highlight_symbol("> ");
    let mut state = ListState::default().with_selected(Some(screen.selected.min(runs.len() - 1)));
    frame.render_stateful_widget(list, area, &mut state);
}

/// One row of the Tasks list: run id, unit, step, role, agent, state, outcome, duration, cost.
fn run_line(r: &Value) -> Line<'static> {
    let duration = match r.get("duration_s").and_then(Value::as_i64) {
        Some(secs) => fmt_duration(chrono::Duration::seconds(secs)),
        None => "running".to_string(),
    };
    let cost = r.get("cost_usd").and_then(Value::as_f64).map_or("-".to_string(), |c| format!("${c:.2}"));
    let outcome = r.get("outcome").and_then(Value::as_str).unwrap_or("-");
    Line::from(vec![
        text(format!("{:>5} {:<12} {:<10} {:<10} {:<12} ", number(r, "run_id"), text_of(r, "unit"), text_of(r, "step"), text_of(r, "role"), text_of(r, "agent"))),
        Span::styled(format!("{:<8} ", text_of(r, "state")), Style::default().fg(state_color(text_of(r, "state")))),
        dim(format!("{outcome:<10} {duration:>9} {cost:>7}")),
    ])
}

fn state_color(state: &str) -> Color {
    match state {
        "running" => BUSY,
        "would start" => OK,
        "blocked" => WARN,
        _ => FAINT,
    }
}

// ----- small builders -----------------------------------------------------------------------

fn card(title: &str) -> Block<'static> {
    Block::bordered()
        .title(Line::from(format!(" {title} ")))
        .title_style(Style::default().fg(DIM).add_modifier(Modifier::BOLD))
        .border_style(Style::default().fg(LINE))
        .style(Style::default().bg(CARD).fg(TEXT))
}

fn panel(title: &str, lines: Vec<Line<'static>>) -> Paragraph<'static> {
    Paragraph::new(lines).block(card(title)).wrap(Wrap { trim: false })
}

fn section_title(title: &str) -> Line<'static> {
    Line::from(Span::styled(
        title.to_uppercase(),
        Style::default().fg(DIM).add_modifier(Modifier::BOLD),
    ))
}

fn text(s: impl Into<String>) -> Span<'static> {
    Span::styled(s.into(), Style::default().fg(TEXT))
}

fn dim(s: impl Into<String>) -> Span<'static> {
    Span::styled(s.into(), Style::default().fg(DIM))
}

fn dim_line(s: impl Into<String>) -> Line<'static> {
    Line::from(dim(s))
}

fn text_line(s: impl Into<String>) -> Line<'static> {
    Line::from(text(s))
}

fn dot(level: &str) -> Span<'static> {
    Span::styled("● ", Style::default().fg(level_color(level)))
}

fn flag(v: &Value, key: &str) -> bool {
    v.get(key).and_then(Value::as_bool) == Some(true)
}

/// A list of strings joined with commas, or `-` when it is empty or absent.
fn joined(v: &Value, key: &str) -> String {
    let items: Vec<&str> = arr(v, key).iter().filter_map(Value::as_str).collect();
    if items.is_empty() {
        "-".to_string()
    } else {
        items.join(", ")
    }
}

fn text_of<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}

fn number(v: &Value, key: &str) -> String {
    match v.get(key) {
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::String(s)) => s.clone(),
        _ => "0".to_string(),
    }
}

fn arr<'a>(v: &'a Value, key: &str) -> &'a [Value] {
    v.get(key).and_then(Value::as_array).map_or(&[], Vec::as_slice)
}

fn dash(s: &str) -> &str {
    if s.is_empty() {
        "-"
    } else {
        s
    }
}

// ----- the terminal loop --------------------------------------------------------------------

/// What a key press asks the loop to do.
#[derive(Debug, PartialEq, Eq)]
enum Action {
    Quit,
    Refresh,
    Select(Tab),
    Next,
    Prev,
    Up,
    Down,
    Enter,
    Back,
    None,
}

fn key_action(key: KeyEvent) -> Action {
    match key.code {
        KeyCode::Char('q') => Action::Quit,
        KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => Action::Quit,
        KeyCode::Esc => Action::Back,
        KeyCode::Char('r') => Action::Refresh,
        KeyCode::Tab | KeyCode::Right => Action::Next,
        KeyCode::BackTab | KeyCode::Left => Action::Prev,
        KeyCode::Up => Action::Up,
        KeyCode::Down => Action::Down,
        KeyCode::Enter => Action::Enter,
        KeyCode::Char(c @ '1'..='7') => {
            let i = usize::from(c as u8 - b'1');
            Action::Select(Tab::ALL[i])
        }
        _ => Action::None,
    }
}

/// Restores the terminal on every exit path, including an error part-way through setup.
struct TerminalGuard;

impl TerminalGuard {
    fn enter() -> anyhow::Result<TerminalGuard> {
        enable_raw_mode()?;
        let guard = TerminalGuard;
        crossterm::execute!(io::stdout(), EnterAlternateScreen)?;
        Ok(guard)
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let _ = crossterm::execute!(io::stdout(), LeaveAlternateScreen);
    }
}

/// The state the loop keeps between frames: the view model, the screen state and when the view
/// was last loaded.
struct App {
    vm: Value,
    screen: Screen,
    loaded_at: Instant,
}

/// Whether the loop goes on after an action.
#[derive(Debug, PartialEq, Eq)]
enum Flow {
    Continue,
    Quit,
}

impl App {
    fn new() -> App {
        App { vm: Value::Object(serde_json::Map::new()), screen: Screen::default(), loaded_at: Instant::now() }
    }

    fn reload(&mut self, load: &dyn Fn() -> anyhow::Result<Value>) {
        match load() {
            Ok(vm) => {
                self.vm = vm;
                self.screen.error = None;
            }
            Err(e) => self.screen.error = Some(format!("{e:#}")),
        }
        self.loaded_at = Instant::now();
        self.clamp_selection();
    }

    /// Keep the Tasks selection on a row that exists.
    fn clamp_selection(&mut self) {
        let rows = arr(self.vm.get("kads").unwrap_or(&Value::Null), "recent_runs").len();
        self.screen.selected = self.screen.selected.min(rows.saturating_sub(1));
    }

    /// Switching tabs closes an open card.
    fn go_to(&mut self, tab: Tab) {
        self.screen.tab = tab;
        self.screen.card = None;
    }

    /// Apply one action. `card` builds the text of a unit's task card; a failure is shown in the
    /// card pane, not raised.
    fn handle(&mut self, action: Action, load: &dyn Fn() -> anyhow::Result<Value>, card: &dyn Fn(&str) -> anyhow::Result<String>) -> Flow {
        match action {
            Action::Quit => return Flow::Quit,
            // Esc closes an open card; with none open it quits, as it always has.
            Action::Back => {
                if self.screen.card.is_some() {
                    self.screen.card = None;
                } else {
                    return Flow::Quit;
                }
            }
            Action::Refresh => self.reload(load),
            Action::Select(tab) => self.go_to(tab),
            Action::Next => self.go_to(self.screen.tab.next()),
            Action::Prev => self.go_to(self.screen.tab.prev()),
            Action::Up => match &mut self.screen.card {
                Some(open) => open.scroll = open.scroll.saturating_sub(1),
                None if self.screen.tab == Tab::Tasks => self.screen.selected = self.screen.selected.saturating_sub(1),
                None => {}
            },
            Action::Down => {
                if let Some(open) = &mut self.screen.card {
                    let last = open.text.lines().count().saturating_sub(1);
                    let last = u16::try_from(last).unwrap_or(u16::MAX);
                    open.scroll = open.scroll.saturating_add(1).min(last);
                } else if self.screen.tab == Tab::Tasks {
                    self.screen.selected = self.screen.selected.saturating_add(1);
                    self.clamp_selection();
                }
            }
            Action::Enter => {
                if self.screen.tab == Tab::Tasks && self.screen.card.is_none() {
                    let runs = arr(self.vm.get("kads").unwrap_or(&Value::Null), "recent_runs");
                    if let Some(unit) = runs.get(self.screen.selected).map(|r| text_of(r, "unit").to_string()) {
                        let text = card(&unit).unwrap_or_else(|e| format!("cannot build the task card: {e:#}"));
                        self.screen.card = Some(CardView { unit, text, scroll: 0 });
                    }
                }
            }
            Action::None => {}
        }
        Flow::Continue
    }
}

/// Run the terminal view until `q` (or Esc with no card open). `load` is called once at start, on
/// `r`, and every `refresh`. `card` builds one unit's task card text when Enter is pressed on the
/// Tasks tab.
pub fn run_tui(
    load: &dyn Fn() -> anyhow::Result<Value>,
    card: &dyn Fn(&str) -> anyhow::Result<String>,
    refresh: Duration,
) -> anyhow::Result<()> {
    let _guard = TerminalGuard::enter()?;
    let mut terminal = Terminal::new(CrosstermBackend::new(io::stdout()))?;
    let mut app = App::new();
    app.reload(load);
    // Poll in short steps so the footer clock keeps moving between reloads.
    let step = Duration::from_millis(250);
    loop {
        terminal.draw(|f| draw_screen(f, &app.vm, &app.screen))?;
        if event::poll(step.min(refresh))? {
            if let Event::Key(key) = event::read()? {
                if key.kind == KeyEventKind::Press && app.handle(key_action(key), load, card) == Flow::Quit {
                    break;
                }
            }
        }
        if app.loaded_at.elapsed() >= refresh {
            app.reload(load);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyEventState;
    use serde_json::json;

    fn key(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent { code, modifiers, kind: KeyEventKind::Press, state: KeyEventState::NONE }
    }

    fn vm_with_runs(units: &[&str]) -> Value {
        let runs: Vec<Value> = units
            .iter()
            .enumerate()
            .map(|(i, u)| json!({ "run_id": i + 1, "unit": u, "step": "fix", "role": "fix", "agent": "sonnet", "state": "done", "outcome": "pass" }))
            .collect();
        json!({ "kads": { "recent_runs": runs } })
    }

    #[test]
    fn keys_map_to_actions() {
        let none = KeyModifiers::NONE;
        assert_eq!(key_action(key(KeyCode::Char('q'), none)), Action::Quit);
        assert_eq!(key_action(key(KeyCode::Char('c'), KeyModifiers::CONTROL)), Action::Quit);
        assert_eq!(key_action(key(KeyCode::Char('r'), none)), Action::Refresh);
        assert_eq!(key_action(key(KeyCode::Tab, none)), Action::Next);
        assert_eq!(key_action(key(KeyCode::Left, none)), Action::Prev);
        assert_eq!(key_action(key(KeyCode::Char('4'), none)), Action::Select(Tab::Activity));
        assert_eq!(key_action(key(KeyCode::Char('6'), none)), Action::Select(Tab::Pipeline));
        assert_eq!(key_action(key(KeyCode::Char('7'), none)), Action::Select(Tab::Tasks));
        assert_eq!(key_action(key(KeyCode::Char('8'), none)), Action::None);
        assert_eq!(key_action(key(KeyCode::Up, none)), Action::Up);
        assert_eq!(key_action(key(KeyCode::Down, none)), Action::Down);
        assert_eq!(key_action(key(KeyCode::Enter, none)), Action::Enter);
        assert_eq!(key_action(key(KeyCode::Esc, none)), Action::Back);
    }

    #[test]
    fn tab_cycles_both_ways() {
        assert_eq!(Tab::Tasks.next(), Tab::Overview);
        assert_eq!(Tab::Overview.prev(), Tab::Tasks);
        assert_eq!(Tab::Why.next(), Tab::Pipeline);
    }

    #[test]
    fn enter_opens_the_selected_units_card_and_esc_closes_it() {
        let mut app = App { vm: vm_with_runs(&["U1", "U2"]), screen: Screen { tab: Tab::Tasks, ..Screen::default() }, loaded_at: Instant::now() };
        let load = || Ok(json!({}));
        let card = |unit: &str| Ok(format!("# card for {unit}\nline two\n"));
        assert_eq!(app.handle(Action::Down, &load, &card), Flow::Continue);
        assert_eq!(app.screen.selected, 1);
        assert_eq!(app.handle(Action::Enter, &load, &card), Flow::Continue);
        let open = app.screen.card.clone().expect("a card is open");
        assert_eq!(open.unit, "U2");
        assert!(open.text.starts_with("# card for U2"), "{}", open.text);

        assert_eq!(app.handle(Action::Down, &load, &card), Flow::Continue);
        assert_eq!(app.screen.card.as_ref().unwrap().scroll, 1, "Down scrolls an open card");
        assert_eq!(app.screen.selected, 1, "the selection does not move under an open card");
        assert_eq!(app.handle(Action::Down, &load, &card), Flow::Continue);
        assert_eq!(app.screen.card.as_ref().unwrap().scroll, 1, "scrolling stops at the last line");

        assert_eq!(app.handle(Action::Back, &load, &card), Flow::Continue, "Esc closes the card, it does not quit");
        assert!(app.screen.card.is_none());
        assert_eq!(app.handle(Action::Back, &load, &card), Flow::Quit, "Esc with no card open quits");
    }

    #[test]
    fn a_card_that_cannot_be_built_says_why_in_the_pane() {
        let mut app = App { vm: vm_with_runs(&["U1"]), screen: Screen { tab: Tab::Tasks, ..Screen::default() }, loaded_at: Instant::now() };
        let load = || Ok(json!({}));
        let card = |_: &str| Err(anyhow::anyhow!("no unit 'U1'"));
        app.handle(Action::Enter, &load, &card);
        let text = app.screen.card.expect("the pane still opens").text;
        assert!(text.starts_with("cannot build the task card: no unit 'U1'"), "{text}");
    }

    #[test]
    fn selection_stays_on_existing_rows_and_enter_on_no_rows_does_nothing() {
        let load = || Ok(json!({}));
        let card = |_: &str| Ok(String::new());
        let mut app = App { vm: vm_with_runs(&["U1", "U2"]), screen: Screen { tab: Tab::Tasks, ..Screen::default() }, loaded_at: Instant::now() };
        app.handle(Action::Up, &load, &card);
        assert_eq!(app.screen.selected, 0);
        for _ in 0..5 {
            app.handle(Action::Down, &load, &card);
        }
        assert_eq!(app.screen.selected, 1);

        let mut empty = App { vm: json!({}), screen: Screen { tab: Tab::Tasks, ..Screen::default() }, loaded_at: Instant::now() };
        empty.handle(Action::Enter, &load, &card);
        assert!(empty.screen.card.is_none());
    }

    #[test]
    fn up_and_down_only_act_on_the_tasks_tab_and_switching_tabs_closes_the_card() {
        let load = || Ok(json!({}));
        let card = |_: &str| Ok("text".to_string());
        let mut app = App { vm: vm_with_runs(&["U1", "U2"]), screen: Screen::default(), loaded_at: Instant::now() };
        app.handle(Action::Down, &load, &card);
        assert_eq!(app.screen.selected, 0, "Down is not a selection on the Overview tab");

        app.handle(Action::Select(Tab::Tasks), &load, &card);
        app.handle(Action::Enter, &load, &card);
        assert!(app.screen.card.is_some());
        app.handle(Action::Select(Tab::Pipeline), &load, &card);
        assert!(app.screen.card.is_none(), "a tab switch closes the card");
        assert_eq!(app.screen.tab, Tab::Pipeline);
    }

    #[test]
    fn a_reload_that_shrinks_the_run_list_keeps_the_selection_on_a_row() {
        let load = || Ok(vm_with_runs(&["U1"]));
        let mut app = App { vm: vm_with_runs(&["U1", "U2", "U3"]), screen: Screen { tab: Tab::Tasks, selected: 2, ..Screen::default() }, loaded_at: Instant::now() };
        app.reload(&load);
        assert_eq!(app.screen.selected, 0);
        assert!(app.screen.error.is_none());
    }
}
