//! Intake (D-89): the one step every incoming item passes before it is queued — a submitted unit, a
//! patrol finding, a sweep finding, a CI failure, an imported legacy task.
//!
//! 1. **Known**: an item whose id, or whose source key (`data.intake.key`), the store already holds
//!    is the same item seen again (a re-read file, a re-run import). Nothing is written.
//! 2. **Dedupe**: the same defect already open, accepted or merged is not queued twice. The item is
//!    kept as a dropped unit with `merged_into` set and the reason, and the original lists it in
//!    `data.duplicates`. Clef decides (`same` probability at or above `[intake].same_threshold`) for
//!    the closest `max_candidates` units; without Clef the rule decides: same file, same normalised
//!    title, lines within `line_window` (or a line unknown).
//! 3. **Rank**: Clef's urgency is `data.clef_rank` (read by the `clef` rank term) and its difficulty
//!    becomes `pct` when the item has none. Without Clef the unit is queued unranked (the term reads
//!    `[intake].default_rank`) and flagged `data.intake.clef_pending` for the `clef-pass` job.
//!
//! Every decision is written on the unit (`data.intake`) and as an event (kind `unit_status`, actor
//! `intake`), so `kads log`, `kads task` and `kads status` show it. Intake never fails an item
//! because a model failed: Clef errors only switch to the rule, and the first Clef failure in a pass
//! stops further Clef calls in that pass so one dead server costs one timeout.

use std::collections::BTreeSet;
use std::time::Duration;

use anyhow::Result;
use chrono::{DateTime, Utc};
use kads_adapters::ClefAdapter;
use kads_core::config::policy::PolicyFile;
use kads_core::config::ConfigSet;
use kads_core::model::{EventKind, StepState, UnitKind, UnitStatus};
use kads_core::records::{EventRecord, Unit};
use kads_store::Store;
use serde_json::{json, Map, Value};

/// Where an item came from. Written as `data.intake.source`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Submit,
    Patrol,
    Sweep,
    Ci,
    Import,
    Operator,
}

impl Source {
    pub fn as_str(self) -> &'static str {
        match self {
            Source::Submit => "submit",
            Source::Patrol => "patrol",
            Source::Sweep => "sweep",
            Source::Ci => "ci",
            Source::Import => "import",
            Source::Operator => "operator",
        }
    }
}

/// What intake did with one item.
#[derive(Debug, Clone, PartialEq)]
pub enum Admission {
    /// Queued (or left where its caller placed it), ranked by `by` (`clef`, `rule`, or `off`).
    Queued { id: String, by: &'static str, rank: Option<f64>, clef_pending: bool },
    /// The same defect as `of`; kept as a dropped unit linked to it.
    Duplicate { id: String, of: String, by: &'static str, why: String },
    /// Not queued; kept as a dropped unit with the reason.
    Rejected { id: String, why: String },
    /// Already in the store (same id or same source key): nothing written.
    Known { id: String, existing: String },
}

impl Admission {
    pub fn label(&self) -> &'static str {
        match self {
            Admission::Queued { .. } => "queued",
            Admission::Duplicate { .. } => "duplicate",
            Admission::Rejected { .. } => "rejected",
            Admission::Known { .. } => "known",
        }
    }
}

/// The model seam: one question set, its checked answers or why there are none.
pub trait Judge {
    fn ask(&mut self, state: &Value, questions: &Map<String, Value>) -> Result<Map<String, Value>, String>;
}

/// No model configured: every question fails, so the rule decides.
pub struct NoJudge;

impl Judge for NoJudge {
    fn ask(&mut self, _: &Value, _: &Map<String, Value>) -> Result<Map<String, Value>, String> {
        Err("no Clef provider configured ([intake].clef_provider)".into())
    }
}

/// Clef over HTTP (adapter `clef`), with intake's own short timeout and one attempt per question.
pub struct ClefJudge {
    adapter: ClefAdapter,
    model: String,
}

impl Judge for ClefJudge {
    fn ask(&mut self, state: &Value, questions: &Map<String, Value>) -> Result<Map<String, Value>, String> {
        self.adapter.ask(&self.model, state, questions)
    }
}

/// The judge `[intake]` configures: Clef when `clef_provider` names a valid `clef` provider, else none.
pub fn judge_for(cfg: &ConfigSet) -> Box<dyn Judge> {
    let i = &cfg.policy.intake;
    let Some(provider) = cfg.provider(i.clef_provider.trim()).filter(|p| p.adapter == "clef") else {
        return Box::new(NoJudge);
    };
    match ClefAdapter::for_provider(provider) {
        Ok(mut adapter) => {
            adapter.settings.retries = 1;
            adapter.settings.timeout = Duration::from_secs(i.clef_timeout_s.max(1));
            Box::new(ClefJudge { adapter, model: i.clef_model.clone() })
        }
        Err(_) => Box::new(NoJudge),
    }
}

/// One intake pass: the judge, the request budget, and the units seen so far (so items of the same
/// pass dedupe against each other).
pub struct Intake<'a> {
    cfg: &'a PolicyFile,
    judge: Box<dyn Judge + 'a>,
    calls_left: u32,
    /// Set by the first Clef failure of the pass; later items use the rule without asking.
    clef_down: Option<String>,
    units: Option<Vec<Unit>>,
    actor: &'static str,
}

