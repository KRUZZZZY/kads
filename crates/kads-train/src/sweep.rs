//! The Terra sweep gate (D-57): a generic, config-driven port of `qwen/terra_priority.py`.
//!
//! Configured by `[sweep_gate]` in policy.toml (see [`SweepGateCfg`]). Once the fix base is a
//! train at or after `activate_after_train`, every unit matching `item_filter` is a Terra finding.
//! Until each one has an accepted fix contained in the base, the next train waits; each sweep kind
//! must complete for the current base; and while either is open, ordinary dispatch is exclusive
//! (see `kads-dispatch`, signal [`SWEEP_EXCLUSIVE_SIGNAL`]).
//!
//! Sweep state lives in kv under `sweep.<train>.<kind>` as one JSON record with a status of
//! `running`, `complete`, `failed` or `error`. A `running` record replaces any earlier summary, so a
//! SUMMARY from an older run cannot satisfy the gate. A crash or a failed spawn is `error`: it is not
//! a finished sweep.

use anyhow::{anyhow, bail, Context, Result};
use chrono::{DateTime, SecondsFormat, Utc};
use kads_core::config::policy::SweepGateCfg;
use kads_core::config::repo::RepoFile;
use kads_core::config::ConfigSet;
use kads_core::expr::{Expr, ExprContext, Value};
use kads_core::records::{AcceptedRow, Unit};
use kads_dispatch::world::{Resources, World};
use kads_store::Store;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Mutex, OnceLock};
use std::path::{Path, PathBuf};
use std::process::Command;

pub use kads_core::config::policy::SWEEP_EXCLUSIVE_SIGNAL;

/// The statuses a sweep record may carry.
pub const SWEEP_STATUSES: &[&str] = &["running", "complete", "failed", "error"];

/// Findings named in the gate reason before the list is cut.
const LIST_MAX: usize = 12;

/// The git questions the gate asks. Production answers from the product repository; tests answer
/// from a table, the way the Python tests mock `git` and `contained`.
pub trait Containment {
    /// The commit a fix base name resolves to, or "" when it does not resolve.
    fn resolve(&self, rev: &str) -> String;
    /// True when commit `ancestor` is contained in commit `descendant`. Either empty is false.
    fn is_ancestor(&self, ancestor: &str, descendant: &str) -> bool;
}

/// [`Containment`] answered by git in one repository.
pub struct GitContainment {
    pub repo: PathBuf,
}

impl Containment for GitContainment {
    fn resolve(&self, rev: &str) -> String {
        git_out(&self.repo, &["rev-parse", "--verify", "-q", &format!("{rev}^{{commit}}")]).unwrap_or_default()
    }

    fn is_ancestor(&self, ancestor: &str, descendant: &str) -> bool {
        if ancestor.is_empty() || descendant.is_empty() {
            return false;
        }
        // Whether one commit contains another never changes, so a definite answer (exit 0: yes,
        // exit 1: no) is kept for the process (D-105): the dispatch world asks it for every accepted
        // Terra fix, several times per supervisor cycle. Anything else (a commit not fetched yet, a
        // git failure) is false now and asked again next time, as before.
        let key = (self.repo.clone(), ancestor.to_string(), descendant.to_string());
        if let Some(known) = ancestry_memo().lock().ok().and_then(|m| m.get(&key).copied()) {
            return known;
        }
        let code = Command::new("git")
            .arg("-C")
            .arg(&self.repo)
            .args(["merge-base", "--is-ancestor", ancestor, descendant])
            .envs(kads_adapters::gitsafe::ceiling_env(&self.repo))
            .status()
            .ok()
            .and_then(|s| s.code());
        let answer = code == Some(0);
        // Only commit ids are kept, never a ref, which can move. (A short id that later became
        // ambiguous makes git fail, not name another commit.)
        if matches!(code, Some(0 | 1)) && is_commit_id(ancestor) && is_commit_id(descendant) {
            if let Ok(mut memo) = ancestry_memo().lock() {
                if memo.len() >= ANCESTRY_MEMO_MAX {
                    memo.clear();
                }
                memo.insert(key, answer);
            }
        }
        answer
    }
}

/// Definite `git merge-base --is-ancestor` answers, by (repository, ancestor, descendant) (D-105).
type AncestryMemo = Mutex<HashMap<(PathBuf, String, String), bool>>;

/// Answers kept before the memo is emptied (a bound, not a tuning knob).
const ANCESTRY_MEMO_MAX: usize = 100_000;

fn ancestry_memo() -> &'static AncestryMemo {
    static MEMO: OnceLock<AncestryMemo> = OnceLock::new();
    MEMO.get_or_init(|| Mutex::new(HashMap::new()))
}

