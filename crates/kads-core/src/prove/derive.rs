//! The live configuration written out as a flow (D-86), so the checker proves the instance that is
//! actually running and not only a hand-written flow file.
//!
//! What is translated: the pipeline steps and their outcomes, each step's round limit, whether
//! anything is switched on to run each step (an enabled lane, an enabled job), and the Terra sweep
//! gate in enforce mode (whose sweeps KADS runs when an enabled `sweep` job has a command for every
//! kind, and something outside KADS must record otherwise), and intake (D-89), which may drop a work
//! item at its entry step as a duplicate or a refusal. What is not: prices, quotas, schedules and
//! tiers, which delay work but do not change where a unit can go; nor the one-queue mode (D-88),
//! which changes which lane takes a unit, not where it can go.

use super::{FlowHead, FlowsFile, LawCfg, OneOrMany, ProcessCfg, RuleCfg};
use crate::config::ConfigSet;
use crate::model::LaneRole;
use std::collections::BTreeMap;

fn running(step: &str) -> String {
    format!("{step} (running)")
}

fn counter(step: &str) -> String {
    let safe: String = step.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect();
    format!("rounds_{safe}")
}

/// The live configuration as a flow, and one line for each thing the translation wants said in
/// words (a step nothing runs, a gate nothing satisfies).
pub fn derive(set: &ConfigSet) -> (FlowsFile, Vec<String>) {
    let mut notes = Vec::new();
    let job_on = |task: &str| set.schedule.job.iter().any(|j| j.enabled && j.task == task);
    let lane_on = |role: LaneRole| set.lanes.lane.iter().any(|l| l.enabled && l.role == role);

    // Why a step cannot start, or None when something is switched on to run it.
    let unstaffed = |role: &str| -> Option<String> {
        let engine = set.roles.role.iter().find(|r| r.name == role).map_or("", |r| r.engine.as_str());
        match engine {
            "builtin:fix" if !job_on("dispatch") => Some("no enabled job runs the `dispatch` task".into()),
            "builtin:fix" if !lane_on(LaneRole::Fix) => Some("no fix lane is enabled".into()),
            "builtin:review" if !job_on("review") => Some("no enabled job runs the `review` task".into()),
            "builtin:review" if !lane_on(LaneRole::Review) => Some("no review lane is enabled".into()),
            "internal:train" if !job_on("train") => Some("no enabled job runs the `train` task (the merge train is off)".into()),
            _ => None,
        }
    };

    let gate = &set.policy.sweep_gate;
    let enforced = gate.enabled && !gate.advisory() && !gate.kinds.is_empty();

    let mut states = vec!["new".to_string()];
    let mut rest = vec!["new".to_string()];
    let mut vars: BTreeMap<String, [i64; 2]> = BTreeMap::new();
    let mut rules = Vec::new();
    for s in &set.pipeline.step {
        states.push(s.name.clone());
        states.push(running(&s.name));
    }
    let target = |t: &str, states: &mut Vec<String>, rest: &mut Vec<String>| -> String {
        let name = match t {
            "complete" => "complete".to_string(),
            "drop" => "dropped".to_string(),
            "fail" => "failed".to_string(),
            other => other.to_string(),
        };
        if !states.contains(&name) {
            states.push(name.clone());
            rest.push(name.clone());
        }
        name
    };

    let head = set.pipeline.pipeline.as_ref();
    let mut entries: Vec<String> = head.map(|h| h.entry.clone()).unwrap_or_default();
    if entries.is_empty() {
        entries.extend(set.pipeline.step.first().map(|s| s.name.clone()));
    }
    for entry in &entries {
        rules.push(RuleCfg {
            name: format!("submit at {entry}"),
            process: Some("unit".into()),
            from: Some(OneOrMany::One("new".into())),
            to: Some(entry.clone()),
            fair: Some(false),
            ..RuleCfg::default()
        });
        // D-89: a work item that enters here passes intake, which may keep it out of the queue as a
        // duplicate or a refusal (dropped). It may happen, never must (fair = false).
        let work = set
            .pipeline
            .step
            .iter()
            .find(|s| &s.name == entry)
            .and_then(|s| set.roles.role.iter().find(|r| r.name == s.role))
            .is_some_and(|r| r.kind == crate::config::roles::RoleKind::Work);
        if work && set.policy.intake.enabled {
            let to = target("drop", &mut states, &mut rest);
            rules.push(RuleCfg {
                name: format!("intake keeps a duplicate out at {entry}"),
                process: Some("unit".into()),
                from: Some(OneOrMany::One(entry.clone())),
                to: Some(to),
                fair: Some(false),
                ..RuleCfg::default()
            });
        }
    }
    // A generic step (its role names agents) starts only on an enabled lane that serves its role. The
    // model keeps its start rule (a lane can be switched on at any time), and the words say so
    // (stream/train: the CI triage and repair review steps are generic).
    for s in &set.pipeline.step {
        let generic = set.roles.role.iter().any(|r| r.name == s.role && !r.engine.starts_with("builtin:") && !r.engine.starts_with("internal:"));
        if generic && !set.lanes.lane.iter().any(|l| l.enabled && set.lane_roles(l).contains(&s.role)) {
            notes.push(format!("step `{}` waits until an enabled lane serves role `{}`", s.name, s.role));
        }
    }
    for s in &set.pipeline.step {
        let limit = s.max_rounds.filter(|n| *n > 0);
        let train_step = set.roles.role.iter().any(|r| r.name == s.role && r.engine == "internal:train");
        match unstaffed(&s.role) {
            Some(why) => notes.push(format!("step `{}` can never start: {why}", s.name)),
            None => {
                let mut when = Vec::new();
                let mut set_ = BTreeMap::new();
                if let Some(n) = limit {
                    vars.insert(counter(&s.name), [0, i64::from(n)]);
                    when.push(format!("self.{} < {n}", counter(&s.name)));
                    set_.insert(format!("self.{}", counter(&s.name)), toml::Value::String("+1".into()));
                }
                if train_step && enforced {
                    when.push("sweep.state == \"complete\"".to_string());
                }
                rules.push(RuleCfg {
                    name: format!("start {}", s.name),
                    process: Some("unit".into()),
                    from: Some(OneOrMany::One(s.name.clone())),
                    to: Some(running(&s.name)),
                    when: when.join(" and "),
                    set: set_,
                    ..RuleCfg::default()
                });
            }
        }
        if let Some(n) = limit {
            let held = target("hold:rounds-spent", &mut states, &mut rest);
            rules.push(RuleCfg {
                name: format!("{}: round limit reached", s.name),
                process: Some("unit".into()),
                from: Some(OneOrMany::One(s.name.clone())),
                to: Some(held),
                when: format!("self.{} == {n}", counter(&s.name)),
                ..RuleCfg::default()
            });
        }
        if !s.when.is_empty() && !s.r#else.is_empty() {
            let to = target(&s.r#else, &mut states, &mut rest);
            rules.push(RuleCfg {
                name: format!("{}: condition false", s.name),
                process: Some("unit".into()),
                from: Some(OneOrMany::One(s.name.clone())),
                to: Some(to),
                fair: Some(false),
                ..RuleCfg::default()
            });
        }
        for (outcome, t) in &s.next {
            let to = target(t, &mut states, &mut rest);
            rules.push(RuleCfg {
                name: format!("{}: {outcome}", s.name),
                process: Some("unit".into()),
                from: Some(OneOrMany::One(running(&s.name))),
                to: Some(to),
                ..RuleCfg::default()
            });
        }
    }

    // `[self_heal]` (STRUCTURE.md item e): the autopilot may send a held unit (`hold:held`, where the
    // status map puts held and budget-exhausted units) back to the work step, a bounded number of
    // times: a stale-base hold to its fix lane, a budget-exhausted unit one rung up. It may happen,
    // never must (fair = false), so no law may rely on it.
    if set.policy.self_heal.enabled {
        let work_step = set.pipeline.step.iter().find(|s| {
            set.roles.role.iter().any(|r| r.name == s.role && r.engine == "builtin:fix")
        });
        if let Some(work) = work_step {
            let holds: Vec<String> = states.iter().filter(|s| s.as_str() == "hold:held").cloned().collect();
            for hold in holds {
                rules.push(RuleCfg {
                    name: format!("self-heal sends {hold} back to {}", work.name),
                    process: Some("unit".into()),
                    from: Some(OneOrMany::One(hold.clone())),
                    to: Some(work.name.clone()),
                    fair: Some(false),
                    ..RuleCfg::default()
                });
            }
        }
    }

    let mut process = vec![ProcessCfg {
        name: "unit".into(),
        count: Some(2),
        states,
        init: Some("new".into()),
        rest,
        vars,
        note: "Two units, so every order in which two pieces of work can interleave is covered.".into(),
        ..ProcessCfg::default()
    }];
    let mut law = Vec::new();
    if enforced {
        // KADS runs the sweeps itself when an enabled `sweep` job exists and every kind has a command
        // (`[sweep_gate].commands`). Otherwise it only records a finished sweep, and `kads train sweep`
        // must be run from outside.
        let kads_runs = job_on("sweep") && gate.kinds.iter().all(|k| gate.commands.contains_key(k));
        if !kads_runs {
            notes.push(format!(
                "the sweep gate is in enforce mode: a train waits for the {} sweep(s) of the current base, and no KADS job runs a sweep, so something outside KADS must",
                gate.kinds.join(", ")
            ));
        }
        process.push(ProcessCfg {
            name: "sweep".into(),
            states: vec!["pending".into(), "complete".into()],
            rest: vec!["pending".into(), "complete".into()],
            ..ProcessCfg::default()
        });
        rules.push(if kads_runs {
            RuleCfg {
                name: "sweep runs".into(),
                process: Some("sweep".into()),
                from: Some(OneOrMany::One("pending".into())),
                to: Some("complete".into()),
                ..RuleCfg::default()
            }
        } else {
            RuleCfg {
                name: "sweep recorded complete (from outside KADS)".into(),
                process: Some("sweep".into()),
                from: Some(OneOrMany::One("pending".into())),
                to: Some("complete".into()),
                fair: Some(false),
                ..RuleCfg::default()
            }
        });
        law.push(LawCfg {
            name: "a train never depends on a person".into(),
            leads_to: Some(super::LeadsTo { when: "sweep.state == \"pending\"".into(), then: "sweep.state == \"complete\"".into() }),
            ..LawCfg::default()
        });
    }

    let file = FlowsFile {
        flow: FlowHead { name: format!("live configuration ({})", head.map_or("classic", |h| h.name.as_str())), ..FlowHead::default() },
        var: Vec::new(),
        process,
        rule: rules,
        law,
    };
    (file, notes)
}

