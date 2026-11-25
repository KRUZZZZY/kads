//! `kads stats`: outcome analytics over the runs, decisions and units of any pipeline
//! (DESIGN-ROLES §10.6). Read-only. The logic lives in `kads_stages::analytics`; this module only
//! prints it. The `tiers.toml` lines are suggestions: nothing is written.

use anyhow::{bail, Result};
use kads_stages::analytics::{self, By, Group, Stats};

use crate::ctx::Ctx;
use crate::dispatch_cmds::parse_now;
use crate::log::parse_when;
use crate::render::table;

pub struct StatsOpts {
    /// Window: a duration back from now (7d, 12h) or an RFC 3339 time. Default: all time.
    pub since: Option<String>,
    /// role | agent | variant | lane.
    pub by: String,
    pub json: bool,
}

pub fn run(ctx: &Ctx, now_arg: Option<&str>, opts: &StatsOpts) -> Result<i32> {
    let Some(by) = By::parse(&opts.by) else {
        bail!("--by must be role, agent, variant or lane (got '{}')", opts.by);
    };
    let now = parse_now(now_arg)?;
    let since = opts.since.as_deref().map(|s| parse_when(s, now)).transpose()?;
    let set = ctx.load_config()?;
    let store = ctx.open_store(&set)?;
    let stats = analytics::compute(&store, &set, by, since)?;
    if opts.json {
        println!("{}", serde_json::to_string_pretty(&stats)?);
    } else {
        print!("{}", text(&stats, opts.since.as_deref()));
    }
    Ok(0)
}

fn pct(x: Option<f64>) -> String {
    x.map_or_else(|| "-".to_string(), |v| format!("{:.0}%", 100.0 * v))
}