/// A hexadecimal commit id, full or abbreviated (7 to 64 hex digits; the store keeps 12).
fn is_commit_id(s: &str) -> bool {
    (7..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn git_out(dir: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git").arg("-C").arg(dir).args(args).envs(kads_adapters::gitsafe::ceiling_env(dir)).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// A required fix: an accepted Terra finding whose fix is not yet contained in the base.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Required {
    pub unit: String,
    pub branch: String,
    pub commit: String,
}

/// The gate's state for one fix base. `exclusive` is true while any of the lists is non-empty.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Snapshot {
    /// The gate applies to this base (enabled and at or after the activation train).
    pub enabled: bool,
    pub base: String,
    /// Terra findings with no accepted fix (a sibling's accepted fix covers a duplicate).
    pub open: Vec<String>,
    /// Accepted Terra fixes not yet contained in the base. Each must land on the next train.
    pub required: Vec<Required>,
    /// Sweep kinds that have not completed for this base.
    pub waiting: Vec<String>,
    /// Sweep kinds whose sweep ran to its SUMMARY and reported failures. Their findings are open.
    pub swept_failed: Vec<String>,
    pub exclusive: bool,
    /// `[sweep_gate].mode = "advisory"` (D-81): the train does not postpone or refuse on this state.
    /// The reasons are still computed, so the train log and `kads why --train` can say what enforce
    /// mode would have done.
    pub advisory: bool,
}

/// One sweep record as stored in kv.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SweepRecord {
    pub train: String,
    pub kind: String,
    pub status: String,
    pub started: String,
    pub at: String,
    /// The SUMMARY path the sweep writes, or empty when summaries are not checked.
    #[serde(default)]
    pub summary: String,
}

/// The train number of a fix base name: N of a trailing `train-<N>`, or -1.
pub fn train_number(base: &str) -> i64 {
    Regex::new(r"train-(\d+)$")
        .ok()
        .and_then(|re| re.captures(base).and_then(|c| c[1].parse::<i64>().ok()))
        .unwrap_or(-1)
}

/// The last path segment of a fix base (`050/m0-train-26` gives `m0-train-26`).
pub fn train_suffix(base: &str) -> &str {
    base.rsplit('/').next().unwrap_or(base)
}

/// True when the gate applies to this base.
pub fn active(cfg: &SweepGateCfg, base: &str) -> bool {
    cfg.enabled && train_number(base) >= cfg.activate_after_train
}

/// True when a unit is a Terra finding under the configured `item_filter`.
pub fn is_terra(cfg: &SweepGateCfg, u: &Unit) -> bool {
    // Parsed once per filter text, not once per unit (D-105): the dispatch world asks for every unit.
    ITEM_FILTER.with(|cell| {
        let mut cached = cell.borrow_mut();
        if cached.as_ref().is_none_or(|(text, _)| *text != cfg.item_filter) {
            *cached = Some((cfg.item_filter.clone(), Expr::parse(&cfg.item_filter).ok()));
        }
        cached.as_ref().and_then(|(_, e)| e.as_ref()).is_some_and(|e| e.eval_bool(&UnitCtx(u)))
    })
}

thread_local! {
    /// The last `item_filter` [`is_terra`] parsed, with its parse (None: it does not parse).
    static ITEM_FILTER: std::cell::RefCell<Option<(String, Option<Expr>)>> = const { std::cell::RefCell::new(None) };
}

/// The `unit.*` facts of one unit, for expressions outside dispatch. `lane.*` is missing here.
pub struct UnitCtx<'a>(pub &'a Unit);

impl ExprContext for UnitCtx<'_> {
    fn get(&self, path: &str) -> Option<Value> {
        let (root, rest) = path.split_once('.').unwrap_or((path, ""));
        if root != "unit" {
            return None;
        }
        let u = self.0;
        Some(match rest {
            "id" => Value::Str(u.id.clone()),
            "kind" => Value::Str(u.kind.as_str().to_string()),
            "status" => Value::Str(u.status.as_str().to_string()),
            "urgent" => Value::Bool(u.urgent),
            "ci" => Value::Bool(u.ci),
            "priority" => Value::Num(u.priority as f64),
            key => match u.data.get(key)? {
                Json::Bool(b) => Value::Bool(*b),
                Json::Number(n) => Value::Num(n.as_f64()?),
                Json::String(s) => Value::Str(s.clone()),
                _ => return None,
            },
        })
    }
}

/// Where a sweep of `kind` for this base writes its SUMMARY, when the config names one.
pub fn summary_path(cfg: &SweepGateCfg, base: &str, kind: &str) -> Option<PathBuf> {
    let template = cfg.summary.trim();
    (!template.is_empty())
        .then(|| PathBuf::from(template.replace("{train}", train_suffix(base)).replace("{kind}", kind)))
}

fn record_key(suffix: &str, kind: &str) -> String {
    format!("sweep.{suffix}.{kind}")
}

/// The stored record of one sweep kind for a base, if any.
pub fn sweep_record(store: &Store, base: &str, kind: &str) -> Result<Option<SweepRecord>> {
    match store.kv_get(&record_key(train_suffix(base), kind))? {
        Some(text) => Ok(Some(serde_json::from_str(&text).with_context(|| format!("sweep record {kind} is not JSON"))?)),
        None => Ok(None),
    }
}

