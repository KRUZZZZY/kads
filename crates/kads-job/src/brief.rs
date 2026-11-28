//! The brief a fix session receives.
//!
//! The template is a file: `<cfg.dir>/<repo.paths.prompts_dir>/fix.md` when it exists. The
//! built-in [`DEFAULT_FIX_TEMPLATE`] is only the fallback (F-237). Placeholders are expanded in
//! one pass, so text inserted for one placeholder is never expanded again.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, Result};
use kads_core::config::policy::SmallFix;
use kads_core::config::{ConfigSet, Role};
use kads_core::model::{BlockCategory, UnitKind, Verdict};
use kads_core::prompt::{append_adapter_parts, compose_role, render_composition_in, Composition, PromptContext};
use kads_core::records::Unit;
use kads_store::Store;
use serde_json::{json, Map, Value};

use crate::dossier;
use crate::review::{allowed, ReviewKind};
use crate::review_job;
use crate::run;

/// The output-format part a review prompt gets when its text does not render `brief.output_format`
/// itself (the same rule as the placeholder template's `{output_format}`).
const OUTPUT_FORMAT_PART: &str = "## Required answer\n\n{{ brief.output_format }}\n";

/// Each rules file is cut to this many characters before it goes into the brief.
const RULES_CAP: usize = 6000;

/// Fallback fix template. The same placeholders work in a prompts file.
pub const DEFAULT_FIX_TEMPLATE: &str = r#"# Fix session: {unit_id}

You are working on one unit of work in {product}.

Unit {unit_id} ({kind}): {title}

## The problem

{text}

## Acceptance

{acceptance}

## Rules for this repository

{rules}

## Notes from the pipeline

{notes}

## What to do

1. Work only on branch `{branch}` in this worktree. The fix base `{base}` is already merged in.
2. Read the problem first. Make the smallest change that fixes it.
3. Add or change a regression test under tests/. It must fail without your product change and pass with it.
4. Commit your work on this branch. Leave the worktree clean: no uncommitted or untracked files.
5. Write the report to `{report_path}`. Its first line must be one of: {verdict_words}. The report must contain a "Self-check" section that says what you ran and what it showed.

Do not weaken, skip or delete tests or gates. Do not push.
"#;

/// Path of the fix prompts file (it may not exist).
pub fn template_path(cfg: &ConfigSet) -> PathBuf {
    cfg.dir.join(&cfg.repo.paths.prompts_dir).join("fix.md")
}

/// The repository root: `repo.path`, resolved against the config directory when relative.
pub fn repo_path(cfg: &ConfigSet) -> PathBuf {
    let p = PathBuf::from(&cfg.repo.repo.path);
    if p.is_absolute() {
        p
    } else {
        cfg.dir.join(p)
    }
}

/// The template in use: the prompts file when present, else the built-in default.
pub fn fix_template(cfg: &ConfigSet) -> String {
    fs::read_to_string(template_path(cfg)).unwrap_or_else(|_| DEFAULT_FIX_TEMPLATE.to_string())
}

/// The full brief for one fix session, from the placeholder template.
pub fn fix_brief(cfg: &ConfigSet, unit: &Unit, branch: &str, base: &str, notes: &str) -> String {
    let template = fix_template(cfg);
    expand(&template, &fix_vars(cfg, unit, branch, base, notes))
}

/// What a fix brief is built from besides the unit: the branch, the fix base, the notes of earlier
/// rounds, and the paths of this run (the worktree and the run's logs folder). `adapter` is the kind of
/// the session's runner (`claude`, `opencode`, ...) and `model` its model; both pick the
/// `prompt_by_adapter` files of the role and the Claude commit trailer (D-61). Empty when unknown.
pub struct FixBrief<'a> {
    pub branch: &'a str,
    pub base: &'a str,
    pub notes: &'a str,
    pub worktree: &'a Path,
    pub logs: &'a Path,
    pub adapter: &'a str,
    pub model: &'a str,
}

/// Whether a role of `engine` declares a prompt, so its brief comes from prompt files (D-55).
pub fn has_prompt(cfg: &ConfigSet, engine: &str) -> bool {
    prompted_role(cfg, engine).is_some()
}