fn text(s: &Stats, since: Option<&str>) -> String {
    let mut out = String::new();
    let window = since.map_or_else(|| "all time".to_string(), |w| format!("since {w}"));
    out.push_str(&format!(
        "kads stats: by {}, {window}. Finished runs n={}, units n={}. A run that was not an attempt \
         (limit, stalled, refused, ...) spends no round.\n\n",
        s.by, s.runs, s.units
    ));

    out.push_str(&format!("{}\n", heading(&s.by.to_uppercase())));
    let rows: Vec<Vec<String>> = s.groups.iter().map(group_row).collect();
    if rows.is_empty() {
        out.push_str("no finished runs in this window\n");
    } else {
        let key_head = s.by.to_uppercase();
        out.push_str(&table(
            &[key_head.as_str(), "RUNS", "ATTEMPTS", "NOT-ATT", "OUTCOMES", "ACCEPT (n decided)", "TOKENS", "COST USD", "MEAN S"],
            &rows,
        ));
    }

    out.push('\n');
    out.push_str(&format!("{}\n", heading("REVIEW ACCEPTANCE BY PROMPT VARIANT (review-kind runs)")));
    if s.variants.is_empty() {
        out.push_str("no review runs in this window\n");
    } else {
        let rows: Vec<Vec<String>> = s
            .variants
            .iter()
            .map(|g| {
                vec![
                    g.key.clone(),
                    g.review_runs.to_string(),
                    g.accepted.to_string(),
                    g.rejected.to_string(),
                    g.unclear.to_string(),
                    pct(g.acceptance_rate),
                ]
            })
            .collect();
        out.push_str(&table(&["VARIANT", "N", "ACCEPT", "REJECT", "UNCLEAR", "RATE"], &rows));
    }

    out.push('\n');
    out.push_str(&format!("{}\n", heading("ROUNDS TO ACCEPT BY TIER (work attempts before a unit's first review accept)")));
    if s.rounds_by_tier.is_empty() {
        out.push_str("no unit has a review accept in this window\n");
    } else {
        let rows: Vec<Vec<String>> = s
            .rounds_by_tier
            .iter()
            .map(|r| {
                vec![
                    r.tier.clone(),
                    r.n.to_string(),
                    r.mean_rounds.map_or_else(|| "-".to_string(), |m| format!("{m:.2}")),
                ]
            })
            .collect();
        out.push_str(&table(&["TIER", "N (units)", "MEAN ROUNDS"], &rows));
    }

    out.push('\n');
    out.push_str(&format!("{}\n", heading("COST PER ACCEPTED UNIT (units that reached complete)")));
    let c = &s.cost_per_accepted;
    match c.per_unit_usd {
        Some(per) => out.push_str(&format!(
            "n={} units; total ${:.4}; ${:.4} per unit\n",
            c.n, c.total_cost_usd, per
        )),
        None => out.push_str("n=0 units reached complete in this window\n"),
    }

    out.push('\n');
    out.push_str(&format!("{}\n", heading("DECISION ACCURACY BY TIER (as kads decisions --report)")));
    if s.decision_accuracy.is_empty() {
        out.push_str("no decided children with a tier in this window\n");
    } else {
        let rows: Vec<Vec<String>> = s
            .decision_accuracy
            .iter()
            .map(|a| {
                vec![
                    a.tier.clone(),
                    a.n.to_string(),
                    a.completed.to_string(),
                    pct(ratio(a.completed, a.n)),
                    a.mean_rounds().map_or_else(|| "-".to_string(), |m| format!("{m:.2}")),
                ]
            })
            .collect();
        out.push_str(&table(&["TIER", "N", "COMPLETED", "COMPLETE", "MEAN ROUNDS"], &rows));
    }

    out.push('\n');
    out.push_str(&format!("{}\n", heading("SPOT CHECKS BY FIRST REVIEWER (D-170: sampled accepts and the second review's verdict)")));
    if s.spot_checks.is_empty() {
        out.push_str("no sampled accepts in this window (lanes.toml spot_check)\n");
    } else {
        let rows: Vec<Vec<String>> = s
            .spot_checks
            .iter()
            .map(|r| {
                vec![
                    r.lane.clone(),
                    r.model.clone(),
                    r.sampled.to_string(),
                    r.checked.to_string(),
                    r.upheld.to_string(),
                    r.overturned.to_string(),
                    r.other.to_string(),
                    r.pending.to_string(),
                    pct(r.overturn_rate),
                ]
            })
            .collect();
        out.push_str(&table(
            &["FIRST LANE", "MODEL", "SAMPLED", "CHECKED", "UPHELD", "OVERTURNED", "OTHER", "PENDING", "OVERTURN RATE"],
            &rows,
        ));
    }

    out.push('\n');
    out.push_str(&format!("{}\n", heading("TIERS.TOML SUGGESTIONS (suggestions only; no file is written)")));
    if s.suggestions.is_empty() {
        out.push_str(
            "none: no tier's mean rounds to accept is above 1.5, or below 1.1 with n >= 10\n",
        );
    } else {
        for sug in &s.suggestions {
            out.push_str(&format!("{}\n", sug.text));
        }
    }
    out
}

fn ratio(part: usize, whole: usize) -> Option<f64> {
    (whole > 0).then(|| part as f64 / whole as f64)
}

fn heading(title: &str) -> String {
    format!("== {title} ==")
}

fn group_row(g: &Group) -> Vec<String> {
    let outcomes = g.outcomes.iter().map(|(k, v)| format!("{k}:{v}")).collect::<Vec<_>>().join(" ");
    let accept = if g.review_runs == 0 {
        "-".to_string()
    } else {
        format!("{} ({} decided, n={})", pct(g.acceptance_rate), g.accepted + g.rejected, g.review_runs)
    };
    vec![
        g.key.clone(),
        g.runs.to_string(),
        g.attempts.to_string(),
        g.not_attempts.to_string(),
        outcomes,
        accept,
        g.tokens.to_string(),
        format!("{:.4}", g.cost_usd),
        g.mean_duration_s.map_or_else(|| "-".to_string(), |d| format!("{d:.1}")),
    ]
}