/// The sweep of a base as the flow sees it (D-97): `running` when any kind runs, `failed` when any
/// kind failed, `complete` when every kind completed, else `none` (also `error`, which is due again).
pub fn phase(store: &Store, cfg: &SweepGateCfg, base: &str) -> String {
    let mut all_complete = !cfg.kinds.is_empty();
    let mut failed = false;
    for kind in &cfg.kinds {
        match sweep_record(store, base, kind).ok().flatten().map(|r| r.status) {
            Some(s) if s == "running" => return "running".into(),
            Some(s) if s == "failed" => failed = true,
            Some(s) if s == "complete" => {}
            _ => all_complete = false,
        }
    }
    if failed {
        "failed".into()
    } else if all_complete {
        "complete".into()
    } else {
        "none".into()
    }
}

/// Writes one sweep record. `status` must be one of [`SWEEP_STATUSES`].
/// kv key that names the process running a sweep while its record says `running`
/// (`sweepowner.<train>.<kind>`, the pid as text). Kept apart from the record so its shape is
/// unchanged; recovery reads it to release a sweep whose owner died (stream/observe).
pub fn owner_key(train: &str, kind: &str) -> String {
    format!("sweepowner.{train}.{kind}")
}

/// Every sweep record that says `running`, with the pid that owns it when one was written.
pub fn running_records(store: &Store) -> Result<Vec<(SweepRecord, Option<u32>)>> {
    let mut out = Vec::new();
    for (_, text) in store.kv_prefix("sweep.")? {
        let Ok(rec) = serde_json::from_str::<SweepRecord>(&text) else { continue };
        if rec.status != "running" {
            continue;
        }
        let owner = store.kv_get(&owner_key(&rec.train, &rec.kind))?.and_then(|t| t.trim().parse::<u32>().ok());
        out.push((rec, owner));
    }
    Ok(out)
}

/// Mark a `running` sweep record `error` (a crash is not a finished sweep, so the job runs it
/// again) and drop its owner key.
pub fn release_record(store: &Store, rec: &SweepRecord, now: DateTime<Utc>) -> Result<()> {
    let mut rec = rec.clone();
    rec.status = "error".into();
    rec.at = ts(now);
    write_record(store, &rec, now)?;
    store.kv_delete(&owner_key(&rec.train, &rec.kind))?;
    Ok(())
}

pub fn write_record(store: &Store, rec: &SweepRecord, now: DateTime<Utc>) -> Result<()> {
    if !SWEEP_STATUSES.contains(&rec.status.as_str()) {
        bail!("sweep status '{}' is not one of {}", rec.status, SWEEP_STATUSES.join(", "));
    }
    if rec.kind.is_empty() || !rec.kind.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        bail!("sweep kind '{}' must be letters, digits, '-' or '_'", rec.kind);
    }
    let key = record_key(&rec.train, &rec.kind);
    store.kv_set(&key, &serde_json::to_string(rec)?, now)?;
    Ok(())
}

/// Records a sweep outcome by hand (`kads train sweep`). The start and end times are both `now`.
pub fn record_manual(store: &Store, cfg: &SweepGateCfg, base: &str, kind: &str, status: &str, now: DateTime<Utc>) -> Result<()> {
    let rec = SweepRecord {
        train: train_suffix(base).to_string(),
        kind: kind.to_string(),
        status: status.to_string(),
        started: ts_precise(now),
        at: ts(now),
        summary: summary_path(cfg, base, kind).map(|p| p.display().to_string()).unwrap_or_default(),
    };
    write_record(store, &rec, now)
}

/// Runs one sweep command and records it, the way the Python `sweep_run` did. The `running` record is
/// written before the command starts. Exit 0 is `complete`, any other exit is `failed`, and a command
/// that cannot start or is killed by a signal is `error` (returned as an error: not a finished sweep).
pub fn sweep_run(
    store: &Store,
    cfg: &SweepGateCfg,
    base: &str,
    kind: &str,
    argv: &[String],
    now: DateTime<Utc>,
) -> Result<i32> {
    let Some((program, args)) = argv.split_first() else {
        bail!("sweep {kind}: no command given");
    };
    let mut rec = SweepRecord {
        train: train_suffix(base).to_string(),
        kind: kind.to_string(),
        status: "running".into(),
        started: ts_precise(now),
        at: ts(now),
        summary: summary_path(cfg, base, kind).map(|p| p.display().to_string()).unwrap_or_default(),
    };
    write_record(store, &rec, now)?;
    store.kv_set(&owner_key(&rec.train, &rec.kind), &std::process::id().to_string(), now)?;
    let finish = |store: &Store, rec: &mut SweepRecord, status: &str| -> Result<()> {
        rec.status = status.to_string();
        rec.at = ts(Utc::now());
        write_record(store, rec, Utc::now())?;
        store.kv_delete(&owner_key(&rec.train, &rec.kind))?;
        Ok(())
    };
    match Command::new(program).args(args).status() {
        Ok(st) => match st.code() {
            Some(0) => {
                finish(store, &mut rec, "complete")?;
                Ok(0)
            }
            Some(code) => {
                finish(store, &mut rec, "failed")?;
                Ok(code)
            }
            None => {
                finish(store, &mut rec, "error")?;
                Err(anyhow!("sweep {kind} was killed by a signal"))
            }
        },
        Err(e) => {
            finish(store, &mut rec, "error")?;
            Err(anyhow!("sweep {kind} did not start: {e}"))
        }
    }
}