/// The composed prompt parts of a fix brief: the role's prompt, then the `prompt_by_adapter` files for
/// `adapter` (D-61). The brief and the run's record of its sources both use it.
fn fix_composition(cfg: &ConfigSet, role: &Role, unit_id: &str, adapter: &str) -> Result<Composition> {
    let mut comp = compose_role(cfg, &role.name, unit_id).map_err(|e| anyhow!(e))?;
    append_adapter_parts(cfg, role, adapter, &mut comp).map_err(|e| anyhow!(e))?;
    Ok(comp)
}

/// What `fix-template.md` records for a run (D-55 follow-up). With a `builtin:fix` prompt the brief is
/// built from prompt files, so the record lists those files in composition order. Without one it is
/// the placeholder template, as before.
pub fn fix_template_record(cfg: &ConfigSet, unit_id: &str, adapter: &str) -> String {
    let Some(role) = prompted_role(cfg, "builtin:fix") else {
        return fix_template(cfg);
    };
    match fix_composition(cfg, role, unit_id, adapter) {
        Ok(comp) => {
            let mut out = format!("# Prompt files the brief was composed from (role `{}`)\n\n", role.name);
            for (source, _) in &comp.parts {
                out.push_str(&format!("- {source}\n"));
            }
            out
        }
        Err(e) => format!("# The prompt files could not be listed: {e}\n"),
    }
}

/// The brief for one fix session at `round` (D-55). A `builtin:fix` role that declares a prompt gives
/// the brief: its prompt files, then the files its `prompt_by_adapter` lists for the session's adapter
/// (D-61), rendered with the unit's closed context, the values of [`fix_vars`] as `brief`, and the
/// unit's `data` carrying the worktree, the logs folder, the branch, the base and the model (the keys
/// the ported prompts read). Without a prompt this is exactly [`fix_brief`].
pub fn fix_brief_for(cfg: &ConfigSet, store: &Store, unit: &Unit, input: &FixBrief, round: u32) -> Result<String> {
    let Some(role) = prompted_role(cfg, "builtin:fix") else {
        return Ok(fix_brief(cfg, unit, input.branch, input.base, input.notes));
    };
    let comp = fix_composition(cfg, role, &unit.id, input.adapter)?;
    let vars = fix_vars(cfg, unit, input.branch, input.base, input.notes);
    let data = vec![
        ("worktree", json!(input.worktree.display().to_string())),
        ("logs", json!(input.logs.display().to_string())),
        ("branch", json!(input.branch)),
        ("base", json!(input.base)),
        ("model", json!(input.model)),
    ];
    let bc = BriefCtx { round, brief: brief_object(&vars), data };
    render_brief(cfg, store, &role.name, comp, unit, bc)
}

/// What a pairing lane's duet renders its turn prompts against (D-61, D-65): the unit's closed context
/// for the fix role, with the worktree, logs folder, branch and base under `unit.data`, as the fix brief
/// has them. `None` when the context cannot be built; the duet then reports the missing context itself.
#[allow(clippy::too_many_arguments)]
pub fn duet_input(
    cfg: &ConfigSet,
    store: &Store,
    unit: &Unit,
    worktree: &Path,
    logs: &Path,
    branch: &str,
    base: &str,
    round: u32,
) -> Option<kads_adapters::DuetInput> {
    let role = cfg.roles.role.iter().find(|r| r.engine == "builtin:fix").map_or("fix", |r| r.name.as_str());
    let step = cfg.pipeline.step.iter().find(|s| s.role == role).map(|s| s.name.as_str()).unwrap_or("");
    let mut unit = unit.clone();
    if !unit.data.is_object() {
        unit.data = json!({});
    }
    if let Value::Object(map) = &mut unit.data {
        map.insert("worktree".to_string(), json!(worktree.display().to_string()));
        map.insert("logs".to_string(), json!(logs.display().to_string()));
        map.insert("branch".to_string(), json!(branch));
        map.insert("base".to_string(), json!(base));
    }
    let mut ctx: PromptContext = dossier::prompt_context(store, cfg, &unit, role, step, "").ok()?;
    ctx.round = round;
    Some(kads_adapters::DuetInput { prompt_context: Box::new(ctx), lead_sandbox_prefix: None })
}

