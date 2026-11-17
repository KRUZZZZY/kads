//! Static checks of the stage and policy graph, and the run order of stages.
//!
//! Names: an input or a plain output is an artifact name, and `signal:<name>` is a signal
//! output. A policy reads a signal with `signal.<name>` in its `when` or `unit_filter`.

use std::collections::{BTreeMap, BTreeSet};

use kads_core::config::{Policy, StageCfg};
use kads_core::expr::Expr;

/// One finding. `stage` is the stage name for stage problems, and the policy name for policy
/// problems.
#[derive(Debug, Clone, PartialEq)]
pub struct Problem {
    pub stage: String,
    pub message: String,
}

/// Problems in the graph:
/// * an enabled stage's input with no enabled producer (an output with the same name);
/// * an enabled policy whose `when` or `unit_filter` reads `signal.<n>` while no enabled stage
///   declares `signal:<n>` (the policy can never change);
/// * an output produced by more than one enabled stage (a warning).
pub fn check_graph(stages: &[StageCfg], policies: &[Policy]) -> Vec<Problem> {
    let mut problems = Vec::new();
    let producers = enabled_producers(stages);

    for stage in stages.iter().filter(|s| s.enabled) {
        for input in &stage.inputs {
            if !producers.contains_key(input.as_str()) {
                problems.push(Problem {
                    stage: stage.name.clone(),
                    message: format!("input {input} has no enabled producer"),
                });
            }
        }
    }

    let signals: BTreeSet<&str> = producers.keys().filter_map(|o| o.strip_prefix("signal:")).collect();
    for policy in policies.iter().filter(|p| p.enabled) {
        let mut read = BTreeSet::new();
        for src in [policy.when.as_str(), policy.unit_filter.as_str()] {
            // A malformed expression is reported by config validation, not here.
            if let Ok(expr) = Expr::parse(src) {
                for name in expr.names() {
                    if let Some(sig) = name.strip_prefix("signal.") {
                        read.insert(sig.to_string());
                    }
                }
            }
        }
        for sig in read {
            if !signals.contains(sig.as_str()) {
                problems.push(Problem {
                    stage: policy.name.clone(),
                    message: format!(
                        "policy {} waits on signal.{sig} which no enabled stage produces — it can never change",
                        policy.name
                    ),
                });
            }
        }
    }

    for (output, names) in &producers {
        if names.len() > 1 {
            problems.push(Problem {
                stage: names[0].clone(),
                message: format!("output {output} has more than one enabled producer: {}", names.join(", ")),
            });
        }
    }

    problems
}

/// Output name -> enabled stages that produce it, in stage order.
fn enabled_producers(stages: &[StageCfg]) -> BTreeMap<&str, Vec<String>> {
    let mut map: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    for stage in stages.iter().filter(|s| s.enabled) {
        for output in &stage.outputs {
            map.entry(output.as_str()).or_default().push(stage.name.clone());
        }
    }
    map
}

/// Stage names in run order: every stage comes after the stages that produce its inputs.
/// Stages that are not related keep their given order. A cycle (including a stage that reads
/// its own output) is an error naming every stage that could not be placed, which includes
/// stages that only wait on the cycle.
///
/// Pass the stages to order; edges only come from outputs of the stages given.
pub fn order(stages: &[StageCfg]) -> Result<Vec<String>, String> {
    let n = stages.len();
    let mut indegree = vec![0usize; n];
    let mut consumers: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (c, consumer) in stages.iter().enumerate() {
        for input in &consumer.inputs {
            for (p, producer) in stages.iter().enumerate() {
                if producer.outputs.contains(input) {
                    consumers[p].push(c);
                    indegree[c] += 1;
                }
            }
        }
    }

    let mut ready: BTreeSet<usize> = (0..n).filter(|&i| indegree[i] == 0).collect();
    let mut out = Vec::with_capacity(n);
    while let Some(&next) = ready.iter().next() {
        ready.remove(&next);
        out.push(stages[next].name.clone());
        for &c in &consumers[next] {
            indegree[c] -= 1;
            if indegree[c] == 0 {
                ready.insert(c);
            }
        }
    }

    if out.len() == n {
        return Ok(out);
    }
    let stuck: Vec<&str> = (0..n).filter(|&i| indegree[i] > 0).map(|i| stages[i].name.as_str()).collect();
    Err(format!("cycle among stages: {}", stuck.join(", ")))
}