/// What the `sweep` job should do now for one fix base (see [`next_sweep`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SweepPick {
    /// The gate is off, or not active for this base (before `activate_after_train`).
    Off,
    /// Run this kind with this argv (placeholders already filled in).
    Run { kind: String, argv: Vec<String> },
    /// Nothing to start; the reason is the job's summary.
    Nothing(String),
}

/// One sweep command with `{train}` (the base's last segment) and `{kind}` filled in each argument,
/// the same fill [`summary_path`] uses.
pub fn fill_command(argv: &[String], base: &str, kind: &str) -> Vec<String> {
    argv.iter().map(|a| fill(a, base, kind)).collect()
}

/// One template filled: `{base}` the full fix base name (`050/m0-train-35`, what the Python sweep
/// scripts take as `--train`), `{train}` its last segment, `{kind}` the sweep kind (D-91).
pub fn fill(text: &str, base: &str, kind: &str) -> String {
    text.replace("{base}", base).replace("{train}", train_suffix(base)).replace("{kind}", kind)
}

/// Records a `running` sweep record older than `[sweep_gate].stale_after` as `error` (D-91): the
/// process that ran it is gone (the supervisor died mid-sweep), so the kind is due again. The caller
/// must know no sweep of its own is running. Returns the kinds recovered.
pub fn recover_stale(store: &Store, cfg: &SweepGateCfg, base: &str, now: DateTime<Utc>) -> Result<Vec<String>> {
    let stale = kads_core::timeutil::parse_duration(&cfg.stale_after)
        .map_err(|e| anyhow!("sweep_gate stale_after: {e}"))?;
    let mut out = Vec::new();
    for kind in &cfg.kinds {
        let Some(mut rec) = sweep_record(store, base, kind)? else { continue };
        if rec.status != "running" {
            continue;
        }
        let started = DateTime::parse_from_rfc3339(&rec.started).map(|t| t.with_timezone(&Utc)).ok();
        if started.is_some_and(|t| now - t < stale) {
            continue;
        }
        rec.status = "error".into();
        rec.at = ts(now);
        write_record(store, &rec, now)?;
        out.push(kind.clone());
    }
    Ok(out)
}

/// Runs `[sweep_gate].preflight` for one kind. `Ok` when there is none or it exits 0; otherwise the
/// reason the sweep must not start now (its output, cut), and no record is written so the next run
/// of the job tries again.
pub fn preflight(cfg: &SweepGateCfg, base: &str, kind: &str) -> Result<(), String> {
    let argv = fill_command(&cfg.preflight, base, kind);
    let Some((program, args)) = argv.split_first() else { return Ok(()) };
    match Command::new(program).args(args).output() {
        Ok(out) if out.status.success() => Ok(()),
        Ok(out) => {
            let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
            let tail: String = text.trim().chars().rev().take(300).collect::<Vec<_>>().into_iter().rev().collect();
            Err(format!("preflight exited {}: {tail}", out.status.code().map_or("by signal".into(), |c| c.to_string())))
        }
        Err(e) => Err(format!("preflight did not start: {e}")),
    }
}

/// What [`ingest_findings`] did with one sweep's findings.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Ingested {
    pub rows: usize,
    pub queued: usize,
    pub duplicates: usize,
    pub rejected: usize,
    pub known: usize,
    /// Lines that are not JSON objects (each is recorded once as an event).
    pub unreadable: usize,
}

impl Ingested {
    pub fn line(&self) -> String {
        format!(
            "{} finding(s): {} queued, {} duplicate(s), {} refused, {} already in, {} unreadable line(s)",
            self.rows, self.queued, self.duplicates, self.rejected, self.known, self.unreadable
        )
    }
}