/// The prompt a built-in role's session would receive for `unit` (`kads prompt render`, D-55): the
/// brief a fix or review session is given, computed from the unit as it stands. A review preview
/// reads no diff: its diffstat is empty, and the range is the head the unit recorded.
pub fn preview_builtin(cfg: &ConfigSet, store: &Store, unit: &Unit, engine: &str) -> Result<String> {
    let repo = repo_path(cfg);
    let base = run::fix_base(cfg, store);
    let branch = unit.branch.clone().unwrap_or_else(|| run::branch_for(cfg, unit));
    match engine {
        "builtin:fix" => {
            let round = unit.round + 1;
            let wt = run::worktree_path(cfg, &repo, &unit.id);
            let logs = cfg.dir.join(&cfg.repo.paths.runs_dir).join(format!("{}.r{round}", run::slug(&unit.id))).join("logs");
            let input = FixBrief {
                branch: &branch,
                base: &base,
                notes: &run::notes_of(unit),
                worktree: &wt,
                logs: &logs,
                adapter: "",
                model: "",
            };
            fix_brief_for(cfg, store, unit, &input, round)
        }
        "builtin:review" => {
            let wt = review_job::worktree_of(cfg, &repo, unit);
            let head = unit.data.get("head_after").and_then(Value::as_str).unwrap_or("HEAD").to_string();
            let kind = review_job::review_kind(unit);
            let verdicts = allowed(kind, cfg.policy.review.small_fix.enabled);
            let reviews = unit.data.get("reviews").and_then(Value::as_array).cloned().unwrap_or_default();
            let input = ReviewBrief {
                kind,
                branch: &branch,
                base: &base,
                head: &head,
                worktree: &wt,
                diffstat: "",
                verdicts: &verdicts,
                small_fix: &cfg.policy.review.small_fix,
                evidence_regex: &cfg.policy.review.evidence_regex,
                negctl: unit.data.get("negctl"),
                reviews: &reviews,
                unfounded: None,
            };
            review_brief_for(cfg, store, unit, &input, unit.round)
        }
        other => Err(anyhow!("engine `{other}` has no prompt preview")),
    }
}

/// The values the fix template receives, by placeholder name.
fn fix_vars(cfg: &ConfigSet, unit: &Unit, branch: &str, base: &str, notes: &str) -> Vec<(&'static str, String)> {
    let notes = if notes.trim().is_empty() { "(none)" } else { notes.trim() };
    let report_path = format!(
        "{}/cluster-{}.md",
        cfg.repo.report.dir.trim_end_matches('/'),
        unit.id
    );
    let verdict_words = match unit.kind {
        UnitKind::Feature => "IMPLEMENTED, BLOCKED",
        _ => "FIXED, ALREADY-FIXED, FALSE-POSITIVE, NEEDS-CONTEXT, BLOCKED",
    };
    vec![
        ("unit_id", unit.id.clone()),
        ("title", unit.title.clone()),
        ("kind", unit.kind.as_str().to_string()),
        ("text", text_field(unit, &["text", "goal"])),
        ("acceptance", text_field(unit, &["acceptance"])),
        ("notes", notes.to_string()),
        ("rules", rules_text(cfg)),
        ("report_path", report_path),
        ("verdict_words", verdict_words.to_string()),
        ("branch", branch.to_string()),
        ("base", base.to_string()),
        ("product", cfg.repo.product.description.clone()),
    ]
}

fn text_field(unit: &Unit, keys: &[&str]) -> String {
    keys.iter()
        .find_map(|k| unit.data.get(*k).and_then(|v| v.as_str()))
        .unwrap_or("")
        .to_string()
}

