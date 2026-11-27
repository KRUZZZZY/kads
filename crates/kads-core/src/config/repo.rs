//! repo.toml: the repository being worked on, branch naming, gates, train and report settings.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct RepoFile {
    /// Required: `[repo]` with at least `name` and `path`.
    pub repo: RepoSection,
    #[serde(default)]
    pub branches: Branches,
    #[serde(default)]
    pub commands: Commands,
    /// `[[gate]]` entries, run in order.
    #[serde(default)]
    pub gate: Vec<GateCfg>,
    #[serde(default)]
    pub rules: Rules,
    #[serde(default)]
    pub product: Product,
    #[serde(default)]
    pub negctl: NegctlCfg,
    #[serde(default)]
    pub train: TrainCfg,
    #[serde(default)]
    pub resources: Resources,
    #[serde(default)]
    pub paths: Paths,
    #[serde(default)]
    pub report: ReportCfg,
    /// `[repair]`: verified repair deltas for the merge train (D-58). Absent means the repair
    /// queue refuses every repair; nothing else changes.
    #[serde(default)]
    pub repair: RepairCfg,
    /// `[build_pool]`: the build-slot pool (D-66). Absent means no build gate, no pool and no build
    /// environment; every build session runs as before.
    #[serde(default)]
    pub build_pool: Option<BuildPoolCfg>,
    /// `[prompt_vars]`: string values every prompt sees as `vars.<key>` (machine and config paths,
    /// commands, limits). `report_dir` is filled from `[report]` unless this table sets it.
    #[serde(default)]
    pub prompt_vars: BTreeMap<String, String>,
    /// `[scope_guard]`: the scope check on a bug-fix patch (PY scope_guard.py, D-68). Absent or
    /// `enabled = false` adds no check row.
    #[serde(default)]
    pub scope_guard: ScopeGuardCfg,
    /// `[session_env]`: environment variables every lane-run session and the prepare command get
    /// (D-75; PY `session_env`: tool shims on PATH, compiler cache, offscreen Qt, library paths). A
    /// leading `~/` in a value is the home directory, and `${NAME}` is the value KADS itself inherited
    /// (so `PATH = "~/shims:${PATH}"` prepends). A provider's own `env` wins over this table.
    #[serde(default)]
    pub session_env: BTreeMap<String, String>,
    /// `[proof]`: the proof manifest a fix or feature session leaves with its result (STRUCTURE.md
    /// item a). Absent or `enabled = false` adds no check row and changes nothing.
    #[serde(default)]
    pub proof: ProofCfg,
    /// `[worktree_gc]`: the worktree garbage collector (D-104), run by the `worktree-gc` schedule
    /// task and `kads worktree gc`. Absent or `enabled = false`: the task does nothing.
    #[serde(default)]
    pub worktree_gc: WorktreeGcCfg,
}

/// `[worktree_gc]` (D-104): what the worktree garbage collector may free under `[repo]
/// worktree_root`. It only touches direct children named `kads-*` (the per-unit worktrees KADS
/// makes); the train worktree, the repository, repair trees and every other directory are never
/// touched.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct WorktreeGcCfg {
    /// Off by default: the `worktree-gc` task reports "disabled" and `kads worktree gc` only
    /// previews (`--dry-run`).
    pub enabled: bool,
    /// Hours without a session (and without a status change) after which a waiting unit's build
    /// directory is stripped and an orphan `kads-*` worktree (no unit) is removed.
    pub idle_hours: f64,
    /// Remove `<worktree>/<build_dir>` of resting and idle units.
    pub strip_build: bool,
    /// Remove the whole worktree (`git worktree remove`; branch and commits kept) of units that
    /// are final or whose work is already in the fix base.
    pub remove_terminal: bool,
    /// Remove a `kads-*` worktree that no unit names, once older than `idle_hours`.
    pub remove_orphans: bool,
    /// The build directory inside a worktree, relative to it.
    pub build_dir: String,
    /// Disk pressure: free space on `[resources] disk_path` below `disk_floor_gb` plus this margin
    /// runs the task at once (at most every `pressure_every`) with the idle age for build
    /// stripping dropped to 0.
    pub pressure_margin_gb: f64,
    /// Shortest interval between two pressure runs (`15s|10m|3h|1d`).
    pub pressure_every: String,
    /// D-164: run folders (`<state_dir>/<runs_dir>/*`) of final units untouched for this many days
    /// are pruned to their small text artefacts. 0 turns the pruning off.
    pub runs_keep_days: f64,
    /// D-180: repair checkouts under `[repair] trees_dir` untouched for this many hours, clean, and
    /// whose own commits are in the fix base or on a recorded repair branch, are removed. 0 (the
    /// default) turns it off.
    pub repair_trees_keep_hours: f64,
}