/// Takes one finished sweep's findings in through intake (D-89, D-91). The rows are those of the
/// `[sweep_gate].findings` files whose `report_evidence` names a file in the sweep's run folder (the
/// directory of its SUMMARY). Each becomes a bug unit with its cluster as id, tagged `terra` and
/// `sweep = {base, train, kind}`, and enters through intake with the source key `sweep:<cluster>`, so
/// a re-read is `known` and nothing is queued twice. A line that is not JSON is reported once.
pub fn ingest_findings(store: &Store, set: &ConfigSet, base: &str, kind: &str, now: DateTime<Utc>) -> Result<Ingested> {
    use kads_job::intake::{Admission, Intake, Source};
    let cfg = &set.policy.sweep_gate;
    let mut out = Ingested::default();
    let Some(run_dir) = summary_path(cfg, base, kind).and_then(|p| p.parent().map(Path::to_path_buf)) else {
        return Ok(out);
    };
    let prefix = format!("{}/", run_dir.display());
    let mut intake = Intake::new(set);
    for template in &cfg.findings {
        let path = PathBuf::from(fill(template, base, kind));
        let Ok(text) = std::fs::read_to_string(&path) else { continue };
        for (n, line) in text.lines().enumerate() {
            if line.trim().is_empty() {
                continue;
            }
            let row: Json = match serde_json::from_str::<Json>(line) {
                Ok(v @ Json::Object(_)) => v,
                _ => {
                    out.unreadable += 1;
                    let key = format!("sweep.unreadable.{}:{}", path.display(), n + 1);
                    if store.kv_get(&key)?.is_none() {
                        store.kv_set(&key, &ts(now), now)?;
                        store.append_event(
                            &kads_core::records::EventRecord::new(
                                kads_core::model::EventKind::Supervisor,
                                "intake",
                                format!("sweep findings: line {} of {} is not a JSON object; not taken in", n + 1, path.display()),
                            )
                            .at(now),
                        )?;
                    }
                    continue;
                }
            };
            let ours = row.get("report_evidence").and_then(Json::as_array).is_some_and(|ev| {
                ev.iter().filter_map(Json::as_str).any(|e| e.starts_with(&prefix))
            });
            if !ours {
                continue;
            }
            out.rows += 1;
            let unit = finding_unit(&row, base, kind, &path, n + 1, now);
            let key = format!("sweep:{}", unit.id);
            match intake.admit_new(store, unit, Source::Sweep, Some(&key), now)? {
                Admission::Queued { .. } => out.queued += 1,
                Admission::Duplicate { .. } => out.duplicates += 1,
                Admission::Rejected { .. } => out.rejected += 1,
                Admission::Known { .. } => out.known += 1,
            }
        }
    }
    Ok(out)
}

/// The bug unit for one sweep finding row (`sweep.py` `stage_triage` rows).
fn finding_unit(row: &Json, base: &str, kind: &str, file: &Path, line: usize, now: DateTime<Utc>) -> Unit {
    let s = |k: &str| row.get(k).and_then(Json::as_str).map(str::trim).filter(|v| !v.is_empty());
    let raw = s("cluster").or_else(|| s("finding_id")).map(str::to_string).unwrap_or_else(|| {
        format!("sweep-{}-{kind}-{}-{line}", train_suffix(base), file.file_stem().and_then(|x| x.to_str()).unwrap_or("findings"))
    });
    let id: String = raw.chars().map(|c| if c.is_ascii_alphanumeric() || "_.-".contains(c) { c } else { '-' }).collect();
    let title = s("title").unwrap_or("").to_string();
    let mut unit = Unit::new(id, kads_core::model::UnitKind::Bug, title, now);
    unit.urgent = row.get("urgent").and_then(Json::as_bool).unwrap_or(false);
    unit.file = s("file").map(str::to_string);
    unit.pct = match s("difficulty") {
        Some("easy") => Some(0.25),
        Some("hard") => Some(0.8),
        Some(_) => Some(0.5),
        None => None,
    };
    let mut data = row.clone();
    if let Some(map) = data.as_object_mut() {
        map.insert("terra".into(), Json::Bool(true));
        map.insert("sweep".into(), serde_json::json!({ "base": base, "train": train_suffix(base), "kind": kind }));
        map.insert("source".into(), Json::String(format!("{}:{line}", file.display())));
    }
    unit.data = data;
    unit
}

/// The sweep the `sweep` job should start for `base`, if any. A kind runs when it has a command in
/// `[sweep_gate].commands` and no record for this base, or only an `error` record (a crash or a
/// failed start is not a finished sweep). A `complete` or `failed` record is a finished sweep and is
/// not run again; a `running` record is never started over. The first kind in `kinds` order wins, so
/// a job run starts at most one sweep. Advisory mode runs sweeps too: advisory only means the result
/// blocks nothing. Reads only.
pub fn next_sweep(store: &Store, cfg: &SweepGateCfg, base: &str) -> Result<SweepPick> {
    if !active(cfg, base) {
        return Ok(SweepPick::Off);
    }
    let suffix = train_suffix(base);
    let mut running = Vec::new();
    for kind in &cfg.kinds {
        let Some(argv) = cfg.commands.get(kind) else { continue };
        match sweep_record(store, base, kind)?.map(|r| r.status) {
            // With no record, a SUMMARY already on disk means the sweep was done outside this job
            // (the gate's snapshot counts it as done too), so it is not run a second time.
            None if summary_path(cfg, base, kind).is_some_and(|p| p.exists()) => continue,
            None => {}
            Some(s) if s == "error" => {}
            Some(s) if s == "running" => {
                running.push(kind.clone());
                continue;
            }
            Some(_) => continue,
        }
        return Ok(SweepPick::Run { kind: kind.clone(), argv: fill_command(argv, base, kind) });
    }
    Ok(SweepPick::Nothing(if running.is_empty() {
        "nothing to sweep".to_string()
    } else {
        format!("sweep {} for {suffix} still running", running.join(", "))
    }))
}