/// Each configured rules file, read from the repository. Missing files are skipped.
fn rules_text(cfg: &ConfigSet) -> String {
    let root = repo_path(cfg);
    let mut out = String::new();
    for file in &cfg.repo.rules.files {
        let Ok(text) = fs::read_to_string(root.join(file)) else {
            continue;
        };
        out.push_str(&format!("### {file}\n\n"));
        out.extend(text.chars().take(RULES_CAP));
        if text.chars().count() > RULES_CAP {
            out.push_str("\n[truncated]");
        }
        out.push_str("\n\n");
    }
    if out.is_empty() {
        "(no rules files found)".to_string()
    } else {
        out
    }
}

/// Replace `{name}` for each known name, in one pass. Unknown braces are copied unchanged.
fn expand(template: &str, vars: &[(&str, String)]) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find('{') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        let Some(end) = after.find('}') else {
            out.push_str(&rest[start..]);
            return out;
        };
        let name = &after[..end];
        match vars.iter().find(|kv| kv.0 == name) {
            Some(kv) => out.push_str(&kv.1),
            None => {
                out.push('{');
                out.push_str(name);
                out.push('}');
            }
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    out
}

/// Built-in review template. The same placeholders work in a prompts file (`review.md`).
pub const DEFAULT_REVIEW_TEMPLATE: &str = r#"# Review: {unit_id}

You did not write this code. Verify, do not trust.

Unit {unit_id} ({kind}): {title}

{focus}

## What you are reviewing

Branch `{branch}` in this worktree. The whole range under review is `{range}`:

{diffstat}

Read the whole range, not only the last commit. Run the checks you need. Do not rely on the fixer's report: it may be wrong.

## Verdicts

Give exactly one of: {verdicts}.

## Blocking findings

A rejection lists blocking findings. Each one has a category from this closed list: {categories}. Each one must also cite evidence: {evidence_rule}

A finding without valid evidence is only a note. A note does not block.

## Small fixes

{small_fix}

Never weaken tests or gates. Do not remove or weaken assertions, do not skip, disable or delete tests, do not edit the gate or baseline files. A fix that does any of this is dropped, and the unit goes back to its fixer.

## Negative control

{negctl}

## Earlier reviews of this unit

{previous_reviews}

{unfounded}

## Required answer

{output_format}
"#;

/// What the review brief is built from, besides the unit itself.
pub struct ReviewBrief<'a> {
    pub kind: ReviewKind,
    pub branch: &'a str,
    pub base: &'a str,
    pub head: &'a str,
    /// The unit's worktree (the reviewed checkout).
    pub worktree: &'a Path,
    pub diffstat: &'a str,
    pub verdicts: &'a [Verdict],
    pub small_fix: &'a SmallFix,
    pub evidence_regex: &'a str,
    /// The `negctl` record the pipeline stored on the unit, if any.
    pub negctl: Option<&'a Value>,
    /// The unit's earlier review summaries (`data.reviews`); only the last three are used.
    pub reviews: &'a [Value],
    /// The reviewer's own previous answer, when its rejection had no valid evidence.
    pub unfounded: Option<&'a str>,
}

/// Path of the review prompts file (it may not exist).
pub fn review_template_path(cfg: &ConfigSet) -> PathBuf {
    cfg.dir.join(&cfg.repo.paths.prompts_dir).join("review.md")
}

/// The review brief for one unit. The template is `review.md` when present, else the built-in
/// [`DEFAULT_REVIEW_TEMPLATE`]. A template without `{output_format}` gets it appended, so the
/// reviewer always knows the answer format it is parsed with.
pub fn review_brief(cfg: &ConfigSet, unit: &Unit, input: &ReviewBrief) -> String {
    let mut template = fs::read_to_string(review_template_path(cfg))
        .unwrap_or_else(|_| DEFAULT_REVIEW_TEMPLATE.to_string());
    if !template.contains("{output_format}") {
        template.push_str("\n\n## Required answer\n\n{output_format}\n");
    }
    expand(&template, &review_vars(cfg, unit, input))
}

