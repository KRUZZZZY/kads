//! policy.toml `[queue]`, `[intake]` and `[patrol]` (D-88, D-89, D-90): how work gets into the queue
//! and how the queue is ordered.

use serde::{Deserialize, Serialize};

/// `[queue].mode` values.
pub const QUEUE_MODE_SPLIT: &str = "split";
pub const QUEUE_MODE_SINGLE: &str = "single";

/// `[queue]` (D-88). `mode = "split"` (the default) is the behaviour before D-88: a lane's `kind`
/// filters the units it takes, `max_pct` and `urgent_only` filter by difficulty and urgency,
/// `[global].reserved` holds slots per lane kind, `features_on = false` refuses feature lanes and a
/// block policy scoped by `kinds` refuses lanes of that kind. `mode = "single"` is one ordered queue:
/// every lane takes the best-ranked unit it is able to do whatever its kind. Lane `kind`, `max_pct`,
/// `urgent_only` and `reserved` are not read; `features_on = false` and a block policy scoped by
/// `kinds` hold the matching UNITS instead of lanes, so a hold still holds. Tiers (with `any_tier`)
/// and a model's `slots_by_kind` stay: they say what a model can do. A unit with no tier is taken by
/// any lane in single mode.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct QueueCfg {
    pub mode: String,
}

impl Default for QueueCfg {
    fn default() -> Self {
        QueueCfg { mode: QUEUE_MODE_SPLIT.into() }
    }
}

impl QueueCfg {
    pub fn single(&self) -> bool {
        self.mode == QUEUE_MODE_SINGLE
    }
}

/// `[intake]` (D-89): every item that comes in (a submitted unit, a patrol finding, a sweep finding,
/// a CI failure, an imported legacy task) is deduped and ranked before it is queued. Clef does both
/// when `clef_provider` names a reachable `clef` provider; otherwise, or when Clef answers garbage,
/// the rule fallback decides and the unit is flagged `data.intake.clef_pending` for the `clef-pass`
/// job. Intake never waits on a model longer than `clef_timeout_s` per request and never makes more
/// than `clef_calls_per_pass` requests in one pass; an item is never dropped without a recorded reason.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct IntakeCfg {
    /// Off: items are queued with no dedupe and no rank (each is still recorded, as `intake off`).
    pub enabled: bool,
    /// A provider in providers.toml with `adapter = "clef"`. Empty: rules only.
    pub clef_provider: String,
    /// The Clef model asked.
    pub clef_model: String,
    /// Socket timeout of one Clef request, in seconds.
    pub clef_timeout_s: u64,
    /// Clef requests one intake pass may make. Past it the rules decide and the unit is flagged.
    pub clef_calls_per_pass: u32,
    /// Clef's `same` probability at or above which two items are one defect (PY dedup: 0.85).
    pub same_threshold: f64,
    /// Existing units compared with one incoming item, closest first.
    pub max_candidates: u32,
    /// Two findings in one file whose lines are this close are in the same place.
    pub line_window: u32,
    /// The `clef` rank term's value for a unit Clef has not ranked (0 least, 1 most urgent).
    pub default_rank: f64,
    /// Units the `clef-pass` job re-asks per run.
    pub pass_batch: u32,
    /// The `clef-pass` job also ranks every open unit Clef has not ranked on its current scale (the
    /// re-rank sweep), `rerank_batch` per run. On by itself in `[queue] mode = "single"`, and while a
    /// `kads queue rerank` request is recorded.
    pub backfill: bool,
    /// Units the re-rank sweep ranks per `clef-pass` run, after the flagged units.
    pub rerank_batch: u32,
    /// Wall-clock bound of one `clef-pass` run, in seconds: the sweep stops when it is spent and goes
    /// on at the next run. The supervisor does not wait for the run (it is on its own thread).
    pub pass_max_s: u64,
    /// One sentence about the product, sent to Clef with every item (its `context`).
    pub context: String,
}

impl Default for IntakeCfg {
    fn default() -> Self {
        IntakeCfg {
            enabled: true,
            clef_provider: String::new(),
            clef_model: "clef-flash".into(),
            clef_timeout_s: 30,
            clef_calls_per_pass: 40,
            same_threshold: 0.85,
            max_candidates: 5,
            line_window: 10,
            default_rank: 0.5,
            pass_batch: 20,
            backfill: false,
            rerank_batch: 200,
            pass_max_s: 300,
            context: "A software project. One work item follows.".into(),
        }
    }
}

/// `[patrol].off_peak`: when the patrol job may submit a scan.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct OffPeakCfg {
    #[serde(default = "all_days")]
    pub days: String,
    pub from: String,
    pub to: String,
    #[serde(default = "local_tz")]
    pub tz: String,
}

fn all_days() -> String {
    "mon-sun".into()
}

fn local_tz() -> String {
    "local".into()
}

/// `[patrol]` (D-90): the scheduled bug-finding scan. Each run of the `patrol` job picks the area of
/// the product source that changed since it was last swept (else the one swept longest ago) and
/// submits one scan unit (`kind`, a manual trigger of pipeline.toml) whose role runs the finder
/// read-only; its findings enter through intake. Bounded: `runs_per_day` scans per UTC day, at most
/// `max_findings_per_run` findings each (the rest are recorded as refused, never silently lost), one
/// scan in flight, `off_peak` hours only, and no scan while `max_open_findings` patrol findings are
/// still open and unreviewed.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct PatrolCfg {
    pub enabled: bool,
    /// The submit kind of a scan (a manual trigger in pipeline.toml).
    pub kind: String,
    /// Areas, as directories relative to the repository root. Empty: every directory directly under
    /// `area_root`.
    pub areas: Vec<String>,
    pub area_root: String,
    pub runs_per_day: u32,
    pub max_findings_per_run: u32,
    pub max_open_findings: u32,
    /// Angles, used in turn (unit.data.angle). Empty: no angle.
    pub angles: Vec<String>,
    /// Files listed for the finder per scan (the area's files, most recently changed first).
    pub max_files: u32,
    pub off_peak: Option<OffPeakCfg>,
}

impl Default for PatrolCfg {
    fn default() -> Self {
        PatrolCfg {
            enabled: false,
            kind: "patrol".into(),
            areas: Vec::new(),
            area_root: "src".into(),
            runs_per_day: 4,
            max_findings_per_run: 10,
            max_open_findings: 20,
            angles: Vec::new(),
            max_files: 40,
            off_peak: None,
        }
    }
}