/// Runs one picked sweep through [`sweep_run`] and returns the job's one-line summary
/// ("sweep buttons for m0-train-35: complete"). A sweep that ends in `error` is reported in the
/// summary, not returned as an error: its record already says `error`, and the next job run retries it.
pub fn run_picked(store: &Store, cfg: &SweepGateCfg, base: &str, kind: &str, argv: &[String], now: DateTime<Utc>) -> Result<String> {
    let suffix = train_suffix(base);
    Ok(match sweep_run(store, cfg, base, kind, argv, now) {
        Ok(0) => format!("sweep {kind} for {suffix}: complete"),
        Ok(code) => format!("sweep {kind} for {suffix}: failed (exit {code})"),
        Err(e) => {
            // sweep_run records `error` before it returns one, unless the `running` write itself failed.
            let recorded = sweep_record(store, base, kind)?.is_some_and(|r| r.status == "error");
            if !recorded {
                return Err(e);
            }
            format!("sweep {kind} for {suffix}: error ({e:#})")
        }
    })
}

/// The `sweep` job, start to finish in the calling thread: picks the next sweep for `base` and runs
/// it. Returns "gate off", "nothing to sweep", "... still running", or the run's summary.
pub fn sweep_job(store: &Store, cfg: &SweepGateCfg, base: &str, now: DateTime<Utc>) -> Result<String> {
    match next_sweep(store, cfg, base)? {
        SweepPick::Off => Ok("gate off".to_string()),
        SweepPick::Nothing(why) => Ok(why),
        SweepPick::Run { kind, argv } => run_picked(store, cfg, base, &kind, &argv, now),
    }
}

/// Accepted rows keyed by unit: the last accept verdict for each unit wins, as in the Python
/// ACCEPTED.tsv read.
fn accepted_by_unit(store: &Store) -> Result<BTreeMap<String, AcceptedRow>> {
    let mut out = BTreeMap::new();
    for row in store.accepted_rows()? {
        if row.verdict.is_accept() {
            out.insert(row.unit.clone(), row);
        }
    }
    Ok(out)
}

/// The Terra findings in the store, keyed by unit id.
fn terra_units(store: &Store, cfg: &SweepGateCfg) -> Result<BTreeMap<String, Unit>> {
    // Shared, not copied (D-105): only the Terra findings are cloned.
    Ok(store
        .units_shared()?
        .iter()
        .filter(|u| is_terra(cfg, u))
        .map(|u| (u.id.clone(), u.clone()))
        .collect())
}

/// A finding is covered when a duplicate (same non-empty title, file and line) has an accepted fix
/// that is not excluded. Anything that differs in title, file or line is not a sibling.
fn covered_by_sibling(
    id: &str,
    rows: &BTreeMap<String, Unit>,
    done: &BTreeMap<String, AcceptedRow>,
    excludes: &BTreeSet<String>,
) -> bool {
    let Some(item) = rows.get(id) else { return false };
    let key = location_key(item);
    if key.0.is_empty() || key.1.is_empty() {
        return false;
    }
    rows.iter().filter(|(other, _)| other.as_str() != id).any(|(other, row)| {
        location_key(row) == key && done.get(other).is_some_and(|r| !excludes.contains(&r.branch))
    })
}

/// (title, file, line) of a finding. Line is compared as its JSON text, so 1837 and "1837" differ.
fn location_key(u: &Unit) -> (String, String, String) {
    let file = u.data.get("file").and_then(Json::as_str).map(str::to_string).or_else(|| u.file.clone()).unwrap_or_default();
    let line = u.data.get("line").map(|v| v.to_string()).unwrap_or_default();
    (u.title.trim().to_string(), file, line)
}