/// The brief for one review at `round` (D-55). A `builtin:review` role that declares a prompt gives
/// the brief: its prompt files, rendered with the unit's closed context and the values of
/// [`review_vars`] as `brief`; the answer format is appended when the prompt does not render
/// `brief.output_format`. Without one this is exactly [`review_brief`].
pub fn review_brief_for(
    cfg: &ConfigSet,
    store: &Store,
    unit: &Unit,
    input: &ReviewBrief,
    round: u32,
) -> Result<String> {
    let Some(role) = prompted_role(cfg, "builtin:review") else {
        return Ok(review_brief(cfg, unit, input));
    };
    let mut comp = compose_role(cfg, &role.name, &unit.id).map_err(|e| anyhow!(e))?;
    if !comp.parts.iter().any(|(_, text)| text.contains("brief.output_format")) {
        comp.parts.push(("builtin:output_format".to_string(), OUTPUT_FORMAT_PART.to_string()));
    }
    let vars = review_vars(cfg, unit, input);
    let small_fix = &input.small_fix;
    let (base_sha, range_text) = review_range(unit, input);
    // The ported QA prompts read `unit.data.kind` as the review kind (fix | claim | feature), not the
    // unit kind a trigger may have stored under the same key.
    let kind = match input.kind {
        ReviewKind::Fix => "fix",
        ReviewKind::Claim => "claim",
        ReviewKind::FeatureCode | ReviewKind::FeatureVerify => "feature",
    };
    let fixer_model = unit.data.get("fixer_model").and_then(Value::as_str).unwrap_or("");
    let data = vec![
        ("worktree", json!(input.worktree.display().to_string())),
        ("branch", json!(input.branch)),
        ("base", json!(input.base)),
        ("base_sha", json!(base_sha)),
        ("range_text", json!(range_text)),
        ("kind", json!(kind)),
        ("fixer_label", json!(model_label(fixer_model))),
        ("head_after", json!(input.head)),
        ("diff_stat", json!(input.diffstat)),
        // D-182: the unfounded-rejection warning renders only on the engine's own retry of that
        // review (`input.unfounded`), never from a stale `data.qa_unfounded`.
        (
            "qa_unfounded",
            if input.unfounded.is_some() {
                unit.data.get("qa_unfounded").cloned().unwrap_or(Value::Null)
            } else {
                Value::Null
            },
        ),
        (
            "small_fix",
            json!({
                "enabled": small_fix.enabled,
                "commits": small_fix.commits,
                "product_lines": small_fix.product_lines,
                "product_files": small_fix.product_files,
                "test_lines": small_fix.test_lines,
                "test_files": small_fix.test_files,
            }),
        ),
    ];
    let bc = BriefCtx { round, brief: brief_object(&vars), data };
    render_brief(cfg, store, &role.name, comp, unit, bc)
}

/// Where the branch left the fix line and the text that names the whole change (PY `branch_base` and
/// `range_text`): the merge-base of the reviewed head and the fix base, the commits from it to the
/// head, and, when an earlier round already had commits, what this round added. Git failures leave
/// the configured base and an empty commit list; the brief still names the range.
fn review_range(unit: &Unit, input: &ReviewBrief) -> (String, String) {
    let git = |args: &[&str]| crate::checks::git(input.worktree, args).ok().map(|s| s.trim().to_string());
    let base_sha = git(&["merge-base", input.head, input.base])
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| input.base.to_string());
    let short = |sha: &str| sha.chars().take(12).collect::<String>();
    let commits = git(&["log", "--reverse", "--format=%h %s", &format!("{base_sha}..{}", input.head)]).unwrap_or_default();
    let mut text = format!("the whole change is {}..{} (branch base to tip):", short(&base_sha), short(input.head));
    for line in commits.lines() {
        text.push_str("\n  ");
        text.push_str(line);
    }
    let head_before = unit.data.get("head_before").and_then(Value::as_str).unwrap_or("");
    if !head_before.is_empty() && head_before != base_sha {
        let round = git(&["log", "--reverse", "--format=%h %s", &format!("{head_before}..{}", input.head)]).unwrap_or_default();
        text.push_str(&format!(
            "\nThis round added {}..{}: {}\nJudge, build and prove (reverse the product hunks) against the WHOLE change, not only this round.",
            short(head_before),
            short(input.head),
            round.lines().collect::<Vec<_>>().join("; ")
        ));
    }
    (base_sha, text)
}