/// The actor of intake's events.
const ACTOR: &str = "intake";

/// A duplicate found: the original's id, who decided (`clef` or `rule`), why, and Clef's `same`.
type Dup = (String, &'static str, String, Option<f64>);

impl<'a> Intake<'a> {
    pub fn new(cfg: &'a ConfigSet) -> Intake<'a> {
        Intake::with_judge(&cfg.policy, judge_for(cfg))
    }

    /// Intake with a given judge (tests, and callers that hold only policy.toml: rules then decide
    /// with `NoJudge` and the Clef pass ranks later).
    pub fn with_judge(cfg: &'a PolicyFile, judge: Box<dyn Judge + 'a>) -> Intake<'a> {
        Intake {
            cfg,
            judge,
            calls_left: cfg.intake.clef_calls_per_pass,
            clef_down: None,
            units: None,
            actor: ACTOR,
        }
    }

    /// Clef requests still allowed in this pass.
    pub fn calls_left(&self) -> u32 {
        self.calls_left
    }

    fn snapshot(&mut self, store: &Store) -> Result<&mut Vec<Unit>> {
        if self.units.is_none() {
            self.units = Some(store.list_units()?);
        }
        Ok(self.units.as_mut().expect("set above"))
    }

    fn remember(&mut self, unit: &Unit) {
        if let Some(units) = self.units.as_mut() {
            match units.iter_mut().find(|u| u.id == unit.id) {
                Some(slot) => *slot = unit.clone(),
                None => units.push(unit.clone()),
            }
        }
    }

    /// Ask Clef within the pass budget. `Err` carries why the rule must decide instead.
    fn ask(&mut self, state: &Value, questions: &Map<String, Value>) -> Result<Map<String, Value>, String> {
        if let Some(why) = &self.clef_down {
            return Err(format!("Clef unavailable earlier in this pass: {why}"));
        }
        if self.calls_left == 0 {
            return Err("Clef request budget of this pass used up ([intake].clef_calls_per_pass)".into());
        }
        self.calls_left -= 1;
        let got = self.judge.ask(state, questions);
        if let Err(e) = &got {
            self.clef_down = Some(e.clone());
        }
        got
    }

    /// Admit one item. `unit` is the unit as its caller would store it (new, or already in the store
    /// at its entry position); `key` is its source identity when it has one (a sweep cluster, a CI
    /// signature). The unit is written whatever the decision, except when it is `Known`.
    pub fn admit(
        &mut self,
        store: &Store,
        mut unit: Unit,
        source: Source,
        key: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<Admission> {
        // 1. Known: the same item seen again.
        let key = key.map(str::trim).filter(|k| !k.is_empty()).map(str::to_string);
        if let Some(k) = &key {
            let units = self.snapshot(store)?;
            if let Some(existing) = units.iter().find(|u| u.id != unit.id && intake_key(u) == Some(k.as_str())) {
                return Ok(Admission::Known { id: unit.id.clone(), existing: existing.id.clone() });
            }
        }
        let mut record = json!({ "source": source.as_str(), "at": now.to_rfc3339() });
        if let Some(k) = &key {
            record["key"] = json!(k);
        }

        if !self.cfg.intake.enabled {
            record["decision"] = json!("queued");
            record["by"] = json!("off");
            record["reason"] = json!("intake off ([intake].enabled = false)");
            set_data(&mut unit, "intake", record);
            self.write(store, &unit, now, "queued (intake off)")?;
            return Ok(Admission::Queued { id: unit.id, by: "off", rank: None, clef_pending: false });
        }

        // An item with nothing to work from is refused, and kept so the refusal is visible.
        if unit.title.trim().is_empty() && text_of(&unit).trim().is_empty() {
            let why = "no title and no text".to_string();
            return self.reject(store, unit, record, &why, now);
        }

        // 2. Dedupe.
        if let Some(dup) = self.find_duplicate(store, &unit)? {
            let (of, by, why, p) = dup;
            record["decision"] = json!("duplicate");
            record["by"] = json!(by);
            record["of"] = json!(of);
            record["reason"] = json!(why);
            if let Some(p) = p {
                record["same"] = json!(p);
            }
            set_data(&mut unit, "intake", record);
            drop_unit(&mut unit, &format!("duplicate of {of}: {why}"), now);
            unit.merged_into = Some(of.clone());
            self.write(store, &unit, now, &format!("duplicate of {of} ({by}: {why})"))?;
            if let Some(mut original) = store.get_unit(&of)? {
                let mut list = original.data.get("duplicates").and_then(Value::as_array).cloned().unwrap_or_default();
                if !list.iter().any(|v| v.as_str() == Some(unit.id.as_str())) {
                    list.push(json!(unit.id));
                    set_data(&mut original, "duplicates", Value::Array(list));
                    original.updated_at = now;
                    store.upsert_unit(&original)?;
                    self.remember(&original);
                }
            }
            return Ok(Admission::Duplicate { id: unit.id, of, by, why });
        }

        // 3. Rank.
        let (by, rank, pending) = match self.rank(&mut unit, now) {
            Ok(rank) => ("clef", Some(rank), false),
            Err(e) => {
                record["clef_error"] = json!(e);
                ("rule", None, true)
            }
        };
        record["decision"] = json!("queued");
        record["by"] = json!(by);
        if pending {
            record["clef_pending"] = json!(true);
        }
        set_data(&mut unit, "intake", record);
        let line = match rank {
            Some(r) => format!("queued, Clef rank {r:.2}"),
            None => "queued unranked (Clef pending)".to_string(),
        };
        self.write(store, &unit, now, &line)?;
        Ok(Admission::Queued { id: unit.id, by, rank, clef_pending: pending })
    }

    /// [`Intake::admit`] for an item that is not in the store yet: an id the store already holds is
    /// `Known` and nothing is written.
    pub fn admit_new(
        &mut self,
        store: &Store,
        unit: Unit,
        source: Source,
        key: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<Admission> {
        if let Some(existing) = store.get_unit(&unit.id)? {
            return Ok(Admission::Known { id: unit.id.clone(), existing: existing.id });
        }
        self.admit(store, unit, source, key, now)
    }

    /// Refuse an item, keeping it as a dropped unit with the reason.
    pub fn reject_item(&mut self, store: &Store, unit: Unit, source: Source, why: &str, now: DateTime<Utc>) -> Result<Admission> {
        let record = json!({ "source": source.as_str(), "at": now.to_rfc3339() });
        self.reject(store, unit, record, why, now)
    }

    fn reject(&mut self, store: &Store, mut unit: Unit, mut record: Value, why: &str, now: DateTime<Utc>) -> Result<Admission> {
        record["decision"] = json!("rejected");
        record["by"] = json!("rule");
        record["reason"] = json!(why);
        set_data(&mut unit, "intake", record);
        drop_unit(&mut unit, &format!("intake rejected: {why}"), now);
        self.write(store, &unit, now, &format!("rejected: {why}"))?;
        Ok(Admission::Rejected { id: unit.id, why: why.to_string() })
    }

    fn write(&mut self, store: &Store, unit: &Unit, now: DateTime<Utc>, what: &str) -> Result<()> {
        let mut unit = unit.clone();
        unit.updated_at = now;
        store.upsert_unit(&unit)?;
        store.append_event(
            &EventRecord::new(EventKind::UnitStatus, self.actor, format!("{}: intake {what}", unit.id))
                .at(now)
                .unit(unit.id.clone())
                .data(unit.data.get("intake").cloned().unwrap_or(Value::Null)),
        )?;
        self.remember(&unit);
        Ok(())
    }

    /// The duplicate of `unit` among the units open, accepted or merged: `(of, by, why, p)`.
    fn find_duplicate(&mut self, store: &Store, unit: &Unit) -> Result<Option<Dup>> {
        let window = self.cfg.intake.line_window;
        let max = self.cfg.intake.max_candidates as usize;
        let threshold = self.cfg.intake.same_threshold;
        let mut cands: Vec<(Unit, Closeness)> = {
            let units = self.snapshot(store)?;
            units
                .iter()
                .filter(|o| comparable(unit, o))
                .filter_map(|o| closeness(unit, o, window).map(|c| (o.clone(), c)))
                .collect()
        };
        cands.sort_by(|a, b| a.1.order_key().partial_cmp(&b.1.order_key()).unwrap_or(std::cmp::Ordering::Equal));
        cands.truncate(max);
        // The rule: same file, same normalised title, lines within the window or one unknown.
        let rule = cands.iter().find(|(_, c)| c.same_place && c.same_title).map(|(o, _)| o.id.clone());
        let mut clef_failed = false;
        for (other, _) in &cands {
            let state = json!({ "finding_a": pair_text(unit), "finding_b": pair_text(other) });
            match self.ask(&state, &same_question()) {
                Ok(answers) => {
                    let p = answers.get("same").and_then(|a| a.get("noul")).and_then(Value::as_f64).unwrap_or(0.0);
                    if p >= threshold {
                        return Ok(Some((other.id.clone(), "clef", format!("Clef: same defect (p={p:.2})"), Some(p))));
                    }
                }
                Err(_) => {
                    clef_failed = true;
                    break;
                }
            }
        }
        // Clef said "different" for every candidate it saw: its word stands over the rule.
        if !clef_failed && !cands.is_empty() {
            return Ok(None);
        }
        Ok(rule.map(|of| (of, "rule", "same file, same title, lines within the window".to_string(), None)))
    }

    /// Clef's urgency and difficulty for one unit. Sets `data.clef_rank`, `data.clef`, and `pct` when
    /// the unit has none.
    fn rank(&mut self, unit: &mut Unit, now: DateTime<Utc>) -> Result<f64, String> {
        let feature = unit.kind == UnitKind::Feature;
        let state = json!({ "context": self.cfg.intake.context, "item": item_text(unit) });
        let answers = self.ask(&state, &rank_questions(feature))?;
        let p = |name: &str| answers.get(name).and_then(|a| a.get("noul")).and_then(Value::as_f64).unwrap_or(0.5);
        let rank = p("urgent");
        let difficulty = (p("hard") + (1.0 - p("simple"))) / 2.0;
        set_data(unit, "clef_rank", json!(rank));
        set_data(
            unit,
            "clef",
            json!({ "urgency": rank, "difficulty": difficulty, "at": now.to_rfc3339(), "model": self.cfg.intake.clef_model }),
        );
        if unit.pct.is_none() {
            unit.pct = Some(difficulty);
        }
        Ok(rank)
    }

    /// The `clef-pass` job: re-ask Clef for units intake queued unranked, then (with `backfill`) for
    /// open queued units never ranked. Only ranks; a unit already dispatched is never re-deduped.
    /// Returns (ranked, still pending).
    pub fn clef_pass(&mut self, store: &Store, now: DateTime<Utc>) -> Result<(usize, usize)> {
        let batch = self.cfg.intake.pass_batch as usize;
        let backfill = self.cfg.intake.backfill;
        let mut todo: Vec<Unit> = store
            .list_units()?
            .into_iter()
            .filter(|u| u.status.is_open())
            .filter(|u| {
                clef_pending(u) || (backfill && u.status.is_fix_dispatchable() && u.data.get("clef_rank").is_none())
            })
            .collect();
        todo.sort_by_key(|u| (!clef_pending(u), u.created_at));
        let pending_total = todo.iter().filter(|u| clef_pending(u)).count();
        let mut ranked = 0usize;
        for mut unit in todo.into_iter().take(batch) {
            match self.rank(&mut unit, now) {
                Ok(r) => {
                    if let Some(rec) = unit.data.get_mut("intake").and_then(Value::as_object_mut) {
                        rec.remove("clef_pending");
                        rec.insert("ranked_at".into(), json!(now.to_rfc3339()));
                    }
                    self.write(store, &unit, now, &format!("ranked by the Clef pass: {r:.2}"))?;
                    ranked += 1;
                }
                Err(_) => break,
            }
        }
        Ok((ranked, pending_total.saturating_sub(ranked)))
    }
}

/// Admit the findings a scan just emitted (its children at the channel step). The first
/// `[patrol].max_findings_per_run` are admitted when the scan is a patrol (`data.kind` is
/// `[patrol].kind`); the rest are refused with that reason. Admitted children stay pending in the
/// channel, so the scan's advance moves them on; duplicates and refusals are dropped and stay behind.
/// Returns how many are still pending (queued).
pub fn admit_children(store: &Store, cfg: &ConfigSet, parent: &str, children: &[String], now: DateTime<Utc>) -> Result<usize> {
    if children.is_empty() {
        return Ok(0);
    }
    let parent_unit = store.get_unit(parent)?;
    let patrol = &cfg.policy.patrol;
    let is_patrol = parent_unit
        .as_ref()
        .and_then(|p| p.data.get("kind").and_then(Value::as_str).map(|k| k == patrol.kind))
        .unwrap_or(false);
    let cap = if is_patrol { patrol.max_findings_per_run as usize } else { usize::MAX };
    let mut intake = Intake::new(cfg);
    let mut queued = 0usize;
    for (n, id) in children.iter().enumerate() {
        let Some(mut child) = store.get_unit(id)? else { continue };
        if child.file.is_none() {
            child.file = file_of(&child);
        }
        if n >= cap {
            let why = format!("over [patrol].max_findings_per_run {cap} for scan {parent}");
            intake.reject_item(store, child, Source::Patrol, &why, now)?;
            continue;
        }
        if let Admission::Queued { .. } = intake.admit(store, child, Source::Patrol, None, now)? {
            queued += 1;
        }
    }
    Ok(queued)
}

/// True when intake flagged the unit for a later Clef pass.
pub fn clef_pending(u: &Unit) -> bool {
    u.data.pointer("/intake/clef_pending").and_then(Value::as_bool).unwrap_or(false)
}

/// The source key intake recorded for a unit.
pub fn intake_key(u: &Unit) -> Option<&str> {
    u.data.pointer("/intake/key").and_then(Value::as_str)
}

/// Mark a unit dropped: status and, for a pipeline unit, its state.
fn drop_unit(unit: &mut Unit, reason: &str, now: DateTime<Utc>) {
    unit.status = UnitStatus::Dropped;
    unit.status_reason = reason.to_string();
    unit.status_since = now;
    if unit.step.is_some() || unit.pipeline.is_some() {
        unit.state = Some(StepState::Dropped);
    }
}

fn set_data(u: &mut Unit, key: &str, value: Value) {
    if !u.data.is_object() {
        u.data = json!({});
    }
    if let Some(map) = u.data.as_object_mut() {
        map.insert(key.to_string(), value);
    }
}

/// The free text of a unit (`data.text`, `data.what`, `data.description`).
fn text_of(u: &Unit) -> String {
    for key in ["text", "what", "description", "goal"] {
        if let Some(t) = u.data.get(key).and_then(Value::as_str) {
            if !t.trim().is_empty() {
                return t.to_string();
            }
        }
    }
    String::new()
}

/// The file a unit names, if any.
pub fn file_of(u: &Unit) -> Option<String> {
    let from_data = |k: &str| u.data.get(k).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    u.file.clone().filter(|f| !f.trim().is_empty()).or_else(|| from_data("file")).or_else(|| from_data("resolved_path"))
}

/// The line a unit names, if any (a number or a numeric string; 0 is none).
pub fn line_of(u: &Unit) -> Option<u64> {
    let v = u.data.get("line").or_else(|| u.data.get("line_start"))?;
    let n = v.as_u64().or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))?;
    (n > 0).then_some(n)
}

/// Lower case, every run of non-alphanumerics one space, trimmed.
pub fn normalise_title(t: &str) -> String {
    let mut out = String::with_capacity(t.len());
    let mut space = false;
    for c in t.chars() {
        if c.is_alphanumeric() {
            out.extend(c.to_lowercase());
            space = false;
        } else if !space && !out.is_empty() {
            out.push(' ');
            space = true;
        }
    }
    out.trim_end().to_string()
}

fn words(t: &str) -> BTreeSet<String> {
    normalise_title(t).split(' ').filter(|w| w.len() >= 3).map(str::to_string).collect()
}

/// Two paths name the same file when one is the other with leading directories (`src/a.cpp` and
/// `/x/tree/src/a.cpp`).
pub fn same_file(a: &str, b: &str) -> bool {
    let a = a.trim().trim_start_matches("./");
    let b = b.trim().trim_start_matches("./");
    if a.is_empty() || b.is_empty() {
        return false;
    }
    let (short, long) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    long == short || (long.ends_with(short) && long[..long.len() - short.len()].ends_with('/'))
}

/// Whether `other` may be the same work item as `unit` at all.
fn comparable(unit: &Unit, other: &Unit) -> bool {
    if other.id == unit.id || other.merged_into.is_some() {
        return false;
    }
    let live = other.status.is_open() || matches!(other.status, UnitStatus::Accepted | UnitStatus::Integrating | UnitStatus::Integrated);
    if !live {
        return false;
    }
    // A port is the same work on another line by design; a scan parent is not a defect.
    if unit.kind == UnitKind::Port || other.kind == UnitKind::Port {
        return false;
    }
    if kads_dispatch::engine::canonical_unit(&unit.id) == kads_dispatch::engine::canonical_unit(&other.id) {
        return false;
    }
    if unit.parent.as_deref() == Some(other.id.as_str()) || other.parent.as_deref() == Some(unit.id.as_str()) {
        return false;
    }
    let bugish = |k: UnitKind| matches!(k, UnitKind::Bug | UnitKind::Claim | UnitKind::TestFix);
    match (unit.kind == UnitKind::Feature, other.kind == UnitKind::Feature) {
        // Parts of one split feature (`X.1`, `X.2`) share their title by design.
        (true, true) => root(&unit.id) != root(&other.id),
        (false, false) => bugish(unit.kind) && bugish(other.kind) && !awaiting_intake(other),
        _ => false,
    }
}

/// A scan's finding still in its channel that intake has not seen yet.
fn awaiting_intake(u: &Unit) -> bool {
    u.step.as_deref().is_some_and(|s| s.starts_with('@')) && u.data.get("intake").is_none()
}

fn root(id: &str) -> &str {
    id.split('.').next().unwrap_or(id)
}

/// How close two items are; `None` when they are not candidates at all.
#[derive(Debug, Clone)]
struct Closeness {
    same_place: bool,
    same_title: bool,
    line_gap: u64,
    overlap: f64,
}

impl Closeness {
    /// Smaller is closer: same place first, then same title, then line gap, then title overlap.
    fn order_key(&self) -> (u8, u8, u64, f64) {
        (u8::from(!self.same_place), u8::from(!self.same_title), self.line_gap, -self.overlap)
    }
}

fn closeness(unit: &Unit, other: &Unit, window: u32) -> Option<Closeness> {
    let same_title = {
        let a = normalise_title(&unit.title);
        !a.is_empty() && a == normalise_title(&other.title)
    };
    let (wa, wb) = (words(&unit.title), words(&other.title));
    let overlap = if wa.is_empty() || wb.is_empty() {
        0.0
    } else {
        wa.intersection(&wb).count() as f64 / wa.union(&wb).count() as f64
    };
    let files = match (file_of(unit), file_of(other)) {
        (Some(a), Some(b)) => Some(same_file(&a, &b)),
        _ => None,
    };
    let (line_gap, lines_close) = match (line_of(unit), line_of(other)) {
        (Some(a), Some(b)) => (a.abs_diff(b), a.abs_diff(b) <= u64::from(window)),
        _ => (u64::MAX, true),
    };
    let same_place = files == Some(true) && lines_close;
    // A candidate shares the file, or (with no file on either side, or different files) most of the title.
    let candidate = files == Some(true) || same_title || overlap >= 0.5;
    candidate.then_some(Closeness { same_place, same_title, line_gap, overlap })
}

fn pair_text(u: &Unit) -> String {
    let place = match (file_of(u), line_of(u)) {
        (Some(f), Some(l)) => format!("\nwhere: {f}:{l}"),
        (Some(f), None) => format!("\nwhere: {f}"),
        _ => String::new(),
    };
    let text: String = text_of(u).chars().take(2200).collect();
    format!("{}{place}\n{text}", u.title)
}

fn item_text(u: &Unit) -> String {
    let file = file_of(u).map(|f| format!(" File: {f}.")).unwrap_or_default();
    let text: String = text_of(u).split_whitespace().collect::<Vec<_>>().join(" ").chars().take(900).collect();
    format!("{}.{file} {text}", u.title)
}

/// PY `patrol/dedup.py` QUESTION, the question Clef's `same` answers were checked against.
fn same_question() -> Map<String, Value> {
    let mut q = Map::new();
    q.insert(
        "same".into(),
        json!({ "type": "noul", "instructions": "Do the two findings describe the SAME root cause in the SAME place? Shared file, theme, symptom or proposed fix alone is insufficient. Distinct operations or independent defects count as different. Judge original claims regardless of whether fixed." }),
    );
    q
}

/// Urgency (PY `patrol/bug_urgency_sort.py` noul_top) and difficulty (PY `patrol/bug_difficulty_direct.py`
/// n_hard, n_simple), one request.
fn rank_questions(feature: bool) -> Map<String, Value> {
    let urgent = if feature {
        "Is this work item among the MOST valuable to deliver soon: a core everyday workflow, something users are blocked without, or work other items depend on, as opposed to polish, a niche option or an internal cleanup?"
    } else {
        "How urgent is it to fix this bug, judged as user impact x likelihood x reach? MOST urgent: crashes, loss or corruption of the user's work or files, and realtime or concurrency violations that normal use can hit. Then a broken, commonly used feature. Then edge cases needing unusual input or state, and hardening against malformed files. LEAST urgent: cosmetic issues, tests, vendored third-party code, internal cleanups. Is this among the MOST urgent bugs?"
    };
    let mut q = Map::new();
    q.insert("urgent".into(), json!({ "type": "noul", "instructions": urgent }));
    q.insert(
        "hard".into(),
        json!({ "type": "noul", "instructions": "Is this HARD to do correctly: it needs deep reasoning, realtime/concurrency or audio-DSP correctness, changes across several subsystems, or subtle edge cases, so a weaker coding agent would likely fail? Judge the difficulty of a correct change with a regression test, not importance." }),
    );
    q.insert(
        "simple".into(),
        json!({ "type": "noul", "instructions": "Is the correct change a small local edit (a guard, a missing check, a one-line type or constant) in one function that a weak coding agent can make and test easily?" }),
    );
    q
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles_normalise() {
        assert_eq!(normalise_title("  `clip.delete` declares -- nullable!! "), "clip delete declares nullable");
        assert_eq!(normalise_title("Undo History..."), "undo history");
    }

    #[test]
    fn files_match_by_suffix_on_a_directory_boundary() {
        assert!(same_file("src/core/A.cpp", "/home/x/tree/src/core/A.cpp"));
        assert!(same_file("./src/core/A.cpp", "src/core/A.cpp"));
        assert!(!same_file("src/core/A.cpp", "src/core/BA.cpp"));
        assert!(!same_file("", "src/core/A.cpp"));
    }
}
