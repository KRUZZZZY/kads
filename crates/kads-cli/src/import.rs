//! Import of the legacy Python pipeline's state (its `qwen/` directory) into the store.
//!
//! The source is read and never written. The import is idempotent: a sha256 over the imported
//! files is kept in `kv["import.fingerprint"]`, and an unchanged source is a no-op. Every write
//! happens in one transaction, followed by one `import` event.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::path::Path;

use anyhow::Result;
use chrono::{DateTime, Local, NaiveDateTime, SecondsFormat, TimeZone, Utc};
use kads_core::config::ConfigSet;
use kads_core::model::{BlockKind, EventKind, PacketVerdict, UnitKind, UnitStatus, Verdict};
use kads_core::records::{AcceptedRow, AccountBlock, EventRecord, QuotaSample, ResumeRef, Unit};
use kads_quota::probe::parse_probe_json;
use kads_store::{RepairRecord, Store, REPAIR_PENDING, REPAIR_PROMOTED, REPAIR_SUPERSEDED};
use kads_train::versions::{self, Identity, LedgerImport as VersionsOutcome, VersionRow};
use rusqlite::{params, Transaction, TransactionBehavior};
use serde::Serialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::ctx::Ctx;

/// `kv` key holding the fingerprint of the last completed import.
pub const FINGERPRINT_KEY: &str = "import.fingerprint";

const ACCOUNTS: [&str; 2] = ["personal", "work"];

const BUG_INVENTORY: &str = "BUG-INVENTORY.jsonl";
const FEATURE_INVENTORY: &str = "FEATURE-INVENTORY.jsonl";
const CLAUDE_QUEUE: &str = "CLAUDE-QUEUE.jsonl";
const BUG_ESCALATIONS: &str = "BUG-ESCALATIONS.json";
const ESCALATIONS: &str = "ESCALATIONS.json";
const LANES_FILE: &str = "LANES.json";
const LADDER_FILE: &str = "FEATURE-LADDER.json";
/// Percentile maps (unit id to pct in [0, 1]). `BUG-RANK-DIRECT.json` wins over `BUG-RANK.json`
/// per id. Both are read for bug units only.
const BUG_RANK: &str = "BUG-RANK.json";
const BUG_RANK_DIRECT: &str = "BUG-RANK-DIRECT.json";
/// Feature difficulty: `{"tasks": {<id>: {"pct": ..}}}`. Read for feature units only.
const TASK_DIFFICULTY: &str = "TASK-DIFFICULTY.json";

/// Whole files read as data. A missing one is skipped and listed in the report.
const DATA_FILES: [&str; 9] = [
    BUG_INVENTORY,
    FEATURE_INVENTORY,
    CLAUDE_QUEUE,
    "ACCEPTED.tsv",
    "FEATURES-ACCEPTED.tsv",
    "CI-ACCEPTED.tsv",
    BUG_ESCALATIONS,
    ESCALATIONS,
    "FIX-BASE",
];

/// Presence flags. Each present one becomes `kv["legacy.flag.<NAME>"] = "present"`.
const FLAGS: [&str; 12] = [
    "BUGS-HOLD",
    "FEATURES-ON",
    "PATROL-HOLD",
    "PATROL-DISABLED",
    "LUNA-HOLD",
    "LUNA-FIX-URGENT-ONLY",
    "QWEN-PAUSED",
    "AUTOPILOT-OFF",
    "STOP",
    "STOP-FIX",
    "STOP-QA",
    "WORKFLOW-MAINTENANCE",
];

/// The version ledger (`train.versions`) and the repair queue (`repairs`) of the Python train. Read
/// as data, outside the main fingerprint: each has its own write rule (see [`import_ledgers`]).
const TRAIN_VERSIONS: &str = "TRAIN-VERSIONS.json";
const SOL_REPAIRS: &str = "merge/SOL-REPAIRS.json";

/// Account block files. The bare name is the personal account; `<NAME>.<acct>` is any account.
const BLOCK_FILES: [(&str, BlockKind); 3] = [
    ("CLAUDE-LIMIT-UNTIL", BlockKind::Limit),
    ("CLAUDE-BRAKE-UNTIL", BlockKind::Brake),
    ("CLAUDE-INFRA-UNTIL", BlockKind::Infra),
];

static NULL: Value = Value::Null;

/// What an import did, or would do under `dry_run`. Printed by the CLI and stored in the
/// `import` event.
#[derive(Debug, Clone, Default, Serialize)]
pub struct ImportReport {
    pub source: String,
    pub dry_run: bool,
    /// False when the source fingerprint matches the stored one: nothing is read into the plan
    /// and nothing is written.
    pub changed: bool,
    pub fingerprint: String,
    pub units: usize,
    /// Rows contributed per source file (or per directory for `state`, `rework`, `issues`).
    pub units_by_source: BTreeMap<String, usize>,
    pub units_by_status: BTreeMap<String, usize>,
    /// Units already present whose status an accepted row moved to Accepted.
    pub promoted_by_accepted_row: usize,
    /// Units named only in an accepted row, created as Accepted.
    pub created_from_accepted_row: usize,
    /// Raw `queue_status` of every bug or feature row, with the row count (`(missing)` when
    /// the field is absent).
    pub status_by_legacy_queue_status: BTreeMap<String, usize>,
    pub accepted_added: usize,
    pub accepted_skipped_existing: usize,
    pub samples_added: usize,
    pub samples_skipped_existing: usize,
    pub blocks_set: usize,
    pub flags_set: usize,
    pub flags_cleared: usize,
    pub escalations_applied: usize,
    pub ledger_events: usize,
    pub checkpoints: usize,
    pub holds: usize,
    pub unmapped_deps: usize,
    /// Bug units with no pct that took one from BUG-RANK-DIRECT.json or BUG-RANK.json.
    pub bug_pct_from_rank: usize,
    /// Feature units with no pct that took one from TASK-DIFFICULTY.json, before the D-18 step.
    pub pct_from_task_difficulty: usize,
    /// Feature units that had no tier and got one from their percentile (D-18).
    pub tier_from_pct: usize,
    /// Feature units with no tier and no usable percentile (missing, or outside [0, 1]). They
    /// stay untiered and no lane takes them until a human or an escalation sets a tier.
    pub untiered_no_pct: usize,
    /// The version ledger and the repair queue (see [`import_ledgers`]). Written even when the main
    /// fingerprint is unchanged.
    pub ledgers: LedgerReport,
    pub skipped: Vec<Skipped>,
}

/// What the ledger import did. `versions` is `written`, `kept` (the store already held history),
/// `refused` (the legacy history did not chain), `skipped` (the file did not parse) or `absent`.
#[derive(Debug, Clone, Default, Serialize)]
pub struct LedgerReport {
    pub versions: String,
    /// Rows the legacy history holds (its seed row included), whatever was written.
    pub version_rows: usize,
    /// Display version of the newest legacy row (or of the stored newest row when kept).
    pub current_version: Option<String>,
    pub repairs_read: usize,
    pub repairs_added: usize,
    /// Repair rows whose id the store already held; they are left as they are.
    pub repairs_present: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct Skipped {
    pub file: String,
    pub reason: String,
}

impl ImportReport {
    fn skip(&mut self, file: impl Into<String>, reason: impl Into<String>) {
        self.skipped.push(Skipped {
            file: file.into(),
            reason: reason.into(),
        });
    }
}

/// Every imported file, read once. Keys are paths relative to the source root.
struct Source {
    files: BTreeMap<String, Vec<u8>>,
    /// Modification time of each whole data file, when the file system gives one. Used as the
    /// legacy time of accepted rows that no state record dates. Not part of the fingerprint.
    mtimes: BTreeMap<String, DateTime<Utc>>,
}

impl Source {
    fn read(root: &Path, report: &mut ImportReport) -> Source {
        let mut files = BTreeMap::new();
        let mut mtimes = BTreeMap::new();
        for name in DATA_FILES {
            match fs::read(root.join(name)) {
                Ok(bytes) => {
                    files.insert(name.to_string(), bytes);
                    if let Ok(t) = fs::metadata(root.join(name)).and_then(|m| m.modified()) {
                        mtimes.insert(name.to_string(), DateTime::<Utc>::from(t));
                    }
                }
                Err(e) => report.skip(name, format!("missing or unreadable: {e}")),
            }
        }
        for dir in ["state", "rework", "issues"] {
            match fs::read_dir(root.join(dir)) {
                Ok(entries) => {
                    for entry in entries.flatten() {
                        let path = entry.path();
                        let name = entry.file_name().to_string_lossy().into_owned();
                        if !name.ends_with(".json") || !path.is_file() {
                            continue;
                        }
                        let key = format!("{dir}/{name}");
                        match fs::read(&path) {
                            Ok(bytes) => {
                                files.insert(key, bytes);
                            }
                            Err(e) => report.skip(key, format!("unreadable: {e}")),
                        }
                    }
                }
                Err(e) => report.skip(dir, format!("missing or unreadable: {e}")),
            }
        }
        // Optional files: absence is normal and is not reported.
        for name in optional_names() {
            if let Ok(bytes) = fs::read(root.join(&name)) {
                files.insert(name, bytes);
            }
        }
        Source { files, mtimes }
    }

