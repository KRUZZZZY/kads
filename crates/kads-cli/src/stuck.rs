//! Units with no automatic way out (D-118, review P0-5).
//!
//! [`exit_of`] is the table of every unit status and what moves a unit out of it. The doctor rules
//! here read it: `no-exit` names units that nothing will ever move (the legacy import left them in
//! states KADS never writes, or with budgets KADS never spent), and `stuck` names units that have
//! sat in a status longer than its exit should take. `kads doctor migrate-stuck` moves the first
//! kind once, with one audit event per unit, and is idempotent.

use anyhow::{bail, Result};
use chrono::{DateTime, Duration, Utc};
use kads_core::config::ConfigSet;
use kads_core::model::{EventKind, UnitStatus};
use kads_core::records::{issue_id, EventRecord, Unit};
use kads_store::Store;
use kads_train::autopilot::settle_plan;
use rusqlite::params;
use serde::Serialize;
use serde_json::json;

use crate::ctx::Ctx;
use crate::doctor::{finding, Finding, Severity};

/// How a unit leaves a status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ExitKind {
    /// Terminal: nothing more happens, by design.
    Final,
    /// A lane, the autopilot or the merge train moves it without anyone acting.
    Auto,
    /// A person (or a policy someone set) decides, by design: the pipeline stopped on purpose.
    Human,
    /// KADS never writes this status; only `import-legacy` did. `migrate-stuck` decides it.
    Legacy,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Exit {
    pub kind: ExitKind,
    /// The mechanism, in words, with the code or config that runs it.
    pub how: &'static str,
    /// Hours after which a unit still in the status is reported by the `stuck` rule. `None`: never
    /// (a backlog, or a final status).
    pub stuck_after_h: Option<i64>,
}

const fn exit(kind: ExitKind, how: &'static str, stuck_after_h: Option<i64>) -> Exit {
    Exit { kind, how, stuck_after_h }
}

/// Every status and its way out. The match is exhaustive, so a new status does not compile until
/// it has a row here.
pub fn exit_of(s: UnitStatus) -> Exit {
    use ExitKind::*;
    use UnitStatus as S;
    match s {
        S::Waiting => exit(
            Auto,
            "autopilot settle (D-118): dependencies met -> queued; a split parent -> integrated when every stage is. A waiting unit with neither is reported (no-exit) and decided by `kads doctor migrate-stuck`",
            Some(7 * 24),
        ),
        S::Queued => exit(Auto, "a fix lane starts a session on it (dispatch)", None),
        S::Rework | S::Retry => exit(Auto, "its holding fix lane takes it first; any fix lane once the holder is gone", Some(48)),
        S::Precheck => exit(Auto, "its holding fix lane runs it again after the submit-check bounce", Some(48)),
        S::Fixing | S::Negctl | S::Reviewing => exit(
            Auto,
            "the session ends; a session lost to a restart is recovered when the supervisor starts (REL-b)",
            Some(24),
        ),
        S::InQa | S::FeatureVerify => exit(
            Auto,
            "an enabled review lane of another model family than every fixer (D-107; doctor rule review-coverage)",
            Some(48),
        ),
        S::Accepted => exit(Auto, "the merge train merges it", Some(72)),
        S::Integrating => exit(Auto, "the running merge train finishes", Some(24)),
        S::PortPending => exit(Auto, "autopilot settle (D-118): integrated when its port unit is integrated", Some(14 * 24)),
        S::Deferred => exit(Auto, "requeued at level 1 when a merge train is promoted", Some(7 * 24)),
        S::BlockedBuild => exit(Auto, "autopilot revives it when its build inputs change (policy.toml [budgets] max_auto_revives)", Some(7 * 24)),
        S::BlockedDiagnostic => exit(
            Auto,
            "autopilot retries a block with no verdict once after [budgets] diagnostic_retry_after_h; a real blocked or split verdict waits for a person",
            Some(7 * 24),
        ),
        S::Exhausted => exit(Auto, "[self_heal]: one escalation with extra sessions, then parked with its evidence", Some(24)),
        S::Parked => exit(Human, "parked with its evidence after its self-heal escalation; a person requeues or drops it", Some(7 * 24)),
        S::Held => exit(Human, "a person or policy releases it; a stale-base hold goes back to its lane under [self_heal]", Some(7 * 24)),
        S::HumanQueue => exit(Human, "escalation ladder exhausted: a person decides", Some(7 * 24)),
        S::FrontierExhausted => exit(Human, "no stronger model left: a person decides", Some(7 * 24)),
        S::Escalated => exit(Legacy, "written only by import-legacy (escalation writes queued, human-queue or deferred); migrate-stuck queues it", Some(0)),
        S::IntegrationRequest => exit(Legacy, "written by no KADS code (import only); a person decides", Some(0)),
        S::BuildFailed => exit(Legacy, "written by no KADS code (import only; a failed build blocks as blocked-build); a person decides", Some(0)),
        S::Integrated | S::Dropped => exit(Final, "final", None),
        S::DriverError | S::NoResult => exit(
            Final,
            "final: a pipeline step failed (status map fail:failed). The legacy import's `legacy outcome ...` units are not real failures: migrate-stuck queues them",
            None,
        ),
    }
}