#[cfg(test)]
mod tests {
    use super::derive;
    use crate::config::policy::SWEEP_MODE_ENFORCE;
    use crate::config::ConfigSet;
    use std::path::Path;

    /// The live zene instance with the sweep gate in enforce mode and `sweep` jobs switched as asked.
    fn zene(sweep_job: bool, commands: &[&str]) -> ConfigSet {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../instances/zene");
        let mut set = ConfigSet::load(&dir).unwrap_or_else(|e| panic!("instances/zene: {e:#?}"));
        let gate = &mut set.policy.sweep_gate;
        gate.enabled = true;
        gate.mode = SWEEP_MODE_ENFORCE.into();
        gate.kinds = vec!["buttons".into(), "session".into()];
        gate.commands = commands.iter().map(|k| (k.to_string(), vec!["true".to_string()])).collect();
        set.schedule.job.retain(|j| j.task != "sweep");
        if sweep_job {
            let mut job = set.schedule.job[0].clone();
            job.name = "terra-sweep".into();
            job.task = "sweep".into();
            job.enabled = true;
            set.schedule.job.push(job);
        }
        set
    }

    fn sweep_rule(set: &ConfigSet) -> (String, Option<bool>, bool) {
        let (flow, notes) = derive(set);
        let rule = flow.rule.iter().find(|r| r.process.as_deref() == Some("sweep")).expect("a sweep rule");
        assert!(flow.law.iter().any(|l| l.name == "a train never depends on a person"), "the law is kept");
        let outside = notes.iter().any(|n| n.contains("something outside KADS must"));
        (rule.name.clone(), rule.fair, outside)
    }