    fn mtime(&self, name: &str) -> Option<DateTime<Utc>> {
        self.mtimes.get(name).copied()
    }

    fn text(&self, name: &str) -> Option<String> {
        self.files
            .get(name)
            .map(|b| String::from_utf8_lossy(b).into_owned())
    }

    fn has(&self, name: &str) -> bool {
        self.files.contains_key(name)
    }

    fn prefixed(&self, prefix: &'static str) -> impl Iterator<Item = (&str, &[u8])> + '_ {
        self.files
            .iter()
            .filter(move |(k, _)| k.starts_with(prefix))
            .map(|(k, v)| (k.as_str(), v.as_slice()))
    }
}

/// Names read only for their presence or content: quota probes, account blocks, flags.
fn optional_names() -> Vec<String> {
    let mut out = Vec::new();
    for acct in ACCOUNTS {
        out.push(format!("CLAUDE-USAGE.{acct}.json"));
    }
    for (base, _) in BLOCK_FILES {
        for (file, _, _) in block_files_for(base) {
            out.push(file);
        }
    }
    out.extend(FLAGS.iter().map(|f| f.to_string()));
    out.push(LANES_FILE.to_string());
    out.push(LADDER_FILE.to_string());
    out.push(BUG_RANK.to_string());
    out.push(BUG_RANK_DIRECT.to_string());
    out.push(TASK_DIFFICULTY.to_string());
    out
}

/// (file name, account, kind) for every candidate block file of one kind.
fn block_files_for(base: &str) -> Vec<(String, &'static str, BlockKind)> {
    let kind = BLOCK_FILES
        .iter()
        .find(|(b, _)| *b == base)
        .map_or(BlockKind::Manual, |(_, k)| *k);
    let mut out = vec![(base.to_string(), "personal", kind)];
    for acct in ACCOUNTS {
        out.push((format!("{base}.{acct}"), acct, kind));
    }
    out
}

fn block_files() -> Vec<(String, &'static str, BlockKind)> {
    BLOCK_FILES
        .iter()
        .flat_map(|(base, _)| block_files_for(base))
        .collect()
}

/// Fingerprint over every imported file name and its bytes, in sorted order.
fn fingerprint(files: &BTreeMap<String, Vec<u8>>) -> String {
    let mut h = Sha256::new();
    for (name, bytes) in files {
        h.update(name.as_bytes());
        h.update([0u8]);
        h.update((bytes.len() as u64).to_le_bytes());
        h.update(bytes);
    }
    format!("{:x}", h.finalize())
}

/// Parsed rows that will become units, accepted rows, samples, blocks, flags and ledger rows.
#[derive(Default)]
struct Plan {
    units: BTreeMap<String, Unit>,
    accepted: Vec<AcceptedRow>,
    samples: Vec<QuotaSample>,
    blocks: Vec<AccountBlock>,
    kv_set: Vec<(String, String)>,
    kv_delete: Vec<String>,
    ledger: Vec<LedgerRow>,
    /// (issue, at, json)
    checkpoints: Vec<(String, String, String)>,
    /// (issue, at, status, reason)
    holds: Vec<(String, String, String, String)>,
}

struct LedgerRow {
    issue: String,
    kind: String,
    alias: String,
    at: String,
    model: Option<String>,
    run_dir: Option<String>,
    state: String,
    historical: bool,
    cancelled: bool,
    minutes: Option<f64>,
    session_group: Option<String>,
    data: String,
}

/// Import the legacy directory at `src` into `store`.
///
/// Returns the report. With `dry_run` nothing is written, but the report is computed as a real
/// run would compute it. When the source fingerprint equals the stored one, the report has
/// `changed == false` and no counts: nothing was read into the plan.
pub fn import_legacy(
    store: &mut Store,
    src: &Path,
    now: DateTime<Utc>,
    dry_run: bool,
) -> Result<ImportReport> {
    let mut report = ImportReport {
        source: src.display().to_string(),
        dry_run,
        ..ImportReport::default()
    };
    let source = Source::read(src, &mut report);
    report.fingerprint = fingerprint(&source.files);
    report.ledgers = import_ledgers(store, src, now, dry_run, &mut report)?;
    let stored = store.kv_get(FINGERPRINT_KEY)?;
    report.changed = stored.as_deref() != Some(report.fingerprint.as_str());
    if !report.changed {
        return Ok(report);
    }
    let plan = build_plan(store, &source, now, &mut report)?;
    if !dry_run {
        apply(store, &plan, now, &report)?;
    }
    Ok(report)
}

/// What [`import_new`] did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ImportNew {
    /// Units the legacy directory has and the store did not.
    pub added: usize,
    /// Feature units the store held as `waiting` that the legacy directory now shows ready.
    pub readied: usize,
    /// False when the legacy files are unchanged since the last pass (nothing was read further).
    pub changed: bool,
    /// New units intake kept as duplicates of a unit the store has (D-89).
    pub duplicates: usize,
    /// New units intake refused (D-89).
    pub rejected: usize,
    /// Legacy rows the plan could not read (each listed in one `import` event).
    pub skipped: usize,
}

/// The policy intake reads when the caller has no configuration (defaults: rules, no Clef).
static NO_POLICY: std::sync::LazyLock<kads_core::config::policy::PolicyFile> =
    std::sync::LazyLock::new(kads_core::config::policy::PolicyFile::default);

/// The bridge for newly prepared work (D-84): read the legacy directory and take in only what KADS
/// does not own yet. A unit the store does not have is added as the import would add it. A feature the
/// store still holds as `waiting`, with no lane and no session of its own, becomes what the legacy
/// directory now says when that is `queued` (its task packet was prepared, or its dependency landed).
/// Every other unit is left exactly as it is: once KADS has dispatched a unit, the legacy state of
/// that unit is history. No ledger, quota sample, flag, block or kv value is written.
pub fn import_new(store: &mut Store, src: &Path, now: DateTime<Utc>, cfg: Option<&ConfigSet>) -> Result<ImportNew> {
    const KEY: &str = "import_new.fingerprint";
    let mut report = ImportReport { source: src.display().to_string(), ..ImportReport::default() };
    let source = Source::read(src, &mut report);
    let fingerprint = fingerprint(&source.files);
    if store.kv_get(KEY)?.as_deref() == Some(fingerprint.as_str()) {
        return Ok(ImportNew::default());
    }
    let plan = build_plan(store, &source, now, &mut report)?;
    let mut out = ImportNew { changed: true, ..ImportNew::default() };
    let mut intake = match cfg {
        Some(cfg) => kads_job::intake::Intake::new(cfg),
        None => kads_job::intake::Intake::with_judge(&NO_POLICY, Box::new(kads_job::intake::NoJudge)),
    };
    for unit in plan.units.values() {
        match store.get_unit(&unit.id)? {
            // D-89: a new legacy task passes intake: a duplicate of a unit KADS already has is kept
            // dropped and linked, never queued twice.
            None => match intake.admit(store, unit.clone(), kads_job::intake::Source::Import, None, now)? {
                kads_job::intake::Admission::Duplicate { .. } => out.duplicates += 1,
                kads_job::intake::Admission::Rejected { .. } => out.rejected += 1,
                _ => out.added += 1,
            },
            Some(current)
                if current.kind == UnitKind::Feature
                    && current.status == UnitStatus::Waiting
                    && current.lane.is_none()
                    && unit.status == UnitStatus::Queued =>
            {
                store.upsert_unit(unit)?;
                out.readied += 1;
            }
            Some(_) => {}
        }
    }
    // D-89: a legacy row that could not be read is never lost silently: one event per changed source
    // lists every row the plan skipped, with its reason.
    // A legacy file that is absent is not a row; only rows (and unreadable files) count.
    let skipped: Vec<&Skipped> = report.skipped.iter().filter(|s| !s.reason.starts_with("missing or unreadable")).collect();
    out.skipped = skipped.len();
    if let Some(first) = skipped.first() {
        store.append_event(
            &EventRecord::new(
                EventKind::Import,
                "import-new",
                format!(
                    "import-new: {} legacy row(s) not taken in (first: {}: {})",
                    skipped.len(),
                    first.file,
                    first.reason
                ),
            )
            .at(now)
            .data(serde_json::to_value(&skipped)?),
        )?;
    }
    store.kv_set(KEY, &fingerprint, now)?;
    Ok(out)
}

fn build_plan(
    store: &Store,
    src: &Source,
    now: DateTime<Utc>,
    report: &mut ImportReport,
) -> Result<Plan> {
    let mut plan = Plan::default();

    for (_, row) in jsonl(src, BUG_INVENTORY, report) {
        bug_row(&mut plan, &row, now, report);
    }

    let features = jsonl(src, FEATURE_INVENTORY, report);
    let queue = jsonl(src, CLAUDE_QUEUE, report);
    let index = FeatureIndex::new(features.iter().chain(queue.iter()).map(|(_, r)| r));
    for (_, row) in &features {
        feature_row(&mut plan, row, now, &index, report, FEATURE_INVENTORY);
    }
    // The ready rows win over the inventory for tier, pct and round_base.
    for (_, row) in &queue {
        feature_row(&mut plan, row, now, &index, report, CLAUDE_QUEUE);
    }

    let lanes = feature_lanes(src, report);
    state_records(src, now, &lanes, &mut plan, report);
    rework_records(src, now, &lanes, &mut plan, report);
    escalations(src, &mut plan, report);
    issues(src, now, &mut plan, report);
    accepted_ledgers(store, src, &mut plan, report)?;
    quota_samples(store, src, now, &mut plan, report)?;
    flags_and_blocks(store, src, now, &mut plan, report)?;
    bug_rank_pct(src, &mut plan, report);
    task_difficulty_pct(src, &mut plan, report);
    tier_from_pct(src, &mut plan, report);

    report.units = plan.units.len();
    report.accepted_added = plan.accepted.len();
    report.samples_added = plan.samples.len();
    report.blocks_set = plan.blocks.len();
    report.ledger_events = plan.ledger.len();
    report.checkpoints = plan.checkpoints.len();
    report.holds = plan.holds.len();
    for unit in plan.units.values() {
        bump(&mut report.units_by_status, unit.status.as_str());
    }
    Ok(plan)
}

fn apply(store: &Store, plan: &Plan, now: DateTime<Utc>, report: &ImportReport) -> Result<()> {
    let tx = Transaction::new_unchecked(store.conn(), TransactionBehavior::Immediate)?;
    for unit in plan.units.values() {
        store.upsert_unit(unit)?;
    }
    for row in &plan.accepted {
        store.add_accepted(row)?;
    }
    for q in &plan.samples {
        store.insert_sample(q)?;
    }
    for block in &plan.blocks {
        store.set_block(block)?;
    }
    for (key, value) in &plan.kv_set {
        store.kv_set(key, value, now)?;
    }
    for key in &plan.kv_delete {
        store.kv_delete(key)?;
    }
    for e in &plan.ledger {
        store.conn().execute(
            "INSERT INTO ledger_events (issue, kind, alias, at, model, run_dir, state, historical, \
             cancelled, minutes, session_group, data) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)",
            params![
                e.issue,
                e.kind,
                e.alias,
                e.at,
                e.model,
                e.run_dir,
                e.state,
                e.historical,
                e.cancelled,
                e.minutes,
                e.session_group,
                e.data
            ],
        )?;
    }
    for (issue, at, json) in &plan.checkpoints {
        store.conn().execute(
            "INSERT INTO checkpoints (issue, at, json) VALUES (?1,?2,?3)",
            params![issue, at, json],
        )?;
    }
    for (issue, at, status, reason) in &plan.holds {
        store.conn().execute(
            "INSERT INTO holds (issue, at, status, reason) VALUES (?1,?2,?3,?4)",
            params![issue, at, status, reason],
        )?;
    }
    store.kv_set(FINGERPRINT_KEY, &report.fingerprint, now)?;
    let summary = format!(
        "legacy import: {} units, {} accepted rows, {} quota samples, {} blocks, {} ledger events",
        report.units,
        report.accepted_added,
        report.samples_added,
        report.blocks_set,
        report.ledger_events
    );
    store.append_event(
        &EventRecord::new(EventKind::Import, "import-legacy", summary)
            .at(now)
            .data(serde_json::to_value(report)?),
    )?;
    tx.commit()?;
    Ok(())
}

// ----- version ledger and repair queue ----------------------------------------------------

/// Imports `TRAIN-VERSIONS.json` and `merge/SOL-REPAIRS.json` when present. Each is read once and
/// written under its own rule, not under the main fingerprint, so a re-run never repeats the main
/// import's writes:
///
/// - The version ledger is seeded only while the store holds no history. Its legacy seed row comes
///   from the file's `baseline` and `baseline_sha`; the history rows follow with their own words.
/// - A repair row is inserted only when its id is new. Stored rows are never changed, because the
///   store may have moved them on (a promotion, a supersession) since the legacy file was written.
///
/// A file that fails to parse is skipped with its reason and writes nothing. A dry run computes the
/// same report and writes nothing.
fn import_ledgers(
    store: &mut Store,
    src: &Path,
    now: DateTime<Utc>,
    dry_run: bool,
    report: &mut ImportReport,
) -> Result<LedgerReport> {
    let mut out = LedgerReport { versions: "absent".into(), ..LedgerReport::default() };
    if let Some(parsed) = legacy_json(&src.join(TRAIN_VERSIONS)) {
        match parsed.and_then(|v| legacy_versions(&v)) {
            Ok(rows) => {
                out.version_rows = rows.len();
                match versions::import(store, rows, now, dry_run) {
                    Ok(VersionsOutcome::Written { current, .. }) => {
                        out.versions = "written".into();
                        out.current_version = Some(current);
                    }
                    Ok(VersionsOutcome::Kept { current, .. }) => {
                        out.versions = "kept".into();
                        out.current_version = Some(current);
                    }
                    Err(refusal) => {
                        out.versions = "refused".into();
                        report.skip(TRAIN_VERSIONS, format!("{refusal:#}"));
                    }
                }
            }
            Err(reason) => {
                out.versions = "skipped".into();
                report.skip(TRAIN_VERSIONS, reason);
            }
        }
    }
    if let Some(parsed) = legacy_json(&src.join(SOL_REPAIRS)) {
        match parsed.and_then(|v| legacy_repairs(&v)) {
            Ok(rows) => {
                out.repairs_read = rows.len();
                if dry_run {
                    for row in &rows {
                        if store.repair(&row.id)?.is_some() {
                            out.repairs_present += 1;
                        } else {
                            out.repairs_added += 1;
                        }
                    }
                } else {
                    let (added, present) = store.import_repairs(&rows)?;
                    out.repairs_added = added;
                    out.repairs_present = present;
                }
            }
            Err(reason) => report.skip(SOL_REPAIRS, reason),
        }
    }
    let changed = out.versions == "written" || out.repairs_added > 0;
    if changed && !dry_run {
        let summary = format!(
            "legacy ledgers: version ledger {} ({} rows), {} repair rows added ({} already present)",
            out.versions, out.version_rows, out.repairs_added, out.repairs_present
        );
        store.append_event(
            &EventRecord::new(EventKind::Import, "import-legacy", summary).at(now).data(serde_json::to_value(&out)?),
        )?;
    }
    Ok(out)
}

/// The parsed file, or None when it is absent. A file that exists but does not parse is an error.
fn legacy_json(path: &Path) -> Option<Result<Value, String>> {
    match fs::read(path) {
        Ok(bytes) => Some(serde_json::from_slice(&bytes).map_err(|e| format!("not JSON: {e}"))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => Some(Err(format!("unreadable: {e}"))),
    }
}

/// `(milestone "M.m", feature train, revision)` words of a legacy row, checked against its own
/// display words. A row whose words disagree is refused: the chain of versions depends on them.
fn legacy_identity(v: &Value) -> Result<Identity, String> {
    let text = |k: &str| s(v, k).map(str::to_string).ok_or_else(|| format!("version row has no {k}"));
    let number = |k: &str| {
        v.get(k)
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok())
            .ok_or_else(|| format!("version row has no {k}"))
    };
    let id = Identity {
        milestone: text("milestone")?,
        feature_train: number("feature_train")?,
        revision: number("revision")?,
        stage: text("stage")?,
        display_version: text("display_version")?,
        version: text("version")?,
        train_label: text("train_label")?,
    };
    let (major, minor) = id
        .milestone
        .split_once('.')
        .and_then(|(a, b)| Some((a.parse::<u32>().ok()?, b.parse::<u32>().ok()?)))
        .ok_or_else(|| format!("milestone {} is not M.m", id.milestone))?;
    let expect = versions::identity((major, minor), id.feature_train, id.revision, &id.stage);
    if expect != id {
        return Err(format!("version words of {} disagree with its feature train and revision", id.display_version));
    }
    Ok(id)
}

/// The version ledger rows of `TRAIN-VERSIONS.json`: a seed row for the file's `baseline` (feature
/// train 0, revision 0), then one row per history entry, in order.
fn legacy_versions(v: &Value) -> Result<Vec<VersionRow>, String> {
    let milestone = v
        .get("milestone")
        .and_then(Value::as_array)
        .filter(|m| m.len() == 2)
        .and_then(|m| Some((u32::try_from(m[0].as_u64()?).ok()?, u32::try_from(m[1].as_u64()?).ok()?)))
        .ok_or("milestone must be [major, minor]")?;
    let stage = s(v, "stage").ok_or("stage is missing")?;
    let baseline = s(v, "baseline").ok_or("baseline is missing")?;
    let baseline_sha = s(v, "baseline_sha").ok_or("baseline_sha is missing")?;
    let mut rows = vec![VersionRow {
        id: versions::identity(milestone, 0, 0, stage),
        train: baseline.to_string(),
        base: "seed".into(),
        sha: baseline_sha.to_string(),
        kind: "seed".into(),
        feature_items: Vec::new(),
        evidence: None,
        feature_merge_evidence: None,
    }];
    let history = v.get("history").and_then(Value::as_array).ok_or("history must be a list")?;
    for entry in history {
        let train = s(entry, "train").ok_or("history row has no train")?;
        let keep = |k: &str| entry.get(k).filter(|x| !x.is_null()).cloned();
        rows.push(VersionRow {
            id: legacy_identity(entry).map_err(|e| format!("{train}: {e}"))?,
            train: train.to_string(),
            base: s(entry, "base").ok_or_else(|| format!("{train}: no base"))?.to_string(),
            sha: s(entry, "sha").ok_or_else(|| format!("{train}: no sha"))?.to_string(),
            kind: s(entry, "kind").ok_or_else(|| format!("{train}: no kind"))?.to_string(),
            feature_items: entry
                .get("feature_items")
                .and_then(Value::as_array)
                .map(|items| items.iter().filter_map(Value::as_str).map(str::to_string).collect())
                .unwrap_or_default(),
            evidence: keep("evidence"),
            feature_merge_evidence: keep("feature_merge_evidence"),
        });
    }
    Ok(rows)
}

/// The repair rows of `merge/SOL-REPAIRS.json`, a list. The legacy `source` field and the base
/// name are not kept (the Python queue never recorded a base name, so `base_name` is empty).
/// `supersedes` is the reverse of each row's `superseded_by`.
fn legacy_repairs(v: &Value) -> Result<Vec<RepairRecord>, String> {
    let list = v.as_array().ok_or("SOL-REPAIRS.json must be a list of repair rows")?;
    let mut supersedes: std::collections::BTreeMap<String, Vec<String>> = BTreeMap::new();
    for row in list {
        if let (Some(id), Some(by)) = (s(row, "id"), s(row, "superseded_by")) {
            supersedes.entry(by.to_string()).or_default().push(id.to_string());
        }
    }
    list.iter()
        .map(|row| {
            let id = s(row, "id").ok_or("repair row has no id")?;
            let text = |k: &str| s(row, k).map(str::to_string).ok_or_else(|| format!("repair {id} has no {k}"));
            let status = text("status")?;
            let status = match status.as_str() {
                "pending" => REPAIR_PENDING,
                "promoted" => REPAIR_PROMOTED,
                "superseded" => REPAIR_SUPERSEDED,
                other => return Err(format!("repair {id} has status '{other}'")),
            };
            let at = parse_ts(&text("at")?).ok_or_else(|| format!("repair {id} has an unreadable time"))?;
            let paths = row
                .get("paths")
                .and_then(Value::as_array)
                .ok_or_else(|| format!("repair {id} has no paths"))?
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect();
            Ok(RepairRecord {
                id: id.to_string(),
                base: text("base")?,
                base_name: String::new(),
                train: text("train")?,
                source_head: text("source_head")?,
                commit: text("commit")?,
                branch: text("branch")?,
                worktree: text("worktree")?,
                summary: text("summary")?,
                paths,
                checks: row.get("checks").cloned().unwrap_or_else(|| json!([])),
                status: status.to_string(),
                supersedes: supersedes.remove(id).unwrap_or_default(),
                superseded_by: s(row, "superseded_by").map(str::to_string),
                promoted_train: s(row, "promoted_train").map(str::to_string),
                created: at,
                updated: at,
            })
        })
        .collect()
}

// ----- row helpers ------------------------------------------------------------------------

fn s<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str).filter(|x| !x.is_empty())
}

