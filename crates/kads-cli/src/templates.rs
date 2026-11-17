//! The example configs that `kads init --template` writes, embedded at build time: `classic` is the
//! repository's `examples/zene` directory; `code-review` and `minimal` are whole pipeline instances
//! under `examples/pipelines/`. The two pipeline tables are generated from those directories and a
//! test checks that they still match.

use std::path::Path;

use anyhow::Result;

use crate::change::write_file;

/// (file name, text), in the same order as `kads_core::config::FILES`.
pub const TEMPLATES: [(&str, &str); 10] = [
    (
        "repo.toml",
        include_str!("../../../examples/zene/repo.toml"),
    ),
    (
        "lanes.toml",
        include_str!("../../../examples/zene/lanes.toml"),
    ),
    (
        "providers.toml",
        include_str!("../../../examples/zene/providers.toml"),
    ),
    (
        "accounts.toml",
        include_str!("../../../examples/zene/accounts.toml"),
    ),
    (
        "quotas.toml",
        include_str!("../../../examples/zene/quotas.toml"),
    ),
    (
        "pairings.toml",
        include_str!("../../../examples/zene/pairings.toml"),
    ),
    (
        "tiers.toml",
        include_str!("../../../examples/zene/tiers.toml"),
    ),
    (
        "policy.toml",
        include_str!("../../../examples/zene/policy.toml"),
    ),
    (
        "stages.toml",
        include_str!("../../../examples/zene/stages.toml"),
    ),
    (
        "schedule.toml",
        include_str!("../../../examples/zene/schedule.toml"),
    ),
];


/// The code-review example instance, every file under examples/pipelines/code-review (generated; see the test `embedded_tables_match_the_example_directories`).
pub const CODE_REVIEW: &[(&str, &str)] = &[
    (
        "README.md",
        include_str!("../../../examples/pipelines/code-review/README.md"),
    ),
    (
        "accounts.toml",
        include_str!("../../../examples/pipelines/code-review/accounts.toml"),
    ),
    (
        "agents.toml",
        include_str!("../../../examples/pipelines/code-review/agents.toml"),
    ),
    (
        "agents/clef.md",
        include_str!("../../../examples/pipelines/code-review/agents/clef.md"),
    ),
    (
        "agents/duet-lead.md",
        include_str!("../../../examples/pipelines/code-review/agents/duet-lead.md"),
    ),
    (
        "agents/luna-review.md",
        include_str!("../../../examples/pipelines/code-review/agents/luna-review.md"),
    ),
    (
        "agents/luna.md",
        include_str!("../../../examples/pipelines/code-review/agents/luna.md"),
    ),
    (
        "agents/partner.md",
        include_str!("../../../examples/pipelines/code-review/agents/partner.md"),
    ),
    (
        "lanes.toml",
        include_str!("../../../examples/pipelines/code-review/lanes.toml"),
    ),
    (
        "pairings.toml",
        include_str!("../../../examples/pipelines/code-review/pairings.toml"),
    ),
    (
        "pipeline.toml",
        include_str!("../../../examples/pipelines/code-review/pipeline.toml"),
    ),
    (
        "policy.toml",
        include_str!("../../../examples/pipelines/code-review/policy.toml"),
    ),
    (
        "prompts/fix.md",
        include_str!("../../../examples/pipelines/code-review/prompts/fix.md"),
    ),
    (
        "prompts/integrate.md",
        include_str!("../../../examples/pipelines/code-review/prompts/integrate.md"),
    ),
    (
        "prompts/review.md",
        include_str!("../../../examples/pipelines/code-review/prompts/review.md"),
    ),
    (
        "prompts/scan.md",
        include_str!("../../../examples/pipelines/code-review/prompts/scan.md"),
    ),
    (
        "prompts/supervise.md",
        include_str!("../../../examples/pipelines/code-review/prompts/supervise.md"),
    ),
    (
        "prompts/triage.md",
        include_str!("../../../examples/pipelines/code-review/prompts/triage.md"),
    ),
    (
        "providers.toml",
        include_str!("../../../examples/pipelines/code-review/providers.toml"),
    ),
    (
        "quotas.toml",
        include_str!("../../../examples/pipelines/code-review/quotas.toml"),
    ),
    (
        "repo.toml",
        include_str!("../../../examples/pipelines/code-review/repo.toml"),
    ),
    (
        "roles.toml",
        include_str!("../../../examples/pipelines/code-review/roles.toml"),
    ),
    (
        "sample-task-card.md",
        include_str!("../../../examples/pipelines/code-review/sample-task-card.md"),
    ),
    (
        "sandboxes.toml",
        include_str!("../../../examples/pipelines/code-review/sandboxes.toml"),
    ),
    (
        "scenarios/happy-path.toml",
        include_str!("../../../examples/pipelines/code-review/scenarios/happy-path.toml"),
    ),
    (
        "scenarios/limits-and-timeouts.toml",
        include_str!("../../../examples/pipelines/code-review/scenarios/limits-and-timeouts.toml"),
    ),
    (
        "schedule.toml",
        include_str!("../../../examples/pipelines/code-review/schedule.toml"),
    ),
    (
        "schemas/findings.json",
        include_str!("../../../examples/pipelines/code-review/schemas/findings.json"),
    ),
    (
        "schemas/review.json",
        include_str!("../../../examples/pipelines/code-review/schemas/review.json"),
    ),
    (
        "schemas/supervise.json",
        include_str!("../../../examples/pipelines/code-review/schemas/supervise.json"),
    ),
    (
        "schemas/triage-decision.json",
        include_str!("../../../examples/pipelines/code-review/schemas/triage-decision.json"),
    ),
    (
        "schemas/work-result.json",
        include_str!("../../../examples/pipelines/code-review/schemas/work-result.json"),
    ),
    (
        "stages.toml",
        include_str!("../../../examples/pipelines/code-review/stages.toml"),
    ),
    (
        "tiers.toml",
        include_str!("../../../examples/pipelines/code-review/tiers.toml"),
    ),
];