/// Computes the gate's state for `base`. `excludes` are branches the train never merges.
pub fn snapshot(
    store: &Store,
    cfg: &SweepGateCfg,
    base: &str,
    excludes: &BTreeSet<String>,
    git: &dyn Containment,
) -> Result<Snapshot> {
    let mut out = Snapshot {
        enabled: active(cfg, base),
        base: base.to_string(),
        advisory: cfg.advisory(),
        ..Snapshot::default()
    };
    if !out.enabled {
        return Ok(out);
    }
    let rows = terra_units(store, cfg)?;
    let done = accepted_by_unit(store)?;
    let base_commit = git.resolve(base);
    for id in rows.keys() {
        let rec = done.get(id);
        if let Some(r) = rec {
            if !excludes.contains(&r.branch) && git.is_ancestor(&r.head, &base_commit) {
                continue;
            }
            if !excludes.contains(&r.branch) {
                out.required.push(Required { unit: id.clone(), branch: r.branch.clone(), commit: r.head.clone() });
                continue;
            }
        }
        if covered_by_sibling(id, &rows, &done, excludes) {
            continue;
        }
        out.open.push(id.clone());
    }
    for kind in &cfg.kinds {
        let summary = summary_path(cfg, base, kind);
        let has_summary = summary.as_ref().is_some_and(|p| p.exists());
        // qwen/terra_priority.py snapshot(): with no record, a SUMMARY on disk satisfies the kind and a
        // missing one waits. A record decides by its status below.
        let Some(rec) = sweep_record(store, base, kind)? else {
            if !has_summary {
                out.waiting.push(kind.clone());
            }
            continue;
        };
        // A failed sweep is done when its SUMMARY is newer than the run started: it ran and reported.
        let fresh = has_summary
            && summary.as_ref().is_some_and(|p| summary_newer_than(p, &rec.started));
        match rec.status.as_str() {
            "failed" if fresh => out.swept_failed.push(kind.clone()),
            "complete" if summary.is_none() || has_summary => {}
            // running, error, a failed run without a fresh SUMMARY, and complete without its SUMMARY wait.
            _ => out.waiting.push(kind.clone()),
        }
    }
    out.exclusive = !out.open.is_empty()
        || !out.required.is_empty()
        || !out.waiting.is_empty()
        || !out.swept_failed.is_empty();
    Ok(out)
}

fn summary_newer_than(path: &Path, started: &str) -> bool {
    let Ok(started) = DateTime::parse_from_rfc3339(started) else { return false };
    let Ok(meta) = std::fs::metadata(path) else { return false };
    let Ok(modified) = meta.modified() else { return false };
    DateTime::<Utc>::from(modified) >= started.with_timezone(&Utc)
}

/// The reason the next train must wait, or None. Waiting for sweeps is named before open findings.
pub fn gate_reason(s: &Snapshot) -> Option<String> {
    if !s.enabled {
        return None;
    }
    if !s.waiting.is_empty() {
        return Some(format!("Terra priority: waiting for completed {} sweeps", s.waiting.join(", ")));
    }
    if !s.open.is_empty() {
        let first: Vec<String> = s.open.iter().take(LIST_MAX).cloned().collect();
        return Some(format!(
            "Terra priority: {} findings still need accepted fixes: {}",
            s.open.len(),
            first.join(", ")
        ));
    }
    None
}

/// Picks the candidates a train may merge. Every required fix comes first, even past `maximum`;
/// the rest follow in their order, up to `maximum` in all. A required fix that is absent, or whose
/// accepted commit is not in the candidate's head, refuses the train.
pub fn select_candidates(
    s: &Snapshot,
    candidates: &[AcceptedRow],
    maximum: usize,
    git: &dyn Containment,
) -> Result<Vec<AcceptedRow>> {
    let (out, missing) = order_candidates(s, candidates, maximum, git);
    if !missing.is_empty() {
        bail!("Terra fixes are accepted but unavailable for this train: {}", missing.join(", "));
    }
    Ok(out)
}

/// [`select_candidates`] for an advisory gate (D-81): the same order, and a missing or wrong-commit
/// required fix becomes a note (what enforce mode would have refused) instead of a refusal.
pub fn select_candidates_advisory(
    s: &Snapshot,
    candidates: &[AcceptedRow],
    maximum: usize,
    git: &dyn Containment,
    notes: &mut Vec<String>,
) -> Vec<AcceptedRow> {
    let (out, missing) = order_candidates(s, candidates, maximum, git);
    if !missing.is_empty() {
        notes.push(format!(
            "sweep_gate (advisory): enforce would refuse this train: Terra fixes are accepted but unavailable: {}",
            missing.join(", ")
        ));
    }
    out
}

/// The ordering and the missing required fixes (sorted, de-duplicated) of a candidate list.
fn order_candidates(
    s: &Snapshot,
    candidates: &[AcceptedRow],
    maximum: usize,
    git: &dyn Containment,
) -> (Vec<AcceptedRow>, Vec<String>) {
    let required: BTreeSet<&str> = s.required.iter().map(|r| r.branch.as_str()).collect();
    let mut available: BTreeMap<&str, &AcceptedRow> = BTreeMap::new();
    for row in candidates {
        available.insert(row.branch.as_str(), row);
    }
    let mut missing: BTreeSet<String> =
        required.iter().filter(|b| !available.contains_key(*b)).map(|b| b.to_string()).collect();
    for r in &s.required {
        if let Some(candidate) = available.get(r.branch.as_str()) {
            let same = candidate.head.starts_with(&r.commit) || git.is_ancestor(&r.commit, &candidate.head);
            if !same {
                missing.insert(r.branch.clone());
            }
        }
    }
    let first: Vec<AcceptedRow> = candidates.iter().filter(|r| required.contains(r.branch.as_str())).cloned().collect();
    let rest: Vec<AcceptedRow> = candidates.iter().filter(|r| !required.contains(r.branch.as_str())).cloned().collect();
    let room = maximum.saturating_sub(first.len());
    let mut out = first;
    out.extend(rest.into_iter().take(room));
    (out, missing.into_iter().collect())
}

