//! Log-content loop detector for a running session (PY `qwen/stuck_detector.py`, D-68).
//!
//! The output-silence watchdog (`quiet_s`) stops a session that goes quiet. A session that loops
//! loudly (the same failing command again and again) keeps its log moving, so the silence rule never
//! fires. This module reads the tail of the session log, normalises each line (ANSI codes, timestamps
//! and hex hashes are dropped; whitespace is collapsed), and reports a repeat (one line again and
//! again), a cycle (a block of two or more lines repeated back to back) or an error loop (one error
//! line many times among other work).
//!
//! Pure except [`check_log`] and [`Watch::poll`], which read the log file. `adapter::run` polls a
//! [`Watch`] from its wait loop. The rules and defaults are in `kads_core::config::policy::LoopGuardCfg`.
//!
//! Two small differences from the Python: a `\r` on its own does not end a line (the Rust split is on
//! `\n` only), and the Python `max_period` loop reads a shorter block when fewer lines exist, while
//! this one stops there.

use std::path::Path;
use std::sync::OnceLock;
use std::time::Instant;

use kads_core::config::policy::LoopGuardCfg;
use regex::Regex;

/// A detected loop. `kind` is `repeat`, `cycle` or `error-loop`.
#[derive(Clone, Debug, PartialEq)]
pub struct Verdict {
    pub kind: String,
    pub detail: String,
    pub sample: Vec<String>,
}

struct Patterns {
    ansi: Regex,
    stamp: Regex,
    hex: Regex,
    spaces: Regex,
    error: Regex,
    not_tool_output: Regex,
}

fn patterns() -> &'static Patterns {
    static P: OnceLock<Patterns> = OnceLock::new();
    P.get_or_init(|| Patterns {
        ansi: Regex::new(r"\x1b\[[0-9;?]*[A-Za-z]").expect("ansi"),
        stamp: Regex::new(
            r"\b\d{4}-\d\d-\d\d[T ]\d\d:\d\d:\d\d(\.\d+)?Z?\b|\b\d\d:\d\d:\d\d(\.\d+)?\b|\[\s*\d+(\.\d+)?s\]",
        )
        .expect("stamp"),
        hex: Regex::new(r"\b[0-9a-f]{7,40}\b").expect("hex"),
        spaces: Regex::new(r"\s+").expect("spaces"),
        // Tool output that reports a failure. Prose, markdown tables, diff lines and quoted commands
        // also say "error", so only tool-style lines count.
        error: Regex::new(
            r"(?i)\b(?:fatal error|fatal|error|failed):|traceback \(most recent|segmentation fault|command not found|no such file or directory|permission denied|exit(?:ed)? (?:code|status) [1-9]|\brc[=:] ?[1-9]",
        )
        .expect("error"),
        not_tool_output: Regex::new(r"^[+\-|>#*]|`").expect("not tool output"),
    })
}

/// One log line with ANSI codes, timestamps and hex hashes removed, whitespace collapsed, and cut to
/// 240 characters (the Python `normalise`).
pub fn normalise(line: &str) -> String {
    let p = patterns();
    let no_ansi = p.ansi.replace_all(line, "");
    let no_hex = p.hex.replace_all(&no_ansi, "#");
    let no_stamp = p.stamp.replace_all(&no_hex, "");
    let collapsed = p.spaces.replace_all(&no_stamp, " ");
    collapsed.trim().chars().take(240).collect()
}

fn meaningful(lines: &[String], min_len: usize) -> Vec<String> {
    lines
        .iter()
        .map(|l| normalise(l))
        .filter(|n| n.chars().count() >= min_len)
        .collect()
}