/// A readable name for the model that built a change (PY `MODEL_LABEL`). An unknown id is shown as it is.
fn model_label(model: &str) -> String {
    let name = model.rsplit('/').next().unwrap_or(model);
    match name {
        "gpt-6-luna" => "GPT-6 Luna".to_string(),
        "claude-haiku-5-5" => "Claude Haiku 5.5".to_string(),
        "claude-sonnet-5-5" => "Claude Sonnet 5.5".to_string(),
        "claude-opus-5-5" => "Claude Opus 5.5".to_string(),
        "deepseek-v4.1-flash" | "deepseek-v4.1-flash-free" => "DeepSeek V4.1 Flash".to_string(),
        "" => "model".to_string(),
        other => other.to_string(),
    }
}

/// The values the review template receives, by placeholder name.
fn review_vars(cfg: &ConfigSet, unit: &Unit, input: &ReviewBrief) -> Vec<(&'static str, String)> {
    let verdicts: Vec<&str> = input.verdicts.iter().map(|v| v.as_str()).collect();
    let categories: Vec<&str> = BlockCategory::ALL.iter().map(|c| c.as_str()).collect();
    vec![
        ("unit_id", unit.id.clone()),
        ("title", unit.title.clone()),
        ("kind", unit.kind.as_str().to_string()),
        ("focus", focus_text(input.kind).to_string()),
        ("branch", input.branch.to_string()),
        ("range", format!("{}..{}", input.base, input.head)),
        ("diffstat", diffstat_text(input.diffstat)),
        ("verdicts", verdicts.join(", ")),
        ("categories", categories.join(", ")),
        ("evidence_rule", evidence_rule_text(input.evidence_regex)),
        ("small_fix", small_fix_text(input.small_fix)),
        ("negctl", negctl_text(input.negctl)),
        ("previous_reviews", previous_reviews_text(input.reviews)),
        ("unfounded", unfounded_text(input.unfounded)),
        ("output_format", output_format_text()),
        ("product", cfg.repo.product.description.clone()),
    ]
}

/// The first role that runs `engine` and declares a prompt. A built-in engine has no agent, so the
/// role's prompt files are the whole session prompt.
fn prompted_role<'a>(cfg: &'a ConfigSet, engine: &str) -> Option<&'a Role> {
    cfg.roles.role.iter().find(|r| r.engine == engine && !r.prompt.0.is_empty())
}

/// The `brief` object: every value of a built-in template, by name.
fn brief_object(vars: &[(&str, String)]) -> Value {
    let map: Map<String, Value> = vars.iter().map(|(k, v)| ((*k).to_string(), Value::String(v.clone()))).collect();
    Value::Object(map)
}

/// What a built-in brief adds to the closed context: the round, the `brief` object, and the
/// unit `data` keys the ported prompts read (set on a copy of the unit; the stored unit is not
/// changed).
struct BriefCtx {
    round: u32,
    brief: Value,
    data: Vec<(&'static str, Value)>,
}

/// Render a built-in engine's composed prompt. The context is the unit's closed context at
/// `bc.round` (the same one `kads prompt render` shows), with `bc.brief` and `bc.data` set.
/// Includes resolve against the config directory.
fn render_brief(cfg: &ConfigSet, store: &Store, role: &str, comp: Composition, unit: &Unit, bc: BriefCtx) -> Result<String> {
    let mut unit = unit.clone();
    if !unit.data.is_object() {
        unit.data = json!({});
    }
    if let Value::Object(map) = &mut unit.data {
        for (key, value) in bc.data {
            map.insert(key.to_string(), value);
        }
    }
    let step = cfg.pipeline.step.iter().find(|s| s.role == role).map(|s| s.name.as_str()).unwrap_or("");
    let mut ctx: PromptContext = dossier::prompt_context(store, cfg, &unit, role, step, "")?;
    ctx.round = bc.round;
    ctx.brief = bc.brief;
    let rendered = render_composition_in(&comp, &ctx, Some(&cfg.dir)).map_err(|e| anyhow!(e))?;
    // A prompt file opens with its comment block, which renders as blank lines; the brief starts at its text.
    Ok(rendered.text.trim_start_matches(['\n', '\r']).to_string())
}

fn focus_text(kind: ReviewKind) -> &'static str {
    match kind {
        ReviewKind::Fix => {
            "Check that the change fixes the reported problem and that the regression test fails without the product change."
        }
        ReviewKind::Claim => "Decide whether the claimed problem is real in the code on this branch.",
        ReviewKind::FeatureCode => {
            "Code verifier: correctness, realtime safety, undo, gates, registrations and licensing. The feature verifier checks the acceptance criteria next, so do not judge those here."
        }
        ReviewKind::FeatureVerify => {
            "Feature verifier: every acceptance criterion is met and tested, the GUI and the agent path run through one command, and one undo step reverts it."
        }
    }
}