/// The reason a train must not be promoted with these merged branches, or None. The gate's own reason
/// comes first; then any required fix missing from the merged set.
pub fn merged_gate(s: &Snapshot, merged_branches: &[String]) -> Option<String> {
    if let Some(reason) = gate_reason(s) {
        return Some(reason);
    }
    let present: BTreeSet<&str> = merged_branches.iter().map(String::as_str).collect();
    let mut missing: Vec<String> =
        s.required.iter().filter(|r| !present.contains(r.branch.as_str())).map(|r| r.branch.clone()).collect();
    if missing.is_empty() {
        return None;
    }
    missing.sort();
    missing.dedup();
    Some(format!("Terra fixes missing or reverted on this train: {}", missing.join(", ")))
}

/// Whether dispatch must be exclusive for Terra right now (the `sweep_exclusive` signal). Reads the
/// store and git only; it changes nothing.
pub fn exclusive_for_dispatch(store: &Store, repo: &RepoFile, cfg: &SweepGateCfg, base: &str) -> Result<bool> {
    if !active(cfg, base) {
        return Ok(false);
    }
    let excludes = excluded_branches(repo)?;
    let git = GitContainment { repo: PathBuf::from(&repo.repo.path) };
    Ok(snapshot(store, cfg, base, &excludes, &git)?.exclusive)
}

/// The `sweep_exclusive` value dispatch reads for this store, or None when the gate is off. Reads only.
pub fn dispatch_signal(store: &Store, repo: &RepoFile, cfg: &SweepGateCfg) -> Result<Option<bool>> {
    if !cfg.enabled {
        return Ok(None);
    }
    let base = crate::train::current_fix_base(store, repo)?;
    Ok(Some(exclusive_for_dispatch(store, repo, cfg, &base)?))
}

/// [`World::load`] with the sweep signal set (D-60). Every dispatch view (a tick, `kads rank`, the
/// status snapshot, the MCP `why` tool) judges lanes on this world, so none of them shows a lane as
/// runnable while the tick refuses it. Reads only.
pub fn dispatch_world(set: &ConfigSet, store: &Store, now: DateTime<Utc>, resources: Resources) -> Result<World> {
    let mut w = World::load(store, now, resources)?;
    if let Some(on) = dispatch_signal(store, &set.repo, &set.policy.sweep_gate)? {
        w.signals.insert(SWEEP_EXCLUSIVE_SIGNAL.to_string(), on);
    }
    Ok(w)
}

/// The branches named by the train's exclude file.
pub fn excluded_branches(repo: &RepoFile) -> Result<BTreeSet<String>> {
    Ok(crate::train::read_list(Path::new(&repo.repo.path), &repo.train.exclude_file)?.into_iter().collect())
}

fn ts(t: DateTime<Utc>) -> String {
    t.to_rfc3339_opts(SecondsFormat::Millis, true)
}

/// The run's start stamp at full precision. The SUMMARY check compares a file's mtime with it
/// (`>=`, as qwen/terra_priority.py does with `st_mtime` against `time.time()`). A millisecond stamp
/// truncates the start, so a SUMMARY written in the same millisecond, before the run, counted as
/// fresh (test_failed_sweep_does_not_satisfy_gate failed once that way).
fn ts_precise(t: DateTime<Utc>) -> String {
    t.to_rfc3339_opts(SecondsFormat::Nanos, true)
}

#[cfg(test)]
mod d105_tests {
    use super::*;
    use kads_core::model::UnitKind;

    #[test]
    fn only_hex_commit_ids_are_kept_in_the_ancestry_memo() {
        assert!(is_commit_id("0123456789ab"));
        assert!(is_commit_id(&"a".repeat(40)));
        assert!(!is_commit_id("abc123"), "too short to be an id");
        assert!(!is_commit_id("050/m0-train-15"), "a ref can move");
        assert!(!is_commit_id("HEAD"));
    }

    #[test]
    fn is_terra_follows_a_changed_filter() {
        // The parse is cached by filter text: a new text is parsed again, not answered from the old.
        let mut u = Unit::new("T", UnitKind::Bug, "t", Utc::now());
        u.data = serde_json::json!({"cluster": "gui-menu"}).as_object().unwrap().clone().into_iter().collect();
        let gui = SweepGateCfg { item_filter: r#"unit.cluster starts_with "gui-""#.to_string(), ..SweepGateCfg::default() };
        let other = SweepGateCfg { item_filter: r#"unit.cluster == "audio""#.to_string(), ..SweepGateCfg::default() };
        let broken = SweepGateCfg { item_filter: "unit.cluster ==".to_string(), ..SweepGateCfg::default() };
        assert!(is_terra(&gui, &u));
        assert!(!is_terra(&other, &u));
        assert!(is_terra(&gui, &u));
        assert!(!is_terra(&broken, &u), "a filter that does not parse matches nothing");
    }
}