/// `None`, or the first loop found in the last `window_lines` lines (raw log lines, oldest first).
pub fn detect(lines: &[String], cfg: &LoopGuardCfg) -> Option<Verdict> {
    let start = lines.len().saturating_sub(cfg.window_lines);
    let seq = meaningful(&lines[start..], cfg.min_line_len);
    if seq.len() < cfg.repeat_cycle {
        return None;
    }
    // A block of 1..=max_period lines that ends the window and repeats back to back.
    for period in 1..=cfg.max_period {
        if period > seq.len() {
            break;
        }
        let need = if period == 1 { cfg.repeat_single } else { cfg.repeat_cycle };
        let block = &seq[seq.len() - period..];
        if period > 1 && block.iter().collect::<std::collections::BTreeSet<_>>().len() < 2 {
            continue; // a one-line loop is the period-1 case
        }
        let mut reps = 1usize;
        let mut end = seq.len() - period;
        while end >= period && seq[end - period..end] == *block {
            reps += 1;
            end -= period;
        }
        if reps >= need {
            let kind = if period == 1 { "repeat" } else { "cycle" };
            return Some(Verdict {
                kind: kind.into(),
                detail: format!("{reps} identical repeats of a {period}-line block"),
                sample: block.iter().take(3).cloned().collect(),
            });
        }
    }
    // The same error text again and again, with other lines in between (a retry loop).
    let p = patterns();
    let mut counts: Vec<(&String, usize)> = Vec::new();
    for n in &seq {
        if p.error.is_match(n) && !p.not_tool_output.is_match(n) {
            match counts.iter_mut().find(|(k, _)| *k == n) {
                Some(slot) => slot.1 += 1,
                None => counts.push((n, 1)),
            }
        }
    }
    // The first line with the highest count wins, as Python's max() over a dict does.
    let mut worst: Option<(&String, usize)> = None;
    for (k, c) in counts {
        let better = match worst {
            None => true,
            Some((_, w)) => c > w,
        };
        if better {
            worst = Some((k, c));
        }
    }
    if let Some((line, count)) = worst {
        if count >= cfg.repeat_error {
            return Some(Verdict {
                kind: "error-loop".into(),
                detail: format!("the same error line {count} times in the last {} lines", seq.len()),
                sample: vec![line.clone()],
            });
        }
    }
    None
}

/// The last `nbytes` of a file as lines. The first line is dropped when the file was longer, since it
/// may be cut in half.
fn tail_lines(path: &Path, nbytes: usize) -> std::io::Result<Vec<String>> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(path)?;
    let size = f.seek(SeekFrom::End(0))?;
    let from = size.saturating_sub(nbytes as u64);
    f.seek(SeekFrom::Start(from))?;
    let mut buf = Vec::new();
    f.read_to_end(&mut buf)?;
    let text = String::from_utf8_lossy(&buf);
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    if size > nbytes as u64 && !lines.is_empty() {
        lines.remove(0);
    }
    Ok(lines)
}

/// The verdict for the tail of a log, or `None` when the log is missing or has no loop.
pub fn check_log(path: &Path, cfg: &LoopGuardCfg) -> Option<Verdict> {
    let lines = tail_lines(path, cfg.tail_bytes).ok()?;
    detect(&lines, cfg)
}

/// Polled from a session's wait loop. Does nothing while the config is disabled, reads the log at
/// most once per `check_every_s`, and reports once per session.
#[derive(Debug, Default)]
pub struct Watch {
    last: Option<Instant>,
    reported: bool,
    /// The configured action once a verdict was reported: `"log"` or `"stop"`.
    pub action: String,
}

impl Watch {
    /// `None`, or the verdict (once per session) when the log looks stuck.
    pub fn poll(&mut self, log: &Path, cfg: &LoopGuardCfg, now: Instant) -> Option<Verdict> {
        if !cfg.enabled || self.reported {
            return None;
        }
        if let Some(last) = self.last {
            if now.duration_since(last).as_secs() < cfg.check_every_s {
                return None;
            }
        }
        self.last = Some(now);
        let verdict = check_log(log, cfg)?;
        self.reported = true;
        self.action = cfg.action.clone();
        Some(verdict)
    }

    /// True when the reported verdict ends the session.
    pub fn stops(&self) -> bool {
        self.reported && self.action == "stop"
    }
}