/// The minimal example instance, every file under examples/pipelines/minimal (generated; see the test `embedded_tables_match_the_example_directories`).
pub const MINIMAL: &[(&str, &str)] = &[
    (
        "README.md",
        include_str!("../../../examples/pipelines/minimal/README.md"),
    ),
    (
        "accounts.toml",
        include_str!("../../../examples/pipelines/minimal/accounts.toml"),
    ),
    (
        "agents.toml",
        include_str!("../../../examples/pipelines/minimal/agents.toml"),
    ),
    (
        "agents/worker.md",
        include_str!("../../../examples/pipelines/minimal/agents/worker.md"),
    ),
    (
        "lanes.toml",
        include_str!("../../../examples/pipelines/minimal/lanes.toml"),
    ),
    (
        "pairings.toml",
        include_str!("../../../examples/pipelines/minimal/pairings.toml"),
    ),
    (
        "pipeline.toml",
        include_str!("../../../examples/pipelines/minimal/pipeline.toml"),
    ),
    (
        "policy.toml",
        include_str!("../../../examples/pipelines/minimal/policy.toml"),
    ),
    (
        "prompts/review.md",
        include_str!("../../../examples/pipelines/minimal/prompts/review.md"),
    ),
    (
        "prompts/work.md",
        include_str!("../../../examples/pipelines/minimal/prompts/work.md"),
    ),
    (
        "providers.toml",
        include_str!("../../../examples/pipelines/minimal/providers.toml"),
    ),
    (
        "quotas.toml",
        include_str!("../../../examples/pipelines/minimal/quotas.toml"),
    ),
    (
        "repo.toml",
        include_str!("../../../examples/pipelines/minimal/repo.toml"),
    ),
    (
        "roles.toml",
        include_str!("../../../examples/pipelines/minimal/roles.toml"),
    ),
    (
        "sandboxes.toml",
        include_str!("../../../examples/pipelines/minimal/sandboxes.toml"),
    ),
    (
        "scenarios/basic.toml",
        include_str!("../../../examples/pipelines/minimal/scenarios/basic.toml"),
    ),
    (
        "schedule.toml",
        include_str!("../../../examples/pipelines/minimal/schedule.toml"),
    ),
    (
        "schemas/review.json",
        include_str!("../../../examples/pipelines/minimal/schemas/review.json"),
    ),
    (
        "schemas/work-result.json",
        include_str!("../../../examples/pipelines/minimal/schemas/work-result.json"),
    ),
    (
        "stages.toml",
        include_str!("../../../examples/pipelines/minimal/stages.toml"),
    ),
    (
        "tiers.toml",
        include_str!("../../../examples/pipelines/minimal/tiers.toml"),
    ),
];