    #[test]
    fn a_generic_step_no_enabled_lane_serves_is_named() {
        let mut set = zene(false, &[]);
        for lane in set.lanes.lane.iter_mut() {
            if set_lane_serves(&lane.name) {
                lane.enabled = false;
            }
        }
        let (flow, notes) = derive(&set);
        assert!(notes.iter().any(|n| n == "step `ci-triage` waits until an enabled lane serves role `ci-triage`"), "{notes:?}");
        assert!(flow.rule.iter().any(|r| r.name == "start ci-triage"), "the start rule is kept");
    }

    /// The instance lanes that can serve the CI triage role (its own lane, and review lanes without a
    /// roles list, which serve every review role).
    fn set_lane_serves(name: &str) -> bool {
        matches!(name, "ci-triage" | "deepseek-qa" | "luna-qa")
    }

    #[test]
    fn a_sweep_job_with_every_command_runs_the_sweep_inside_kads() {
        let (name, fair, outside) = sweep_rule(&zene(true, &["buttons", "session"]));
        assert_eq!(name, "sweep runs");
        assert_eq!(fair, None, "fair is left unset (true)");
        assert!(!outside);
    }

    #[test]
    fn intake_may_drop_a_work_item_at_its_entry_and_only_there() {
        let set = zene(false, &[]);
        let (flow, _) = derive(&set);
        let drops: Vec<&str> = flow
            .rule
            .iter()
            .filter(|r| r.name.starts_with("intake keeps a duplicate out"))
            .map(|r| r.name.as_str())
            .collect();
        assert_eq!(drops, vec!["intake keeps a duplicate out at fix"]);
        let rule = flow.rule.iter().find(|r| r.name == drops[0]).unwrap();
        assert_eq!(rule.fair, Some(false), "intake may drop, it never must");
        let mut off = set.clone();
        off.policy.intake.enabled = false;
        assert!(!derive(&off).0.rule.iter().any(|r| r.name.starts_with("intake keeps")));
    }

    #[test]
    fn without_a_job_or_a_command_for_every_kind_the_sweep_stays_outside_kads() {
        for set in [zene(false, &["buttons", "session"]), zene(true, &["buttons"]), zene(true, &[])] {
            let (name, fair, outside) = sweep_rule(&set);
            assert_eq!(name, "sweep recorded complete (from outside KADS)");
            assert_eq!(fair, Some(false));
            assert!(outside);
        }
    }
}