// ---------------------------------------------------------------------------------------------
// The migration
// ---------------------------------------------------------------------------------------------

/// One unit the migration moves.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Move {
    pub unit: String,
    /// batched, claimed, legacy-outcome, import-budget, deps-met, split-done, ported.
    pub class: &'static str,
    pub from: UnitStatus,
    pub to: UnitStatus,
    pub reason: String,
    /// Imported (legacy) counted ledger rows of the unit's issue marked historical: they stop
    /// counting toward the budget caps. 0 when the class does not reset budgets.
    pub ledger_rows: u32,
}

/// Every class in report order, with the decision it carries.
pub const CLASSES: [(&str, &str); 8] = [
    ("batched", "waiting since the import as a companion of another unit's batch; nothing waits on it -> queued"),
    ("claimed", "waiting since the import as claimed by a Python lane that no longer exists -> queued"),
    ("legacy-outcome", "a legacy Python outcome (driver-error, no-result, escalated) KADS never produced -> queued, imported budget rows reset"),
    ("import-budget", "budget spent only by imported Python sessions, no KADS session -> queued, imported budget rows reset"),
    ("deps-met", "waiting on dependencies that are all met -> queued (autopilot does this every tick)"),
    ("split-done", "split parent whose stages are all integrated -> integrated (autopilot)"),
    ("ported", "port-pending original whose port unit is integrated -> integrated (autopilot)"),
    ("already-integrated", "accepted, and its latest accepted head is already in the fix base -> integrated (D-118)"),
];