impl Default for WorktreeGcCfg {
    fn default() -> Self {
        WorktreeGcCfg {
            enabled: false,
            idle_hours: 24.0,
            strip_build: true,
            remove_terminal: true,
            remove_orphans: true,
            build_dir: "build".into(),
            pressure_margin_gb: 10.0,
            pressure_every: "10m".into(),
            runs_keep_days: 14.0,
            repair_trees_keep_hours: 0.0,
        }
    }
}

/// `[proof]`: every fix or feature session writes a machine-readable proof record (the claim and the
/// artifacts that show it). The submit check reads it: a result whose proof does not fit its claim is
/// sent back by the check, not by a reviewer. What a claim needs is decided from the fixer's verdict and
/// from the files the branch changed (`ui_globs`, `state_globs`), never from the manifest's own words.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct ProofCfg {
    pub enabled: bool,
    /// Path of the manifest, relative to the session's run directory (the brief names the log folder,
    /// `<run_dir>/logs`).
    pub file: String,
    /// JSON Schema the manifest must satisfy, relative to the config directory.
    pub schema: String,
    /// Changed files that make a change a UI change: the proof then needs a screenshot or recording.
    pub ui_globs: Vec<String>,
    /// Changed files that make a change a state-machine change (transport, recording, undo, ...): the
    /// proof then needs the state sequence a test exercised.
    pub state_globs: Vec<String>,
}

impl Default for ProofCfg {
    fn default() -> Self {
        ProofCfg {
            enabled: false,
            file: "logs/proof.json".to_string(),
            schema: "schemas/proof.json".to_string(),
            ui_globs: Vec::new(),
            state_globs: Vec::new(),
        }
    }
}

impl RepoFile {
    /// `[session_env]` with `~/` and `${NAME}` filled in from the environment KADS runs in. `~/` is
    /// expanded at the start of a value and after each `:` (path lists).
    pub fn session_env_resolved(&self) -> BTreeMap<String, String> {
        let home = std::env::var("HOME").unwrap_or_default();
        self.session_env
            .iter()
            .map(|(key, raw)| {
                let mut value = String::new();
                let mut rest = raw.as_str();
                while let Some(open) = rest.find("${") {
                    let Some(close) = rest[open..].find('}') else { break };
                    value.push_str(&rest[..open]);
                    value.push_str(&std::env::var(&rest[open + 2..open + close]).unwrap_or_default());
                    rest = &rest[open + close + 1..];
                }
                value.push_str(rest);
                let parts: Vec<String> = value
                    .split(':')
                    .map(|part| match part.strip_prefix("~/") {
                        Some(tail) if !home.is_empty() => format!("{}/{tail}", home.trim_end_matches('/')),
                        _ => part.to_string(),
                    })
                    .collect();
                (key.clone(), parts.join(":"))
            })
            .collect()
    }
}

/// `[scope_guard]`: a bug-fix patch that changes product files outside the finding's neighbourhood
/// (same directory, header or implementation sibling, matching test, CMakeLists, or named in the
/// report), or more product lines than `max_product_lines`, gets one pre-submit row. `fail = false`
/// shows it as WARN; `fail = true` makes it FAIL, which sends the work back once.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct ScopeGuardCfg {
    pub enabled: bool,
    pub fail: bool,
    /// Changed product lines (added plus deleted) before the row notes a large patch. The instance
    /// keeps it equal to `[prompt_vars].scope_max_product_lines`.
    pub max_product_lines: u64,
}