/// What `write_set` did with one file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Written,
    Skipped,
}

/// The templates `kads init --template` accepts.
pub const TEMPLATE_NAMES: [&str; 3] = ["classic", "code-review", "minimal"];

/// The files of a named template: path relative to the home, and text. `classic` is the
/// examples/zene instance; the other two are whole example instances.
pub fn template_files(name: &str) -> Option<&'static [(&'static str, &'static str)]> {
    match name {
        "classic" => Some(&TEMPLATES),
        "code-review" => Some(CODE_REVIEW),
        "minimal" => Some(MINIMAL),
        _ => None,
    }
}

/// Create `home` if needed and write each file that does not exist yet, creating directories
/// for paths such as `prompts/x.md`. With `force`, existing files are overwritten. Nothing is ever
/// deleted.
pub fn write_set(home: &Path, files: &[(&'static str, &'static str)], force: bool) -> Result<Vec<(&'static str, Outcome)>> {
    std::fs::create_dir_all(home)?;
    let mut out = Vec::with_capacity(files.len());
    for (name, text) in files {
        let path = home.join(name);
        if path.exists() && !force {
            out.push((*name, Outcome::Skipped));
            continue;
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        write_file(&path, text)?;
        out.push((*name, Outcome::Written));
    }
    Ok(out)
}

/// The classic example config (`kads init` without a template).
pub fn write_templates(home: &Path, force: bool) -> Result<Vec<(&'static str, Outcome)>> {
    write_set(home, &TEMPLATES, force)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn template_names_match_the_config_file_list() {
        let names: Vec<&str> = TEMPLATES.iter().map(|(n, _)| *n).collect();
        assert_eq!(names, kads_core::config::FILES.to_vec());
    }

    #[test]
    fn embedded_tables_match_the_example_directories() {
        for (name, table) in [("code-review", CODE_REVIEW), ("minimal", MINIMAL)] {
            let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/pipelines").join(name);
            let mut on_disk = Vec::new();
            collect(&dir, &dir, &mut on_disk);
            on_disk.sort();
            let mut embedded: Vec<(String, String)> = table.iter().map(|(p, t)| (p.to_string(), t.to_string())).collect();
            embedded.sort();
            let names: Vec<&str> = embedded.iter().map(|(p, _)| p.as_str()).collect();
            let disk_names: Vec<&str> = on_disk.iter().map(|(p, _)| p.as_str()).collect();
            assert_eq!(names, disk_names, "{name}: the embedded table is out of date; regenerate it");
            for ((p, text), (_, disk)) in embedded.iter().zip(on_disk.iter()) {
                assert_eq!(text, disk, "{name}/{p} differs from its embedded copy");
            }
        }
    }

    fn collect(root: &Path, dir: &Path, out: &mut Vec<(String, String)>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                collect(root, &path, out);
            } else {
                let rel = path.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
                out.push((rel, std::fs::read_to_string(&path).unwrap()));
            }
        }
    }

    #[test]
    fn every_template_name_resolves() {
        for name in TEMPLATE_NAMES {
            assert!(template_files(name).is_some(), "{name}");
        }
        assert!(template_files("nope").is_none());
    }
}