/// Counted ledger rows of an issue: (imported from the legacy ledger, written by KADS). An imported
/// row carries the legacy event's `key` in its data; a KADS row never does (ledger::start/finish).
fn ledger_split(store: &Store, issue: &str) -> Result<(u32, u32)> {
    let (imported, own): (i64, i64) = store.conn().query_row(
        "SELECT COALESCE(SUM(json_extract(data,'$.key') IS NOT NULL),0), \
                COALESCE(SUM(json_extract(data,'$.key') IS NULL),0) \
         FROM ledger_events WHERE issue=?1 AND historical=0 AND cancelled=0 \
         AND kind IN ('implementation','mechanical','integration','diagnostic')",
        params![issue],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    Ok((u32::try_from(imported).unwrap_or(0), u32::try_from(own).unwrap_or(0)))
}

fn has_session(store: &Store, unit: &str) -> Result<bool> {
    let n: i64 = store.conn().query_row("SELECT COUNT(*) FROM sessions WHERE unit=?1", params![unit], |r| r.get(0))?;
    Ok(n > 0)
}

fn is_split_parent(u: &Unit) -> bool {
    u.data.get("split_into").and_then(serde_json::Value::as_array).is_some_and(|a| !a.is_empty())
}

/// The class of a unit the legacy import left with no way out, if any.
fn legacy_class(store: &Store, u: &Unit) -> Result<Option<(&'static str, bool)>> {
    let reason = u.status_reason.as_str();
    let free = u.depends_on.is_empty() && !is_split_parent(u);
    Ok(match u.status {
        UnitStatus::Waiting if free && reason.starts_with("imported: was batched") => Some(("batched", false)),
        UnitStatus::Waiting if free && (reason == "legacy: claimed" || reason.starts_with("imported: was claimed")) => {
            Some(("claimed", false))
        }
        UnitStatus::DriverError | UnitStatus::NoResult | UnitStatus::Escalated | UnitStatus::BuildFailed
            if reason.starts_with("legacy outcome") =>
        {
            Some(("legacy-outcome", true))
        }
        UnitStatus::Parked | UnitStatus::Exhausted | UnitStatus::BlockedDiagnostic if reason.contains("budget spent") => {
            let (imported, own) = ledger_split(store, &u.issue_id())?;
            (imported > 0 && own == 0 && !has_session(store, &u.id)?).then_some(("import-budget", true))
        }
        _ => None,
    })
}

/// Every move, legacy classes first, then the autopilot's settle rules (shown so a dry run counts
/// them; the autopilot applies them on its own anyway).
pub fn plan(store: &Store) -> Result<Vec<Move>> {
    let units = store.list_units()?;
    let mut out = Vec::new();
    for u in &units {
        if let Some((class, reset)) = legacy_class(store, u)? {
            let ledger_rows = if reset { ledger_split(store, &u.issue_id())?.0 } else { 0 };
            let reason = match class {
                "import-budget" => format!(
                    "migrate-stuck import-budget: {ledger_rows} imported session(s) and no KADS session spent this budget; reset (D-118)"
                ),
                _ => format!("migrate-stuck {class}: was {} ({}) (D-118)", u.status, u.status_reason),
            };
            out.push(Move { unit: u.id.clone(), class, from: u.status, to: UnitStatus::Queued, reason, ledger_rows });
        }
    }
    for s in settle_plan(&units) {
        out.push(Move {
            unit: s.unit,
            class: s.rule,
            from: s.from,
            to: s.to,
            reason: format!("migrate-stuck {}: {} (D-118)", s.rule, s.reason),
            ledger_rows: 0,
        });
    }
    let rank = |c: &str| CLASSES.iter().position(|(n, _)| *n == c).unwrap_or(usize::MAX);
    out.sort_by(|a, b| rank(a.class).cmp(&rank(b.class)).then(a.unit.cmp(&b.unit)));
    Ok(out)
}

/// [`plan`] plus the `already-integrated` class (D-118): accepted units whose latest accepted head
/// is an ancestor of the current fix base (kv `fix_base`, else `[repo] fix_base`, in the train's
/// directory). Returns the scan too, for the heads it could not find (reported, never moved).
pub fn plan_with_base(store: &Store, cfg: &ConfigSet) -> Result<(Vec<Move>, Option<kads_train::integrated::BaseScan>)> {
    let mut moves = plan(store)?;
    let base = kads_train::train::current_fix_base(store, &cfg.repo)?;
    let dir = kads_train::integrated::train_dir(&cfg.repo);
    if base.is_empty() || !dir.exists() {
        return Ok((moves, None));
    }
    let scan = kads_train::integrated::scan(store, &dir, &base, &base)?;
    for item in &scan.in_base {
        moves.push(Move {
            unit: item.unit.clone(),
            class: "already-integrated",
            from: UnitStatus::Accepted,
            to: UnitStatus::Integrated,
            reason: format!("migrate-stuck {}", kads_train::integrated::reason(&scan, item)),
            ledger_rows: 0,
        });
    }
    Ok((moves, Some(scan)))
}

/// Rule `accepted-in-base` (D-118): accepted units the fix base already holds. Silent when the
/// train's directory or the base is not there (a test home).
pub fn in_base_rule(store: &Store, cfg: &ConfigSet) -> Vec<Finding> {
    let base = match kads_train::train::current_fix_base(store, &cfg.repo) {
        Ok(b) if !b.is_empty() => b,
        _ => return Vec::new(),
    };
    let dir = kads_train::integrated::train_dir(&cfg.repo);
    if !dir.exists() {
        return Vec::new();
    }
    match kads_train::integrated::scan(store, &dir, &base, &base) {
        Ok(scan) if scan.in_base.is_empty() && scan.missing.is_empty() => Vec::new(),
        Ok(scan) => {
            let sample: Vec<&str> = scan.in_base.iter().take(5).map(|i| i.unit.as_str()).collect();
            let missing: Vec<String> = scan.missing.iter().map(|i| format!("{} ({})", i.unit, i.head)).collect();
            let mut msg = format!(
                "{} accepted unit(s) are already in {} ({}) but not marked integrated (e.g. {}); {} still open",
                scan.in_base.len(),
                scan.base,
                scan.tip.chars().take(12).collect::<String>(),
                sample.join(", "),
                scan.open.len()
            );
            if !missing.is_empty() {
                msg.push_str(&format!("; accepted heads missing from the repo: {}", missing.join(", ")));
            }
            vec![finding(
                Severity::Warn,
                "accepted-in-base",
                msg,
                "`kads doctor migrate-stuck --dry-run`, then `--apply` (class already-integrated); a promoted train marks them itself from D-118 on",
            )]
        }
        Err(e) => vec![finding(
            Severity::Info,
            "accepted-in-base",
            format!("could not compare accepted heads with {base}: {e:#}"),
            "check [train] worktree in repo.toml",
        )],
    }
}

const ACTOR: &str = "migrate-stuck";

/// Apply the moves: per unit, imported ledger rows go historical (a `ledger` event), the self-heal
/// grant is cleared, then the status is written (its `unit_status` event is the audit record).
pub fn apply(store: &mut Store, cfg: &ConfigSet, moves: &[Move], now: DateTime<Utc>) -> Result<()> {
    for m in moves {
        if m.ledger_rows > 0 {
            let n = store.conn().execute(
                "UPDATE ledger_events SET historical=1 WHERE issue=?1 AND historical=0 AND cancelled=0 \
                 AND json_extract(data,'$.key') IS NOT NULL",
                params![issue_id(&m.unit)],
            )?;
            store.append_event(
                &EventRecord::new(
                    EventKind::Ledger,
                    ACTOR,
                    format!("{n} imported ledger row(s) of {} marked historical: budget reset (D-118)", m.unit),
                )
                .at(now)
                .unit(&m.unit)
                .data(json!({"class": m.class, "rows": n, "issue": issue_id(&m.unit)})),
            )?;
        }
        if m.class == "import-budget" {
            if let Some(mut u) = store.get_unit(&m.unit)? {
                if let Some(obj) = u.data.as_object_mut() {
                    if obj.remove(kads_job::ledger::EXTRA_SESSIONS_KEY).is_some() {
                        u.updated_at = now;
                        store.upsert_unit(&u)?;
                    }
                }
            }
        }
        kads_job::status::set(store, cfg, &m.unit, m.to, &m.reason, ACTOR, now)?;
    }
    Ok(())
}

#[derive(Serialize)]
struct Report<'a> {
    applied: bool,
    counts: Vec<(&'a str, usize)>,
    moves: &'a [Move],
    base: Option<&'a kads_train::integrated::BaseScan>,
}

/// `kads doctor migrate-stuck [--dry-run | --apply] [--json]`. Dry run is the default.
pub fn run(ctx: &Ctx, now_arg: Option<&str>, dry_run: bool, apply_it: bool, json_out: bool) -> Result<i32> {
    if dry_run && apply_it {
        bail!("give --dry-run or --apply, not both");
    }
    let set = ctx.load_config()?;
    let mut store = ctx.open_store(&set)?;
    let now = crate::dispatch_cmds::parse_now(now_arg)?;
    let (moves, scan) = plan_with_base(&store, &set)?;
    if apply_it {
        apply(&mut store, &set, &moves, now)?;
    }
    let counts: Vec<(&str, usize)> =
        CLASSES.iter().map(|(c, _)| (*c, moves.iter().filter(|m| m.class == *c).count())).collect();
    if json_out {
        println!("{}", serde_json::to_string_pretty(&Report { applied: apply_it, counts, moves: &moves, base: scan.as_ref() })?);
        return Ok(0);
    }
    println!(
        "migrate-stuck: {} unit(s) {}",
        moves.len(),
        if apply_it { "moved" } else { "would move (dry run: nothing written; --apply writes)" }
    );
    for ((class, n), (_, what)) in counts.iter().zip(CLASSES.iter()) {
        if *n == 0 {
            continue;
        }
        let of: Vec<&Move> = moves.iter().filter(|m| m.class == *class).collect();
        let sample: Vec<&str> = of.iter().take(6).map(|m| m.unit.as_str()).collect();
        let rows: u32 = of.iter().map(|m| m.ledger_rows).sum();
        let rows = if rows > 0 { format!(", {rows} imported ledger row(s) reset") } else { String::new() };
        println!("  {class:<15} {n:>4}{rows}: {what}");
        println!("                  e.g. {}{}", sample.join(", "), if of.len() > sample.len() { ", ..." } else { "" });
    }
    if let Some(scan) = &scan {
        println!(
            "  fix base {} ({}): {} accepted unit(s) in it, {} still open, {} with no accepted row",
            scan.base,
            scan.tip.chars().take(12).collect::<String>(),
            scan.in_base.len(),
            scan.open.len(),
            scan.no_row.len()
        );
        for m in &scan.missing {
            println!("  report only: {} accepted head {} (branch {}) is not in the repo", m.unit, m.head, m.branch);
        }
    }
    Ok(0)
}

// ---------------------------------------------------------------------------------------------
// Doctor rules
// ---------------------------------------------------------------------------------------------

/// Rule `no-exit`: units nothing will move. The migration's legacy classes, units in a status KADS
/// never writes, a waiting unit with nothing to wait for, and a port-pending unit with no port unit.
pub fn no_exit_rule(store: &Store) -> Result<Vec<Finding>> {
    let mut parts: Vec<String> = Vec::new();
    let moves = plan(store)?;
    for (class, _) in CLASSES.iter().take(4) {
        let n = moves.iter().filter(|m| m.class == *class).count();
        if n > 0 {
            parts.push(format!("{n} {class}"));
        }
    }
    let legacy: std::collections::BTreeSet<&str> = moves.iter().map(|m| m.unit.as_str()).collect();
    let units = store.list_units()?;
    let mut other: std::collections::BTreeMap<String, Vec<&str>> = std::collections::BTreeMap::new();
    for u in units.iter().filter(|u| !legacy.contains(u.id.as_str())) {
        let why = match u.status {
            s if exit_of(s).kind == ExitKind::Legacy => Some(format!("{s} (no KADS writer)")),
            UnitStatus::Waiting if u.depends_on.is_empty() && !is_split_parent(u) => {
                Some("waiting on nothing".to_string())
            }
            UnitStatus::PortPending if u.data.get("port_unit").and_then(serde_json::Value::as_str).is_none() => {
                Some("port-pending without a port unit".to_string())
            }
            _ => None,
        };
        if let Some(why) = why {
            other.entry(why).or_default().push(u.id.as_str());
        }
    }
    for (why, ids) in &other {
        let sample: Vec<&str> = ids.iter().take(4).copied().collect();
        parts.push(format!("{} {why} ({})", ids.len(), sample.join(", ")));
    }
    if parts.is_empty() {
        return Ok(Vec::new());
    }
    Ok(vec![finding(
        Severity::Warn,
        "no-exit",
        format!("units with no automatic way out: {}", parts.join("; ")),
        "`kads doctor migrate-stuck --dry-run` shows the decision per unit; `--apply` moves them (D-118)",
    )])
}

/// Rule `stuck`: units in a status longer than its exit should take ([`Exit::stuck_after_h`]).
/// Automatic statuses are a warning (their exit did not fire); human ones are info.
pub fn stuck_rule(store: &Store, now: DateTime<Utc>) -> Result<Vec<Finding>> {
    let mut auto: Vec<String> = Vec::new();
    let mut human: Vec<String> = Vec::new();
    let units = store.list_units()?;
    for s in UnitStatus::ALL {
        let e = exit_of(*s);
        let Some(h) = e.stuck_after_h else { continue };
        if e.kind == ExitKind::Legacy {
            continue; // reported by no-exit
        }
        let mut old: Vec<&Unit> =
            units.iter().filter(|u| u.status == *s && now - u.status_since > Duration::hours(h)).collect();
        if old.is_empty() {
            continue;
        }
        old.sort_by_key(|u| u.status_since);
        let oldest = old[0];
        let text = format!(
            "{} {s} over {h} h (oldest {} since {})",
            old.len(),
            oldest.id,
            oldest.status_since.format("%Y-%m-%d")
        );
        match e.kind {
            ExitKind::Auto => auto.push(text),
            _ => human.push(text),
        }
    }
    let mut out = Vec::new();
    if !auto.is_empty() {
        out.push(finding(
            Severity::Warn,
            "stuck",
            format!("units past the time their automatic exit should take: {}", auto.join("; ")),
            "`kads why --unit <id>` for the oldest; the status table is in stuck.rs exit_of",
        ));
    }
    if !human.is_empty() {
        out.push(finding(
            Severity::Info,
            "stuck",
            format!("units waiting for a person: {}", human.join("; ")),
            "decide them (`kads unit ...`), or leave them parked on purpose",
        ));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_status_has_an_exit_and_final_matches_the_model() {
        for s in UnitStatus::ALL {
            let e = exit_of(*s);
            assert!(!e.how.is_empty(), "{s}");
            assert_eq!(e.kind == ExitKind::Final, s.is_final(), "{s}: exit kind {:?} vs is_final", e.kind);
            if e.kind == ExitKind::Final {
                assert!(e.stuck_after_h.is_none(), "{s}");
            }
            // Every non-final status says how it is left: automatically, by a person on purpose, or
            // (legacy) by the migration.
            if !s.is_final() && e.kind != ExitKind::Auto {
                assert!(matches!(e.kind, ExitKind::Human | ExitKind::Legacy), "{s}");
            }
        }
    }

    #[test]
    fn dispatchable_and_review_states_are_automatic() {
        for s in UnitStatus::ALL.iter().filter(|s| s.is_fix_dispatchable() || s.awaiting_review() || s.is_running()) {
            assert_eq!(exit_of(*s).kind, ExitKind::Auto, "{s}");
        }
    }
}