impl Default for ScopeGuardCfg {
    fn default() -> Self {
        ScopeGuardCfg { enabled: false, fail: false, max_product_lines: 200 }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct RepoSection {
    pub name: String,
    pub path: String,
    #[serde(default = "main_branch")]
    pub base_branch: String,
    #[serde(default)]
    pub fix_base: String,
    #[serde(default)]
    pub worktree_root: String,
    #[serde(default)]
    pub upstream_base: Option<String>,
}

impl Default for RepoSection {
    fn default() -> Self {
        RepoSection {
            name: String::new(),
            path: String::new(),
            base_branch: main_branch(),
            fix_base: String::new(),
            worktree_root: String::new(),
            upstream_base: None,
        }
    }
}

fn main_branch() -> String {
    "main".into()
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct Branches {
    pub bug: String,
    pub feature: String,
    pub port: String,
    pub integration: String,
    pub train: String,
}

impl Default for Branches {
    fn default() -> Self {
        Branches {
            bug: "bugs/kads-{id}".into(),
            feature: "feat/{id}".into(),
            port: "port/{id}".into(),
            integration: "integration/{id}-{target}".into(),
            train: "train-{n}".into(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct Commands {
    /// Run in a unit's worktree before each fix session, after the fix base is merged in (D-74; PY
    /// `prepare_tree`: configure and build so the session starts on a built tree). `{worktree}`, `{base}`,
    /// `{instance}`, `{run_dir}` and `{unit}` are filled in; output goes to `<run_dir>/prepare.log`. A
    /// non-zero exit holds the unit as `blocked-build` and no session starts. Empty: no prepare step.
    pub prepare: String,
    /// Seconds before the prepare command is killed. 0 means the default, 7200.
    pub prepare_timeout_s: u64,
    pub configure: String,
    pub build: String,
    pub test: String,
    pub test_focused: String,
    pub lint: String,
    pub submit_check: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct GateCfg {
    pub name: String,
    pub command: String,
    #[serde(default = "row_regex_default")]
    pub row_regex: String,
    #[serde(default = "ok_exit_default")]
    pub ok_exit: Vec<i32>,
    #[serde(default = "gate_timeout_default")]
    pub timeout_s: u64,
    #[serde(default)]
    pub retry: u32,
    #[serde(default)]
    pub exclude: Vec<String>,
}

impl Default for GateCfg {
    fn default() -> Self {
        GateCfg {
            name: String::new(),
            command: String::new(),
            row_regex: row_regex_default(),
            ok_exit: ok_exit_default(),
            timeout_s: gate_timeout_default(),
            retry: 0,
            exclude: Vec::new(),
        }
    }
}

fn row_regex_default() -> String {
    r"^\s*(\S+)\s+\S+\s+(PASS|FAIL|SKIP)\s*$".into()
}

fn ok_exit_default() -> Vec<i32> {
    vec![0]
}

fn gate_timeout_default() -> u64 {
    3600
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct Rules {
    pub files: Vec<String>,
    pub checklist_section: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct Product {
    pub description: String,
    pub language: String,
    pub realtime_rule: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct NegctlCfg {
    pub product_globs: Vec<String>,
    pub not_product_globs: Vec<String>,
    pub test_globs: Vec<String>,
    pub build_command: String,
    pub test_command: String,
    pub timeout_s: u64,
    /// Pattern rules over the added lines of a unit's diff, run by the submit check (`[[negctl.submit_rules]]`).
    /// Empty: the submit check adds no pattern row.
    pub submit_rules: Vec<SubmitRule>,
}

impl Default for NegctlCfg {
    fn default() -> Self {
        NegctlCfg {
            product_globs: vec!["**/*".into()],
            not_product_globs: vec!["tests/**".into(), "docs/**".into()],
            test_globs: vec!["tests/**".into()],
            build_command: String::new(),
            test_command: String::new(),
            timeout_s: 3600,
            submit_rules: Vec::new(),
        }
    }
}

/// Whether a submit rule forbids a pattern in added lines or requires one.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum RuleMode {
    /// A matching added line is a hit. Any hit gives the row a WARN (or FAIL when `fail` is set).
    #[default]
    Forbid,
    /// The rule applies only when a changed file matches `files`. It passes when one added line
    /// in those files matches; otherwise the row is a WARN (or FAIL when `fail` is set).
    Require,
}

/// One submit-check pattern rule (`[[negctl.submit_rules]]`). Patterns are Rust `regex` syntax.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct SubmitRule {
    /// Name of the rule; the row label is `label` when set, else this name.
    pub name: String,
    pub label: String,
    /// Unit kinds the rule applies to. Empty: every kind.
    pub kinds: Vec<crate::model::UnitKind>,
    /// Globs of the changed files the rule reads. Empty: every changed file.
    pub files: Vec<String>,
    /// Regex on each added line. Required.
    pub line: String,
    /// Regex on the function context of the hunk (text after the second `@@`). Empty: any context.
    pub context: String,
    pub mode: RuleMode,
    /// Also read added lines that start with `//`, `*` or `/*`. False (the default) skips C-family comment lines.
    pub include_comments: bool,
    /// Text appended to the row detail when the rule does not pass.
    pub hint: String,
    /// Report a FAIL instead of a WARN when the rule does not pass.
    pub fail: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct TrainCfg {
    pub min_candidates: u32,
    pub max_wait_h: f64,
    pub max_merges: u32,
    pub cohort_max_wait_h: f64,
    pub max_reverts: u32,
    pub bisect_per_run: u32,
    pub bar_command: String,
    /// Whole-tree build the train runs in its build step in place of `[commands] build`, when set
    /// (D-103). `{jobs}` is replaced by the bar's job count. A compile break in a target the default
    /// build does not make (tests) is then pinned or bisected to its merge like any build break.
    /// Empty: the build step runs `[commands] build` as before.
    pub full_build_command: String,
    /// The command that reruns one new bar failure alone before the train blames anyone (D-114).
    /// `{test}` is the test name, `{test_re}` the name as an anchored regex (`^name$`, regex
    /// metacharacters escaped), so `ctest -R '{test_re}' -j1` runs exactly that test and nothing
    /// else. A pass alone records the test as flaky (load, not the change). Empty: the rerun uses
    /// `[commands] test_focused` with `{tests}` as before.
    pub alone_command: String,
    pub bar_jobs: u32,
    pub bar_jobs_floor: u32,
    /// File of test names that already fail on the base line (one per line, `#` comments).
    /// Like `exclude_file` and `first_file`: empty means no list; an absolute path is used as is;
    /// a relative path is joined onto `[repo] path` (the product checkout, not the config
    /// directory). A set path whose file does not exist is an error for `kads config check`, and
    /// the train refuses to start (D-99); it is never read as an empty list. See
    /// [`TrainCfg::list_files`].
    pub baseline_file: String,
    /// File of lane branch names held out of the next train (one per line). Resolved as `baseline_file`.
    pub exclude_file: String,
    /// File of lane branch names merged first, in file order. Resolved as `baseline_file`.
    pub first_file: String,
    pub generated_files: Vec<String>,
    pub worktree: String,
    pub doctor_streak: u32,
    pub doctor_max_exclusions: u32,
    /// Per-process resident-memory budget of the train's commands, in MiB (0 = no budget). The
    /// environment variable `ZENE_TRAIN_PROCESS_RSS_MB` overrides it.
    pub process_rss_mb: u64,
    /// Display-version scheme of promoted trains. None keeps no version ledger.
    pub versions: Option<VersionsCfg>,
    /// `[train.handoff]`: a failed or aborted train goes once to the supervise role as a train-watch
    /// unit, and the doctor ladder does not run while it is on (the Python SOL-QUEUE). Off by default.
    #[serde(default)]
    pub handoff: HandoffCfg,
    /// `[train.watch]`: alerts for a running, postponed or repeatedly refused train. The table absent
    /// (None) keeps them off.
    #[serde(default)]
    pub watch: Option<WatchCfg>,
    /// `[train.freshness]`: the conflict forecast that orders the train's candidates most exposed first
    /// and starts a train early when enough waiting branches have gone stale (kads-train `forecast`).
    /// The table absent (None), or `enabled` false, keeps it off (the Python FRESHNESS-GATE.json rule).
    #[serde(default)]
    pub freshness: Option<FreshnessCfg>,
    /// `freshen_skip_merged`: a fix branch a train already merged (one of its accepted heads is in the
    /// fix base) is not freshened again. Independent of `[train.freshness]`. Python `freshen()` skips
    /// always; false keeps the absent-config behaviour (kads-job `attempt()`).
    #[serde(default)]
    pub freshen_skip_merged: bool,
    /// After a train promotes, remove the worktree of each unit it merged, when KADS made that
    /// worktree (its directory name starts with `kads-`). The branch and its commits stay. Off by
    /// default; a build tree per unit fills the disk otherwise (D-85).
    pub remove_merged_worktrees: bool,
    /// Train conflicts allowed per issue before its unit is held instead of being sent to its port
    /// job again (stream/train). Each train that finds the issue's branch conflicting with the fix base
    /// counts one; the next one past this holds the unit with the conflicting files as the reason.
    pub max_port_attempts: u32,
    /// Candidates the dry run looks at per train, as a multiple of `max_merges`, so a train fills its
    /// `max_merges` slots with branches that merge cleanly instead of stopping at the first
    /// `max_merges` (most of which may conflict). At least 1.
    pub scan_factor: u32,
    /// Full bar runs per train: the first, and one more after each set of culprits is taken off. A
    /// train never promotes without a full bar on its final tree, so a bar still failing after this many
    /// runs fails the train.
    pub max_bar_runs: u32,
    /// Files the train merges with git's `union` driver (gitattributes patterns): append-only lists
    /// (registries) where both sides' added lines are kept. Given to git as `core.attributesFile`
    /// for the train's merges only; the repository's own attributes are not changed (stream/train).
    pub union_files: Vec<String>,
    /// Command run once after a train promotes (D-166), as an argv list (no shell), in the train
    /// worktree while the promoted build tree is still there: e.g. installing the promoted build.
    /// Placeholders `{base}` (the promoted branch, e.g. `050/m0-train-52`), `{sha}` (its commit) and
    /// `{worktree}` (the train worktree). None (absent): nothing runs. Its outcome never undoes or
    /// fails the promotion; a failure or timeout is an event and one notice, and `kads health` warns
    /// while the current fix base's run did not succeed.
    #[serde(default)]
    pub after_promote: Option<Vec<String>>,
    /// How long `after_promote` may run before its process group is killed (a duration, e.g. `30m`).
    pub after_promote_timeout: String,
}

/// The placeholders `[train] after_promote` may use (D-166).
pub const AFTER_PROMOTE_PLACEHOLDERS: &[&str] = &["base", "sha", "worktree"];

/// `[train.freshness]`: thresholds of the conflict forecast (kads-train `forecast`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct FreshnessCfg {
    /// Turns the forecast on. Absent or false: no forecast, no reordering, no early train.
    pub enabled: bool,
    /// Reorder the train's candidates, most exposed first (after the cut to `max_merges`).
    pub order: bool,
    /// Start a train before the candidate / max-wait rule says so, when enough branches are stale.
    pub early_train: bool,
    /// Stale waiting branches needed for an early train.
    pub min_stale: u32,
    /// Commits the fix base must have moved past a branch for it to count as behind.
    pub min_behind: u32,
    /// Files a branch shares with the base's movement needed for it to count as stale.
    pub min_overlap_files: u32,
    /// Hours the oldest stale branch must have waited before an early train.
    pub min_wait_h: f64,
}

impl Default for FreshnessCfg {
    fn default() -> Self {
        FreshnessCfg {
            enabled: false,
            order: true,
            early_train: true,
            min_stale: 5,
            min_behind: 30,
            min_overlap_files: 1,
            min_wait_h: 3.0,
        }
    }
}

/// `[train.handoff]`: the failure handoff to a supervising session (kads-train `handoff`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct HandoffCfg {
    /// Hand each failed or aborted train, and each long postponement, to the supervise step.
    pub enabled: bool,
    /// Pipeline step the handed-off unit enters. The step's role is a supervise role.
    pub step: String,
    /// Legacy configure options file: the `-D` lines in it become the configure command in the brief
    /// (`cmake -S . -B build -G Ninja <lines> -DWANT_WASM=<ON|OFF>`, WASM read from the train build's
    /// CMakeCache). Empty: the configure command has no options. Refused together with `configure_args`.
    pub configure_file: String,
    /// The `-D` options inline, in place of `configure_file`: the same lines, each one a `-D...` argument
    /// (`validate::repo`). Empty: `configure_file` is read as before.
    pub configure_args: Vec<String>,
    /// D-140: with `enabled`, also hand each branch a train took off because a test was pinned on it
    /// (not a merge conflict, not a build break) to the supervise step once per (unit, head), as a
    /// `train-watch` unit with `data.job = "culprit"`. False: culprits only go to their port job.
    pub culprits: bool,
}

impl Default for HandoffCfg {
    fn default() -> Self {
        HandoffCfg {
            enabled: false,
            step: "train-watch".into(),
            configure_file: String::new(),
            configure_args: Vec::new(),
            culprits: false,
        }
    }
}

/// `[train.watch]`: alert thresholds of the train watch (kads-train `watch`). Each alert is sent once
/// per occurrence.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct WatchCfg {
    /// Hours a train may run before the owner is told it may be stuck.
    pub running_alert_h: f64,
    /// Consecutive refusals with the same reason (train numbers and hashes ignored) before a notice.
    pub repeat_blocks: u32,
    /// Hours a train may be postponed before the owner is told, and the next train is handed off.
    pub postponed_alert_h: f64,
}

impl Default for WatchCfg {
    fn default() -> Self {
        WatchCfg { running_alert_h: 4.0, repeat_blocks: 3, postponed_alert_h: 6.0 }
    }
}

/// `[train.versions]`: the display-version scheme of promoted trains (kads-train `versions`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct VersionsCfg {
    /// Milestone as `[major, minor]`, for example `[0, 4]` for 0.4.x.
    pub milestone: [u32; 2],
    /// Pre-release stage word, for example `"alpha"`.
    pub stage: String,
    /// Cluster-id prefixes that make a promoted train a feature delivery, for example `"Q050-"`.
    #[serde(default)]
    pub feature_cluster_prefixes: Vec<String>,
    /// Branch prefixes that make a merged lane a feature delivery, for example `"feat/050-"`.
    #[serde(default)]
    pub feature_branch_prefixes: Vec<String>,
    /// The first ledger row, used only while the ledger is empty. Without it the first
    /// promotion is refused.
    #[serde(default)]
    pub seed: Option<VersionSeed>,
}

/// `[train.versions.seed]`: an already promoted train the ledger starts from.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct VersionSeed {
    /// Train name, as the fix base names it.
    pub train: String,
    /// Promoted commit of that train.
    pub sha: String,
    /// Feature train number of the seed version.
    pub feature_train: u32,
    /// Revision of the seed version.
    pub revision: u32,
}

/// One configured train list file (`[train] baseline_file`, `exclude_file` or `first_file`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrainListFile {
    /// The key, e.g. `baseline_file`.
    pub key: &'static str,
    /// The value as written in repo.toml.
    pub value: String,
    /// Where the train reads it: an absolute value as is, a relative one under `[repo] path`.
    pub path: std::path::PathBuf,
}

impl TrainCfg {
    /// The list files that are set (an empty value is no list), resolved against `repo_path`
    /// exactly as the train reads them (D-99).
    pub fn list_files(&self, repo_path: &std::path::Path) -> Vec<TrainListFile> {
        [("baseline_file", &self.baseline_file), ("exclude_file", &self.exclude_file), ("first_file", &self.first_file)]
            .into_iter()
            .filter(|(_, v)| !v.trim().is_empty())
            .map(|(key, v)| TrainListFile { key, value: v.clone(), path: resolve_list_file(repo_path, v) })
            .collect()
    }

    /// One line per set list file whose file does not exist, naming the key, the value and the
    /// path it resolved to. Empty when every set file is there.
    pub fn missing_list_files(&self, repo_path: &std::path::Path) -> Vec<String> {
        self.list_files(repo_path)
            .into_iter()
            .filter(|f| !f.path.is_file())
            .map(|f| {
                format!(
                    "[train] {} = \"{}\" resolves to {}, which does not exist (a relative path is under [repo] path; use an absolute path for a file elsewhere)",
                    f.key,
                    f.value,
                    f.path.display()
                )
            })
            .collect()
    }
}

impl TrainCfg {
    /// `after_promote_timeout` as a duration; the 30-minute default when it does not parse or is not
    /// above zero (`kads config check` refuses both).
    pub fn after_promote_timeout(&self) -> std::time::Duration {
        crate::timeutil::parse_duration(&self.after_promote_timeout)
            .ok()
            .and_then(|d| d.to_std().ok())
            .filter(|d| !d.is_zero())
            .unwrap_or(std::time::Duration::from_secs(30 * 60))
    }
}

/// The `{name}` placeholders in `text` (the text between a `{` and the next `}`).
pub fn placeholders(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(i) = rest.find('{') {
        let after = &rest[i + 1..];
        match after.find('}') {
            Some(j) => {
                out.push(after[..j].to_string());
                rest = &after[j + 1..];
            }
            None => break,
        }
    }
    out
}

/// A train list file's path: `value` (trimmed) as is when absolute, else under `repo_path`.
pub fn resolve_list_file(repo_path: &std::path::Path, value: &str) -> std::path::PathBuf {
    repo_path.join(value.trim())
}

impl Default for TrainCfg {
    fn default() -> Self {
        TrainCfg {
            min_candidates: 25,
            max_wait_h: 24.0,
            max_merges: 40,
            cohort_max_wait_h: 24.0,
            max_reverts: 6,
            bisect_per_run: 2,
            bar_command: String::new(),
            full_build_command: String::new(),
            alone_command: String::new(),
            bar_jobs: 8,
            bar_jobs_floor: 2,
            baseline_file: String::new(),
            exclude_file: String::new(),
            first_file: String::new(),
            generated_files: Vec::new(),
            worktree: String::new(),
            doctor_streak: 2,
            doctor_max_exclusions: 3,
            process_rss_mb: 0,
            versions: None,
            handoff: HandoffCfg::default(),
            watch: None,
            freshness: None,
            freshen_skip_merged: false,
            remove_merged_worktrees: false,
            max_port_attempts: 3,
            scan_factor: 3,
            max_bar_runs: 3,
            union_files: Vec::new(),
            after_promote: None,
            after_promote_timeout: "30m".into(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct Resources {
    pub ram_floor_gb: f64,
    pub ram_floor_gaming_gb: f64,
    pub gaming_command: Vec<String>,
    pub disk_floor_gb: f64,
    pub disk_path: String,
    /// D-163: on btrfs, the least metadata headroom (free space in metadata chunks plus half the
    /// unallocated space, for DUP) before new fix, review and train starts stop. 0 turns it off.
    pub btrfs_metadata_floor_gb: f64,
    /// D-163: on btrfs, the least device space not yet allocated to chunks before new starts stop.
    /// 0 turns it off.
    pub btrfs_unallocated_floor_gb: f64,
    /// D-176: hold every new start while the last network probe found none of
    /// `network_probe_hosts` reachable. The live supervisor probes; false turns probe and gate off.
    pub network_gate: bool,
    /// D-176: `host:port` pairs the probe resolves and connects to; any one answering means up.
    pub network_probe_hosts: Vec<String>,
    /// D-176: least seconds between two probes.
    pub network_probe_every_s: u64,
}

impl Default for Resources {
    fn default() -> Self {
        Resources {
            ram_floor_gb: 6.0,
            ram_floor_gaming_gb: 12.0,
            gaming_command: Vec::new(),
            disk_floor_gb: 40.0,
            disk_path: String::new(),
            btrfs_metadata_floor_gb: 2.0,
            btrfs_unallocated_floor_gb: 5.0,
            network_gate: true,
            network_probe_hosts: vec!["api.anthropic.com:443".into(), "api.openai.com:443".into()],
            network_probe_every_s: 60,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct Paths {
    pub state_dir: String,
    pub runs_dir: String,
    pub prompts_dir: String,
    pub legacy_dir: String,
}

impl Default for Paths {
    fn default() -> Self {
        Paths {
            state_dir: "state".into(),
            runs_dir: "runs".into(),
            prompts_dir: "prompts".into(),
            legacy_dir: String::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct ReportCfg {
    pub dir: String,
}

impl Default for ReportCfg {
    fn default() -> Self {
        ReportCfg { dir: "docs/kads-reports".into() }
    }
}

/// `[repair]` (D-58): the verification a model-supplied train repair must pass before it is queued.
/// The command lines and file lists are config, never model text. The default is off: every list
/// is empty and `enabled` is false, so a queue attempt is refused until the table is written.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct RepairCfg {
    /// Master switch. False refuses `queue_repair` and `checkout` with a message naming the table.
    pub enabled: bool,
    /// Argv lists run in the repair worktree before each build (for example submodule prep).
    pub prep: Vec<Vec<String>>,
    /// Build directory, relative to the repair worktree.
    pub build_dir: String,
    /// Directory the targeted ctest runs in, relative to the repair worktree.
    pub tests_dir: String,
    /// Parallel jobs for `cmake --build` (passed as `-j<n>`).
    pub build_jobs: u32,
    /// Parallel jobs for the targeted ctest (`-j<n>`).
    pub ctest_jobs: u32,
    /// Per-test ctest timeout, seconds (`--timeout`).
    pub ctest_timeout_s: u32,
    /// Timeout for each verification command, seconds.
    pub check_timeout_s: u64,
    /// Gate scripts that always run first, in order (relative to the repair worktree).
    pub gate_checks: Vec<String>,
    /// Gate scripts a model-supplied `kind = "gate"` check may name.
    pub allowed_gates: Vec<String>,
    /// Files a repair may touch that count as declarations rather than behaviour (exempt from the
    /// targeted-ctest rule).
    pub metadata_files: Vec<String>,
    /// Path prefix whose files are docs (exempt from the targeted-ctest rule).
    pub docs_prefix: String,
    /// Files under this prefix whose basename contains a marker are gate enforcement: refused.
    pub protected_prefix: String,
    /// Basename markers that make a protected file gate enforcement.
    pub gate_name_markers: Vec<String>,
    /// Directory holding repair worktrees (`checkout`). Empty refuses checkout.
    pub trees_dir: String,
    /// Sandbox profile (sandboxes.toml) every repair check runs under, with the repair worktree as
    /// its writable worktree. Empty runs the checks unjailed (the D-58 behaviour). `enabled = true`
    /// requires a profile (validate.rs).
    pub sandbox: String,
    /// Environment values set for each jailed check, after the profile's `env.allow` names. Ignored
    /// when `sandbox` is empty. Values are literal: a path here must be readable inside the profile.
    pub env: BTreeMap<String, String>,
    /// Pipeline step a verified repair is reviewed at before the train may apply it (stream/train: every
    /// supervisor repair is reviewed by a different model). Empty: a verified repair is pending at once,
    /// as before. Set: the repair waits as `review` until that step's unit accepts it.
    pub review_step: String,
    /// Review rounds per repair lineage: a rejected repair goes back to the supervisor with the review,
    /// and after this many rejections the next is held and a person is told.
    pub max_review_rounds: u32,
}

/// `[build_pool]` (D-66): the build slots that fix and review-with-build sessions and the merge
/// train share, and the make parallelism each build is given. Values follow the Python build pool
/// (bunny/jobserver.py). Unlike the Python clamps, a value out of range is a validation error.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct BuildPoolCfg {
    /// Extra make jobs shared by the running builds (the Python `tokens`).
    pub tokens: u32,
    /// Builds that may run at once (1 or more). A build is a fix-role session, a review session on
    /// a lane with the `build` flag, or the merge train.
    pub max_builds: u32,
    /// Total jobs across the pool: `max_builds` plus `tokens`.
    pub max_jobs: u32,
    /// Free memory the pool keeps; below it, tokens retire at `reserve_gb_per_token` each.
    pub min_free_gb: f64,
    /// Memory that one token is worth under pressure (must be above zero).
    pub reserve_gb_per_token: f64,
    /// Niceness of build work. Parsed only: KADS does not wrap sessions in `nice`.
    pub nice: u32,
}

impl Default for BuildPoolCfg {
    fn default() -> Self {
        BuildPoolCfg { tokens: 4, max_builds: 2, max_jobs: 6, min_free_gb: 4.0, reserve_gb_per_token: 1.0, nice: 10 }
    }
}

impl Default for RepairCfg {
    fn default() -> Self {
        RepairCfg {
            enabled: false,
            prep: Vec::new(),
            build_dir: "build".into(),
            tests_dir: "build/tests".into(),
            build_jobs: 12,
            ctest_jobs: 1,
            ctest_timeout_s: 900,
            check_timeout_s: 1800,
            gate_checks: Vec::new(),
            allowed_gates: Vec::new(),
            metadata_files: Vec::new(),
            docs_prefix: "docs/".into(),
            protected_prefix: "tests/".into(),
            gate_name_markers: vec!["gate".into(), "ratchet".into()],
            trees_dir: String::new(),
            sandbox: String::new(),
            env: BTreeMap::new(),
            review_step: String::new(),
            max_review_rounds: 3,
        }
    }
}