fn sub<'a>(v: &'a Value, key: &str) -> &'a Value {
    v.get(key).unwrap_or(&NULL)
}

/// An id given as a string or a number (`cluster` is numeric in some legacy records).
fn id_of(v: &Value, key: &str) -> Option<String> {
    match v.get(key)? {
        Value::String(x) if !x.is_empty() => Some(x.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn f(v: &Value, key: &str) -> Option<f64> {
    v.get(key).and_then(Value::as_f64)
}

fn b(v: &Value, key: &str) -> bool {
    v.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn u32_of(v: &Value, key: &str) -> Option<u32> {
    v.get(key)
        .and_then(Value::as_u64)
        .and_then(|x| u32::try_from(x).ok())
}

fn bump(map: &mut BTreeMap<String, usize>, key: &str) {
    *map.entry(key.to_string()).or_insert(0) += 1;
}

/// `P<n>` is `n * 20` (P0 = 0, P1 = 20, P2 = 40, P3 = 60). A number is kept. Anything else
/// is the default, 50.
fn priority_of(v: Option<&Value>) -> i64 {
    match v {
        Some(Value::Number(n)) => n.as_i64().unwrap_or(50),
        Some(Value::String(text)) => {
            let t = text.trim();
            t.strip_prefix('P')
                .or_else(|| t.strip_prefix('p'))
                .filter(|d| !d.is_empty() && d.bytes().all(|c| c.is_ascii_digit()))
                .and_then(|d| d.parse::<i64>().ok())
                .and_then(|n| n.checked_mul(20))
                .unwrap_or(50)
        }
        _ => 50,
    }
}

/// The raw `queue_status`, counted per value for the report.
fn count_queue_status(report: &mut ImportReport, raw: Option<&str>) {
    bump(
        &mut report.status_by_legacy_queue_status,
        raw.map_or("(missing)", str::trim),
    );
}

fn set_data(u: &mut Unit, key: &str, value: Value) {
    if !u.data.is_object() {
        u.data = json!({});
    }
    if let Some(m) = u.data.as_object_mut() {
        m.insert(key.to_string(), value);
    }
}

fn new_unit(id: &str, kind: UnitKind, title: &str, at: DateTime<Utc>) -> Unit {
    Unit::new(id, kind, title, at)
}

fn set_status(u: &mut Unit, status: UnitStatus, reason: String, at: DateTime<Utc>) {
    u.status = status;
    u.status_reason = reason;
    u.status_since = at;
    u.updated_at = at;
}

/// Legacy timestamps are naive local times (`2026-10-16T14:09:39`) or RFC 3339.
fn parse_ts(text: &str) -> Option<DateTime<Utc>> {
    let t = text.trim();
    if let Ok(dt) = DateTime::parse_from_rfc3339(t) {
        return Some(dt.with_timezone(&Utc));
    }
    ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%d %H:%M:%S%.f"]
        .iter()
        .find_map(|fmt| NaiveDateTime::parse_from_str(t, fmt).ok())
        .map(|naive| {
            Local
                .from_local_datetime(&naive)
                .earliest()
                .map_or_else(|| Utc.from_utc_datetime(&naive), |dt| dt.with_timezone(&Utc))
        })
}

/// The store's timestamp text (UTC, millisecond, `Z`).
fn fmt_ts(t: &DateTime<Utc>) -> String {
    t.to_rfc3339_opts(SecondsFormat::Millis, true)
}

/// A timestamp field as stored text: normalised when it parses, kept raw when it does not,
/// empty when absent.
fn ts_text(v: Option<&Value>) -> String {
    match v.and_then(Value::as_str) {
        Some(raw) => parse_ts(raw).map_or_else(|| raw.to_string(), |t| fmt_ts(&t)),
        None => String::new(),
    }
}

/// The first of `keys` that holds a parseable timestamp.
fn record_time(v: &Value, keys: &[&str]) -> Option<DateTime<Utc>> {
    keys.iter()
        .find_map(|k| s(v, k).and_then(parse_ts))
}

/// Non-blank lines of a JSONL file, with 1-based line numbers. Bad lines are skipped and listed.
fn jsonl(src: &Source, name: &str, report: &mut ImportReport) -> Vec<(usize, Value)> {
    let Some(text) = src.text(name) else {
        return Vec::new();
    };
    let mut rows = Vec::new();
    for (idx, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        match serde_json::from_str::<Value>(line) {
            Ok(v) => rows.push((idx + 1, v)),
            Err(e) => report.skip(name, format!("line {}: invalid JSON: {e}", idx + 1)),
        }
    }
    rows
}

// ----- bug inventory ----------------------------------------------------------------------

fn bug_row(plan: &mut Plan, row: &Value, now: DateTime<Utc>, report: &mut ImportReport) {
    let Some(id) = id_of(row, "cluster") else {
        report.skip(BUG_INVENTORY, "row has no cluster");
        return;
    };
    let mut u = new_unit(&id, UnitKind::Bug, s(row, "title").unwrap_or(""), now);
    u.pct = f(row, "bug_pct").or_else(|| f(row, "pct"));
    u.urgent = b(row, "urgent");
    u.ci = s(row, "angle") == Some("ci");
    u.priority = priority_of(row.get("priority"));
    u.file = s(row, "file")
        .or_else(|| s(row, "resolved_path"))
        .map(str::to_string);
    u.tier = s(row, "claude_tier").map(str::to_string);
    let raw = s(row, "queue_status");
    let (status, reason) = map_bug_status(raw);
    set_status(&mut u, status, reason, now);
    count_queue_status(report, raw);
    u.data = row.clone();
    plan.units.insert(id, u);
    bump(&mut report.units_by_source, BUG_INVENTORY);
}

/// Status of a bug-inventory row from its legacy `queue_status`. Matching is case-insensitive.
/// A row with no `queue_status` stays Queued, as before.
fn map_bug_status(raw: Option<&str>) -> (UnitStatus, String) {
    let Some(raw) = raw else {
        return (UnitStatus::Queued, String::new());
    };
    let text = raw.trim();
    let o = text.to_ascii_lowercase();
    let legacy = || format!("legacy queue_status {text}");
    let status = match o.as_str() {
        "prepared" | "awaiting-preparation" | "ready" | "running" => UnitStatus::Queued,
        // Worked as a member of another unit's batch, or claimed by a lane outside the queue: the
        // Python never dispatched these on their own, so they are not dispatchable here either.
        "batched" | "claimed" => return (UnitStatus::Waiting, format!("imported: was {o}")),
        "infrastructure-paused" | "reserve-paused" => {
            return (UnitStatus::Queued, format!("imported: was {o}"));
        }
        "in-qa" => UnitStatus::InQa,
        "rework" => UnitStatus::Rework,
        "retry" => UnitStatus::Retry,
        "precheck" => UnitStatus::Precheck,
        "no-result" => UnitStatus::NoResult,
        "driver-error" | "qa-driver-error" => UnitStatus::DriverError,
        "build-failed" | "blocked-build" => UnitStatus::BlockedBuild,
        "blocked-diagnostic" => UnitStatus::BlockedDiagnostic,
        "budget-exhausted" => UnitStatus::Exhausted,
        "escalated" => UnitStatus::Escalated,
        "deferred" => UnitStatus::Deferred,
        _ if o.starts_with("accept") || o.starts_with("confirm") => UnitStatus::Accepted,
        _ if o.starts_with("parked") => UnitStatus::Parked,
        _ => return (UnitStatus::Waiting, format!("legacy: {text}")),
    };
    if status == UnitStatus::Queued {
        (status, String::new())
    } else {
        (status, legacy())
    }
}

// ----- feature inventory and ready queue --------------------------------------------------

/// Feature ids, a title-to-id map for resolving legacy `depends_on` entries, and the stages
/// each split parent produced.
struct FeatureIndex {
    ids: HashSet<String>,
    titles: BTreeMap<String, String>,
    splits: BTreeMap<String, BTreeSet<String>>,
}

fn feature_id(row: &Value) -> Option<String> {
    id_of(row, "queue_id").or_else(|| id_of(row, "cluster"))
}

impl FeatureIndex {
    fn new<'a>(rows: impl Iterator<Item = &'a Value>) -> FeatureIndex {
        let mut index = FeatureIndex {
            ids: HashSet::new(),
            titles: BTreeMap::new(),
            splits: BTreeMap::new(),
        };
        for row in rows {
            let Some(id) = feature_id(row) else {
                continue;
            };
            if let Some(title) = s(row, "title") {
                index
                    .titles
                    .entry(title.to_string())
                    .or_insert_with(|| id.clone());
            }
            if let Some(parent) = id_of(row, "split_of") {
                index
                    .splits
                    .entry(parent)
                    .or_default()
                    .insert(id.clone());
            }
            index.ids.insert(id);
        }
        index
    }

    /// Resolve legacy dependencies. Each entry is an id, or a title; anything else is kept
    /// raw and returned as unmapped.
    fn resolve(&self, deps: Option<&Value>) -> (Vec<String>, Vec<String>) {
        let mut out = Vec::new();
        let mut unmapped = Vec::new();
        let entries = deps.and_then(Value::as_array).into_iter().flatten();
        for dep in entries.filter_map(Value::as_str) {
            if self.ids.contains(dep) {
                out.push(dep.to_string());
            } else if let Some(id) = self.titles.get(dep) {
                out.push(id.clone());
            } else {
                out.push(dep.to_string());
                unmapped.push(dep.to_string());
            }
        }
        (out, unmapped)
    }

    fn split_into(&self, id: &str) -> Vec<String> {
        self.splits
            .get(id)
            .map(|set| set.iter().cloned().collect())
            .unwrap_or_default()
    }
}

fn map_feature_status(raw: Option<&str>) -> (UnitStatus, String) {
    let Some(raw) = raw else {
        return (UnitStatus::Waiting, "legacy: missing queue_status".to_string());
    };
    match raw {
        "ready" => (UnitStatus::Queued, String::new()),
        // LANE-CLAIMED: a lane outside the queue has it. Not dispatchable (the Python ladder skips it).
        "claimed" => (UnitStatus::Waiting, "legacy: claimed".to_string()),
        "merged" => (UnitStatus::Integrated, String::new()),
        "accepted-awaiting-train" => (UnitStatus::Accepted, String::new()),
        "waiting-for-dependency"
        | "awaiting-preparation"
        | "awaiting-pairwise-ranking"
        | "waiting-for-comparison-cohort"
        | "preparation-failed-preserved"
        | "waiting-for-luna-allowance"
        | "split-into-stages" => (UnitStatus::Waiting, raw.to_string()),
        "frontier-exhausted-or-routing-review" => {
            (UnitStatus::FrontierExhausted, raw.to_string())
        }
        "budget-exhausted" => (UnitStatus::Exhausted, raw.to_string()),
        "blocked-build" => (UnitStatus::BlockedBuild, raw.to_string()),
        "blocked-diagnostic" => (UnitStatus::BlockedDiagnostic, raw.to_string()),
        "invalid-escalation-tier" => (UnitStatus::Held, raw.to_string()),
        other => (UnitStatus::Waiting, format!("legacy: {other}")),
    }
}

fn feature_row(
    plan: &mut Plan,
    row: &Value,
    now: DateTime<Utc>,
    index: &FeatureIndex,
    report: &mut ImportReport,
    file: &str,
) {
    let Some(id) = feature_id(row) else {
        report.skip(file, "row has no queue_id or cluster");
        return;
    };
    let title = s(row, "title").unwrap_or("");
    let u = plan
        .units
        .entry(id.clone())
        .or_insert_with(|| new_unit(&id, UnitKind::Feature, title, now));
    u.kind = UnitKind::Feature;
    if !title.is_empty() {
        u.title = title.to_string();
    }
    let raw = s(row, "queue_status");
    let (status, reason) = map_feature_status(raw);
    set_status(u, status, reason, now);
    count_queue_status(report, raw);
    if let Some(p) = row.get("priority") {
        u.priority = priority_of(Some(p));
    }
    u.packet_verdict = s(row, "preparation_verdict").and_then(|v| v.parse::<PacketVerdict>().ok());
    let (deps, unmapped) = index.resolve(row.get("depends_on"));
    report.unmapped_deps += unmapped.len();
    u.depends_on = deps;
    if let Some(tier) = s(row, "feature_tier").or_else(|| s(row, "tier")) {
        u.tier = Some(tier.to_string());
    }
    if let Some(pct) = f(row, "pct") {
        u.pct = Some(pct);
    }
    if let Some(base) = u32_of(row, "round_base") {
        u.round_base = base;
    }
    u.data = row.clone();
    if !unmapped.is_empty() {
        set_data(u, "unmapped_deps", json!(unmapped));
    }
    if raw == Some("split-into-stages") {
        set_data(u, "split_into", json!(index.split_into(&id)));
    }
    bump(&mut report.units_by_source, file);
}

// ----- state records (per-cluster fix outcomes) -------------------------------------------

/// Kind of a unit first seen in a state or rework record. Never from the id alone: a feature
/// needs a feature signal (the record or item kind, an acceptance list, or a feature-only lane),
/// and a port needs the `-port<digits>` suffix. Inventory kinds are set before this runs and are
/// not touched here.
fn legacy_kind(
    id: &str,
    rec: &Value,
    item: &Value,
    lane: Option<&str>,
    feature_lanes: &BTreeSet<String>,
) -> UnitKind {
    let record_kind = s(rec, "kind");
    let acceptance = item
        .get("acceptance")
        .and_then(Value::as_array)
        .is_some_and(|a| !a.is_empty());
    let feature_lane = lane.is_some_and(|l| feature_lanes.contains(l));
    if record_kind == Some("feature")
        || s(item, "kind") == Some("feature")
        || acceptance
        || feature_lane
    {
        UnitKind::Feature
    } else if record_kind == Some("claim") {
        UnitKind::Claim
    } else if is_port_id(id) {
        UnitKind::Port
    } else {
        UnitKind::Bug
    }
}

/// `-port` followed by digits at the end of the id (`-port\d*$`).
fn is_port_id(id: &str) -> bool {
    id.rfind("-port")
        .is_some_and(|i| id[i + "-port".len()..].bytes().all(|c| c.is_ascii_digit()))
}

/// Lanes whose every tier is a feature-ladder tier. The ladder names come from
/// FEATURE-LADDER.json when the source has it, plus the legacy `sonnet` and `opus`.
fn feature_lanes(src: &Source, report: &mut ImportReport) -> BTreeSet<String> {
    let mut ladder: BTreeSet<String> = ["sonnet", "opus"].iter().map(|t| t.to_string()).collect();
    if let Some(doc) = json_doc(src, LADDER_FILE, report) {
        for tier in doc.get("tiers").and_then(Value::as_array).into_iter().flatten() {
            if let Some(name) = s(tier, "tier") {
                ladder.insert(name.to_string());
            }
        }
    }
    let mut out = BTreeSet::new();
    if let Some(doc) = json_doc(src, LANES_FILE, report) {
        for lane in doc.get("lanes").and_then(Value::as_array).into_iter().flatten() {
            let (Some(name), Some(tiers)) = (s(lane, "name"), lane.get("tiers").and_then(Value::as_array))
            else {
                continue;
            };
            if !tiers.is_empty() && tiers.iter().all(|t| t.as_str().is_some_and(|x| ladder.contains(x))) {
                out.insert(name.to_string());
            }
        }
    }
    out
}

fn map_outcome(raw: &str) -> (UnitStatus, String) {
    let o = raw.trim().to_ascii_lowercase();
    let status = if o.starts_with("accept") || o.starts_with("confirm") {
        UnitStatus::Accepted
    } else {
        match o.as_str() {
            "in-qa" => UnitStatus::InQa,
            "rework" => UnitStatus::Rework,
            "retry" => UnitStatus::Retry,
            "precheck" => UnitStatus::Precheck,
            "running" | "infrastructure-paused" | "reserve-paused" => {
                return (UnitStatus::Queued, format!("imported: was {o}; no live session"));
            }
            // A batch member is worked inside its batch head's session, and a claimed unit by a lane
            // outside the queue. Neither is dispatched on its own.
            "batched" | "claimed" => return (UnitStatus::Waiting, format!("imported: was {o}")),
            "no-result" => UnitStatus::NoResult,
            "driver-error" | "qa-driver-error" => UnitStatus::DriverError,
            "build-failed" | "blocked-build" => UnitStatus::BlockedBuild,
            "escalated" => UnitStatus::Escalated,
            "deferred" => UnitStatus::Deferred,
            _ if o.starts_with("parked") => UnitStatus::Parked,
            _ => return (UnitStatus::Held, format!("legacy outcome {raw}")),
        }
    };
    (status, format!("legacy outcome {raw}"))
}

/// Finish time of each unit, from its state record: `finished`, else `at`. The legacy time that an
/// accepted row of that unit carries. A record with neither time is left out.
fn state_finish_times(src: &Source) -> BTreeMap<String, DateTime<Utc>> {
    let mut out = BTreeMap::new();
    for (key, bytes) in src.prefixed("state/") {
        let Ok(rec) = serde_json::from_slice::<Value>(bytes) else {
            continue;
        };
        let stem = key.rsplit('/').next().unwrap_or(key).trim_end_matches(".json");
        let id = id_of(&rec, "cluster").unwrap_or_else(|| stem.to_string());
        if let Some(at) = record_time(&rec, &["finished", "at"]) {
            out.insert(id, at);
        }
    }
    out
}

fn state_records(
    src: &Source,
    now: DateTime<Utc>,
    lanes: &BTreeSet<String>,
    plan: &mut Plan,
    report: &mut ImportReport,
) {
    for (key, bytes) in src.prefixed("state/") {
        let Ok(rec) = serde_json::from_slice::<Value>(bytes) else {
            report.skip(key, "invalid JSON");
            continue;
        };
        let stem = key.rsplit('/').next().unwrap_or(key).trim_end_matches(".json");
        let id = id_of(&rec, "cluster").unwrap_or_else(|| stem.to_string());
        let item = sub(&rec, "item");
        let kind = legacy_kind(&id, &rec, item, s(&rec, "lane"), lanes);
        let title = s(&rec, "title").or_else(|| s(item, "title")).unwrap_or("");
        let at = record_time(&rec, &["finished", "started"]).unwrap_or(now);
        let u = plan
            .units
            .entry(id.clone())
            .or_insert_with(|| new_unit(&id, kind, title, at));
        let (status, reason) = map_outcome(s(&rec, "outcome").unwrap_or(""));
        // A unit the inventory already shows merged stays merged: a stale `batched` state record of
        // a unit whose batch landed must not reopen it.
        if !(u.status == UnitStatus::Integrated && status == UnitStatus::Waiting) {
            set_status(u, status, reason, at);
        }
        u.lane = s(&rec, "lane").map(str::to_string);
        u.round = u32_of(&rec, "round").unwrap_or(0);
        u.branch = s(&rec, "branch").map(str::to_string);
        set_data(u, "fixer_model", json!(s(&rec, "model")));
        set_data(u, "legacy_state", rec.clone());
        bump(&mut report.units_by_source, "state");
    }
}

// ----- rework records ---------------------------------------------------------------------

fn rework_records(
    src: &Source,
    now: DateTime<Utc>,
    lanes: &BTreeSet<String>,
    plan: &mut Plan,
    report: &mut ImportReport,
) {
    for (key, bytes) in src.prefixed("rework/") {
        let Ok(rec) = serde_json::from_slice::<Value>(bytes) else {
            report.skip(key, "invalid JSON");
            continue;
        };
        let stem = key.rsplit('/').next().unwrap_or(key).trim_end_matches(".json");
        let item = sub(&rec, "item");
        let id = id_of(item, "cluster").unwrap_or_else(|| stem.to_string());
        // Current exports keep the job fields at the top level; older ones nest them in `job`.
        let job = rec.get("job").filter(|j| j.is_object()).unwrap_or(&rec);
        let kind = legacy_kind(&id, &rec, item, s(job, "lane"), lanes);
        let title = s(item, "title").unwrap_or("");
        let u = plan
            .units
            .entry(id.clone())
            .or_insert_with(|| new_unit(&id, kind, title, now));
        if !matches!(u.status, UnitStatus::Accepted | UnitStatus::Integrated) {
            set_status(u, UnitStatus::Rework, "legacy rework record".to_string(), now);
        }
        u.round = u32_of(job, "round").unwrap_or(0);
        u.lane = s(job, "lane").map(str::to_string);
        // Advisory only: never a failover edge, and never overrides lane configuration.
        u.account_pin = s(job, "claude_account").map(str::to_string);
        if let Some(res) = job.get("resume").filter(|r| s(r, "session").is_some()) {
            u.resume = Some(ResumeRef {
                adapter: s(res, "engine").unwrap_or("claude").to_string(),
                session: s(res, "session").unwrap_or_default().to_string(),
                model: s(res, "model").unwrap_or_default().to_string(),
                account: s(res, "account").map(str::to_string),
                context_tokens: res.get("context_tokens").and_then(Value::as_u64),
            });
        }
        set_data(u, "notes", sub(job, "notes").clone());
        u.escalation_level = u32_of(item, "escalation_level").unwrap_or(0);
        u.updated_at = now;
        bump(&mut report.units_by_source, "rework");
    }
}

// ----- escalations ------------------------------------------------------------------------

fn escalations(src: &Source, plan: &mut Plan, report: &mut ImportReport) {
    if let Some(Value::Object(map)) = json_doc(src, BUG_ESCALATIONS, report) {
        for (id, v) in &map {
            match plan.units.get_mut(id) {
                Some(u) => {
                    if let Some(level) = u32_of(v, "level") {
                        u.escalation_level = level;
                    }
                    report.escalations_applied += 1;
                }
                None => report.skip(BUG_ESCALATIONS, format!("{id}: no such unit")),
            }
        }
    }
    if let Some(Value::Object(map)) = json_doc(src, ESCALATIONS, report) {
        for (id, v) in &map {
            match plan.units.get_mut(id) {
                Some(u) => {
                    // An escalation overrides the tier the unit was ranked into.
                    if let Some(tier) = s(v, "tier") {
                        u.tier = Some(tier.to_string());
                    }
                    if let Some(base) = u32_of(v, "round_base") {
                        u.round_base = base;
                    }
                    set_data(u, "escalation_notes", sub(v, "notes").clone());
                    report.escalations_applied += 1;
                }
                None => report.skip(ESCALATIONS, format!("{id}: no such unit")),
            }
        }
    }
}

/// A percentile map in a legacy JSON file: an object of unit id to a number in [0, 1]. Anything
/// else (a non-number, or a value outside the range) is not a percentile and is dropped. A missing
/// or unparsable file gives an empty map.
fn pct_map(src: &Source, name: &str) -> BTreeMap<String, f64> {
    src.files
        .get(name)
        .and_then(|bytes| serde_json::from_slice::<Value>(bytes).ok())
        .and_then(|doc| doc.as_object().cloned())
        .map(|map| {
            map.iter()
                .filter_map(|(id, v)| Some((id.clone(), v.as_f64()?)))
                .filter(|(_, p)| (0.0..=1.0).contains(p))
                .collect()
        })
        .unwrap_or_default()
}

/// Bug units with no pct take one from the percentile maps: `BUG-RANK-DIRECT.json` first, then
/// `BUG-RANK.json`, so the direct value wins per id. Runs after every source, so a bug whose
/// inventory row has a pct keeps it.
fn bug_rank_pct(src: &Source, plan: &mut Plan, report: &mut ImportReport) {
    let direct = pct_map(src, BUG_RANK_DIRECT);
    let rank = pct_map(src, BUG_RANK);
    for (id, u) in plan.units.iter_mut() {
        if u.kind != UnitKind::Bug || u.pct.is_some() {
            continue;
        }
        let (pct, file) = match (direct.get(id), rank.get(id)) {
            (Some(p), _) => (*p, BUG_RANK_DIRECT),
            (None, Some(p)) => (*p, BUG_RANK),
            (None, None) => continue,
        };
        u.pct = Some(pct);
        set_data(u, "pct_source", json!(format!("imported: {file}")));
        report.bug_pct_from_rank += 1;
    }
}

/// Feature units with no pct take `tasks[id].pct` from `TASK-DIFFICULTY.json`. Runs before the D-18
/// tier step, so a feature with no pct in its own rows can still be tiered from its difficulty.
fn task_difficulty_pct(src: &Source, plan: &mut Plan, report: &mut ImportReport) {
    let tasks: BTreeMap<String, f64> = src
        .files
        .get(TASK_DIFFICULTY)
        .and_then(|bytes| serde_json::from_slice::<Value>(bytes).ok())
        .and_then(|doc| doc.get("tasks").and_then(Value::as_object).cloned())
        .map(|map| {
            map.iter()
                .filter_map(|(id, t)| Some((id.clone(), f(t, "pct")?)))
                .filter(|(_, p)| (0.0..=1.0).contains(p))
                .collect()
        })
        .unwrap_or_default();
    for (id, u) in plan.units.iter_mut() {
        if u.kind != UnitKind::Feature || u.pct.is_some() {
            continue;
        }
        let Some(pct) = tasks.get(id).copied() else {
            continue;
        };
        u.pct = Some(pct);
        set_data(u, "pct_source", json!(format!("imported: {TASK_DIFFICULTY}")));
        report.pct_from_task_difficulty += 1;
    }
}

/// D-18: a feature unit with no tier takes the first FEATURE-LADDER tier whose `below` is above
/// its percentile, which is the Python `feature_ladder.start(pct)` (`pct < below`). Runs after every
/// other source, so an escalation's tier is never overwritten. With no ladder file the units stay
/// untiered.
fn tier_from_pct(src: &Source, plan: &mut Plan, report: &mut ImportReport) {
    let ladder: Vec<(String, f64)> = src
        .files
        .get(LADDER_FILE)
        .and_then(|bytes| serde_json::from_slice::<Value>(bytes).ok())
        .map(|doc| {
            doc.get("tiers")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|t| Some((s(t, "tier")?.to_string(), t.get("below")?.as_f64()?)))
                .collect()
        })
        .unwrap_or_default();
    for u in plan.units.values_mut() {
        if u.kind != UnitKind::Feature || u.tier.is_some() {
            continue;
        }
        let Some(p) = u.pct.filter(|p| (0.0..=1.0).contains(p)) else {
            report.untiered_no_pct += 1;
            continue;
        };
        let Some((tier, _)) = ladder.iter().find(|(_, below)| p < *below) else {
            continue;
        };
        u.tier = Some(tier.clone());
        set_data(u, "tier_source", json!("imported: ladder start(pct)"));
        report.tier_from_pct += 1;
    }
}

fn json_doc(src: &Source, name: &str, report: &mut ImportReport) -> Option<Value> {
    let bytes = src.files.get(name)?;
    match serde_json::from_slice::<Value>(bytes) {
        Ok(v) => Some(v),
        Err(e) => {
            report.skip(name, format!("invalid JSON: {e}"));
            None
        }
    }
}

// ----- issues (ledger events, checkpoints, holds) ------------------------------------------

fn issues(src: &Source, now: DateTime<Utc>, plan: &mut Plan, report: &mut ImportReport) {
    for (key, bytes) in src.prefixed("issues/") {
        let Ok(rec) = serde_json::from_slice::<Value>(bytes) else {
            report.skip(key, "invalid JSON");
            continue;
        };
        let stem = key.rsplit('/').next().unwrap_or(key).trim_end_matches(".json");
        let issue = id_of(&rec, "id").unwrap_or_else(|| stem.to_string());
        let status = s(&rec, "status").unwrap_or("").to_string();
        let reason = s(&rec, "reason").unwrap_or("").to_string();

        for ev in rec.get("events").and_then(Value::as_array).into_iter().flatten() {
            plan.ledger.push(LedgerRow {
                issue: issue.clone(),
                kind: s(ev, "kind").unwrap_or("").to_string(),
                alias: s(ev, "alias").unwrap_or("").to_string(),
                at: ts_text(ev.get("at")),
                model: s(ev, "model").map(str::to_string),
                run_dir: s(ev, "run_dir").map(str::to_string),
                state: s(ev, "state").unwrap_or("").to_string(),
                // The legacy flag is kept as it was written.
                historical: b(ev, "historical"),
                cancelled: b(ev, "cancelled"),
                minutes: f(ev, "minutes"),
                session_group: s(ev, "session_group").map(str::to_string),
                data: ev.to_string(),
            });
        }
        for cp in rec.get("checkpoints").and_then(Value::as_array).into_iter().flatten() {
            plan.checkpoints
                .push((issue.clone(), ts_text(cp.get("at")), cp.to_string()));
        }

        if status.starts_with("blocked") || status.starts_with("budget-exhausted") {
            let at = match ts_text(rec.get("updated_at")) {
                t if t.is_empty() => fmt_ts(&now),
                t => t,
            };
            plan.holds
                .push((issue.clone(), at, status.clone(), reason.clone()));
            let target = if status.starts_with("blocked-diagnostic") {
                UnitStatus::BlockedDiagnostic
            } else if status.starts_with("blocked") {
                UnitStatus::BlockedBuild
            } else {
                UnitStatus::Exhausted
            };
            if let Some(u) = plan.units.get_mut(&issue) {
                if !matches!(u.status, UnitStatus::Accepted | UnitStatus::Integrated) {
                    set_status(u, target, reason, now);
                }
            }
        }
        bump(&mut report.units_by_source, "issues");
    }
}

// ----- accepted ledger --------------------------------------------------------------------

fn accepted_ledgers(
    store: &Store,
    src: &Source,
    plan: &mut Plan,
    report: &mut ImportReport,
) -> Result<()> {
    let mut known: HashSet<(String, String)> = store
        .accepted_rows()?
        .into_iter()
        .map(|r| (r.unit, r.head))
        .collect();
    let finished = state_finish_times(src);
    let files = [
        ("ACCEPTED.tsv", UnitKind::Bug, false),
        ("FEATURES-ACCEPTED.tsv", UnitKind::Feature, false),
        ("CI-ACCEPTED.tsv", UnitKind::Bug, true),
    ];
    for (name, kind, ci) in files {
        let Some(text) = src.text(name) else {
            continue;
        };
        for (idx, line) in text.lines().enumerate() {
            if line.trim().is_empty() {
                continue;
            }
            let fields: Vec<&str> = line.split('\t').collect();
            if fields.len() < 5 {
                report.skip(name, format!("line {}: too few fields", idx + 1));
                continue;
            }
            let Some(verdict) = Verdict::parse_loose(fields[3]) else {
                report.skip(
                    name,
                    format!("line {}: unparsable verdict '{}'", idx + 1, fields[3]),
                );
                continue;
            };
            let unit = fields[0].to_string();
            // Legacy time of the accept: the unit's state record when it has one, else the file's
            // modification time. Never the import clock: that would put every row in the last 24 h.
            let at = match finished.get(&unit).copied().or_else(|| src.mtime(name)) {
                Some(t) => t,
                None => {
                    report.skip(name, format!("line {}: no legacy time; stamped at the Unix epoch", idx + 1));
                    DateTime::<Utc>::UNIX_EPOCH
                }
            };
            let head = fields[2].to_string();
            // Last field: `reviewed-by:<name>`, optionally followed by ` (batch with <unit>)`.
            let raw_rev = fields.get(5).map_or("", |s| s.trim());
            let rev = raw_rev.strip_prefix("reviewed-by:").unwrap_or(raw_rev).trim();
            let (reviewer, batch_of) = match rev.split_once(" (batch with ") {
                Some((r, rest)) => (
                    r.trim().to_string(),
                    Some(rest.trim_end_matches(')').trim().to_string()),
                ),
                None => (rev.to_string(), None),
            };
            let row = AcceptedRow {
                unit,
                branch: fields[1].to_string(),
                head,
                verdict,
                title: fields[4].to_string(),
                reviewer: if reviewer.is_empty() {
                    "unknown".to_string()
                } else {
                    reviewer
                },
                kind,
                ci,
                at,
                batch_of,
            };
            // Every source row drives the unit's status, including rows the store already has.
            promote_from_accepted_row(plan, &row, report);
            if !known.insert((row.unit.clone(), row.head.clone())) {
                report.accepted_skipped_existing += 1;
                continue;
            }
            plan.accepted.push(row);
        }
    }
    Ok(())
}

/// An accepted row makes its unit Accepted unless it is already Integrated. A unit the
/// inventories do not name is created from the row, as Accepted.
fn promote_from_accepted_row(plan: &mut Plan, row: &AcceptedRow, report: &mut ImportReport) {
    // The unit's status moved when the row was accepted, so that is the time it carries.
    let now = row.at;
    let head12: String = row.head.chars().take(12).collect();
    let reason = format!("accepted row {} {head12}", row.verdict);
    let branch = (!row.branch.is_empty()).then(|| row.branch.clone());
    match plan.units.get_mut(&row.unit) {
        Some(u) => {
            if u.status == UnitStatus::Integrated {
                return;
            }
            if u.branch.is_none() {
                u.branch = branch;
            }
            if u.status != UnitStatus::Accepted {
                set_status(u, UnitStatus::Accepted, reason, now);
                report.promoted_by_accepted_row += 1;
            }
        }
        None => {
            let mut u = new_unit(&row.unit, row.kind, &row.title, now);
            u.ci = row.ci;
            u.branch = branch;
            set_status(&mut u, UnitStatus::Accepted, reason, now);
            plan.units.insert(row.unit.clone(), u);
            report.created_from_accepted_row += 1;
        }
    }
}

// ----- quota, flags and blocks ------------------------------------------------------------

fn sample_exists(store: &Store, q: &QuotaSample) -> Result<bool> {
    let n: i64 = store.conn().query_row(
        "SELECT COUNT(*) FROM quota_samples WHERE account = ?1 AND window = ?2 AND observed_at = ?3",
        params![q.account, q.window.as_str(), fmt_ts(&q.observed_at)],
        |r| r.get(0),
    )?;
    Ok(n > 0)
}

fn quota_samples(
    store: &Store,
    src: &Source,
    now: DateTime<Utc>,
    plan: &mut Plan,
    report: &mut ImportReport,
) -> Result<()> {
    let mut seen: HashSet<(String, String, String)> = HashSet::new();
    for acct in ACCOUNTS {
        let name = format!("CLAUDE-USAGE.{acct}.json");
        let Some(text) = src.text(&name) else {
            continue;
        };
        let samples = match parse_probe_json(&text, Some(acct), "legacy", now) {
            Ok(samples) => samples,
            Err(e) => {
                report.skip(name, e);
                continue;
            }
        };
        for q in samples {
            let key = (
                q.account.clone(),
                q.window.as_str().to_string(),
                fmt_ts(&q.observed_at),
            );
            if !seen.insert(key) || sample_exists(store, &q)? {
                report.samples_skipped_existing += 1;
                continue;
            }
            plan.samples.push(q);
        }
    }
    Ok(())
}

fn flags_and_blocks(
    store: &Store,
    src: &Source,
    now: DateTime<Utc>,
    plan: &mut Plan,
    report: &mut ImportReport,
) -> Result<()> {
    if let Some(base) = src.text("FIX-BASE") {
        // A fix base that KADS promoted (fix_base.source = "kads") is never overwritten by an import.
        let import_owns_base = match store.kv_get("fix_base")? {
            None => true,
            Some(_) => store.kv_get("fix_base.source")?.as_deref() == Some("import"),
        };
        if import_owns_base {
            plan.kv_set.push(("fix_base".to_string(), base.trim().to_string()));
            plan.kv_set.push(("fix_base.source".to_string(), "import".to_string()));
        }
    }
    for name in FLAGS {
        let key = format!("legacy.flag.{name}");
        if src.has(name) {
            plan.kv_set.push((key, "present".to_string()));
            report.flags_set += 1;
        } else if store.kv_get(&key)?.is_some() {
            plan.kv_delete.push(key);
            report.flags_cleared += 1;
        }
    }
    for (file, acct, kind) in block_files() {
        let Some(text) = src.text(&file) else {
            continue;
        };
        match parse_ts(&text) {
            Some(until) => plan.blocks.push(AccountBlock {
                account: acct.to_string(),
                kind,
                window: None,
                until: Some(until),
                reason: format!("legacy {file}"),
                source: "legacy".to_string(),
                set_at: now,
            }),
            None => report.skip(file, format!("unparsable until '{}'", text.trim())),
        }
    }
    Ok(())
}

// ----- CLI --------------------------------------------------------------------------------

/// `kads import-legacy <PATH> [--dry-run] [--json]`. Exit 0 on success.
pub fn run(ctx: &Ctx, src: &Path, dry_run: bool, json: bool) -> Result<i32> {
    let set = ctx.load_config()?;
    let mut store = ctx.open_store(&set)?;
    let report = import_legacy(&mut store, src, Utc::now(), dry_run)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print_human(&report);
    }
    Ok(0)
}

fn print_human(r: &ImportReport) {
    println!("source: {}", r.source);
    if r.dry_run {
        println!("dry run: nothing written");
    }
    if !r.changed {
        println!("unchanged since the last import (fingerprint {}); nothing done", r.fingerprint);
    } else {
        println!("units: {}", r.units);
        println!("accepted rows added: {} (already present: {})", r.accepted_added, r.accepted_skipped_existing);
        println!("quota samples added: {} (already present: {})", r.samples_added, r.samples_skipped_existing);
        println!("account blocks: {}", r.blocks_set);
        println!("flags set: {}, cleared: {}", r.flags_set, r.flags_cleared);
        println!("escalations applied: {}", r.escalations_applied);
        println!("ledger events: {}, checkpoints: {}, holds: {}", r.ledger_events, r.checkpoints, r.holds);
        println!("unmapped dependencies: {}", r.unmapped_deps);
        println!(
            "bug percentiles from BUG-RANK files: {}, feature percentiles from TASK-DIFFICULTY: {}",
            r.bug_pct_from_rank, r.pct_from_task_difficulty
        );
        println!(
            "features tiered from percentile: {}, untiered with no percentile: {}",
            r.tier_from_pct, r.untiered_no_pct
        );
        println!(
            "promoted by accepted row: {}, created from accepted row: {}",
            r.promoted_by_accepted_row, r.created_from_accepted_row
        );
        for (status, n) in &r.units_by_status {
            println!("  {status}: {n}");
        }
    }
    let l = &r.ledgers;
    if l.versions != "absent" {
        let current = l.current_version.as_deref().unwrap_or("none");
        println!("version ledger {}: {} rows, current {current}", l.versions, l.version_rows);
    }
    if l.repairs_read > 0 {
        println!(
            "repairs: {} read, {} added, {} already present",
            l.repairs_read, l.repairs_added, l.repairs_present
        );
    }
    for skip in &r.skipped {
        println!("skipped {}: {}", skip.file, skip.reason);
    }
}