fn diffstat_text(stat: &str) -> String {
    let trimmed = stat.trim();
    if trimmed.is_empty() {
        "(no changes in the range)".to_string()
    } else {
        format!("```\n{trimmed}\n```")
    }
}

fn evidence_rule_text(regex: &str) -> String {
    format!(
        "the evidence must match the pattern `{regex}`: a path and line such as `src/x.rs:12`, or an exit code such as `exit 1`, `rc 0` or `ctest 3`."
    )
}

fn small_fix_text(limits: &SmallFix) -> String {
    if limits.enabled {
        format!(
            "You may make one small fix yourself, commit it on this branch and give ACCEPT-FIXED. \
             The limits are: at most {} commits; at most {} changed lines in at most {} product files; \
             at most {} changed lines in at most {} test files. Lock files, the baseline file and the \
             gate command files are off limits. If a fix would exceed a limit, reject with REWORK instead. \
             A fix that breaks a limit is dropped.",
            limits.commits, limits.product_lines, limits.product_files, limits.test_lines, limits.test_files
        )
    } else {
        "Small fixes are disabled. Do not commit and do not edit files. ACCEPT-FIXED is not available.".to_string()
    }
}

fn negctl_text(negctl: Option<&Value>) -> String {
    let Some(record) = negctl else {
        return "No negative-control result is recorded for this unit.".to_string();
    };
    // Verdicts are externally tagged: {"Proven": {"detail": ...}}.
    let verdict = record
        .get("verdict")
        .and_then(Value::as_object)
        .and_then(|o| o.iter().next())
        .map_or_else(
            || "unknown".to_string(),
            |(name, body)| {
                let text = body
                    .get("detail")
                    .or_else(|| body.get("reason"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                format!("{name}: {text}")
            },
        );
    format!(
        "The pipeline's negative control says {verdict}. The tests must fail without the product change and pass with it."
    )
}

fn previous_reviews_text(reviews: &[Value]) -> String {
    if reviews.is_empty() {
        return "None yet.".to_string();
    }
    let start = reviews.len().saturating_sub(3);
    reviews[start..]
        .iter()
        .map(|r| {
            let text = |key: &str| r.get(key).and_then(Value::as_str).unwrap_or("").to_string();
            let round = r.get("round").map_or_else(|| "?".to_string(), Value::to_string);
            format!("- round {round}, {}: {}", text("verdict"), text("summary"))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn unfounded_text(quote: Option<&str>) -> String {
    match quote {
        None => String::new(),
        Some(q) => format!(
            "## Your previous answer\n\nYour rejection had no valid evidence. Give file:line or exit-code evidence for each rejection, or accept with notes.\n\n```\n{}\n```",
            q.trim()
        ),
    }
}

fn output_format_text() -> String {
    r#"End your answer with one fenced JSON block. The last JSON block in your answer is the one that is read:

```json
{"verdict": "<one of the verdicts above>", "summary": "<one or two sentences>", "blocking": [{"category": "<from the closed list>", "what": "<the finding>", "evidence": "<file:line or exit N>"}], "notes": [], "rework_instructions": "<what the fixer must do, if REWORK>", "fix_commit": null, "focused_tests": [], "fix_summary": "<what your fix changed, if ACCEPT-FIXED>"}
```"#
        .to_string()
}
