//! `kads policy ...`: list, enable, disable and explain policies in policy.toml.

use anyhow::Result;
use kads_core::config::edit;
use kads_core::config::policy::LaneView;
use kads_core::config::{ConfigSet, Lane, Policy};
use kads_core::expr::{Expr, Value};
use serde_json::json;

use crate::change::commit;
use crate::ctx::Ctx;
use crate::render::table;

const FILE: &str = "policy.toml";

pub fn list(ctx: &Ctx, json_out: bool) -> Result<i32> {
    let set = ctx.load_config()?;
    if json_out {
        println!("{}", serde_json::to_string_pretty(&set.policy.policy)?);
        return Ok(0);
    }
    let cells: Vec<Vec<String>> = set
        .policy
        .policy
        .iter()
        .map(|p| {
            vec![
                p.name.clone(),
                if p.enabled { "yes" } else { "no" }.to_string(),
                p.effect.clone(),
                p.when.clone(),
                p.note.clone(),
                p.expires.clone().unwrap_or_else(|| "-".into()),
            ]
        })
        .collect();
    print!(
        "{}",
        table(
            &["name", "enabled", "effect", "when", "note", "expires"],
            &cells
        )
    );
    Ok(0)
}

pub fn set_enabled(ctx: &Ctx, name: &str, enabled: bool) -> Result<i32> {
    let summary = format!("policy {name}: enabled = {enabled}");
    commit(ctx, FILE, None, &summary, |text| {
        edit::set_policy_enabled(text, name, enabled)
    })
}

/// The policy's fields, then the lanes it blocks: lanes that match `blocks` and do not match
/// `exempt`. A `when` that reads any runtime name (signal, account, unit, ...) is reported as
/// depending on runtime state, since the config alone cannot say whether it holds.
pub fn explain(ctx: &Ctx, name: &str) -> Result<i32> {
    let set = ctx.load_config()?;
    let Some(policy) = set.policy_named(name) else {
        eprintln!("no policy named {name}");
        return Ok(1);
    };
    println!("policy {}", policy.name);
    println!("enabled: {}", policy.enabled);
    println!("effect: {}", policy.effect);
    println!("when: {}", when_text(policy));
    println!("blocks: {}", serde_json::to_string(&policy.blocks)?);
    println!("exempt: {}", serde_json::to_string(&policy.exempt)?);
    println!(
        "unit_filter: {}",
        if policy.unit_filter.is_empty() {
            "-"
        } else {
            &policy.unit_filter
        }
    );
    println!("note: {}", policy.note);
    println!(
        "owner: {}",
        if policy.owner.is_empty() {
            "-"
        } else {
            &policy.owner
        }
    );
    println!("expires: {}", policy.expires.as_deref().unwrap_or("-"));
    let heading = if policy.effect == "block" {
        "lanes it blocks".to_string()
    } else {
        format!(
            "lanes in its scope (effect = {}, so they are not blocked)",
            policy.effect
        )
    };
    if policy.enabled {
        println!("{heading}:");
    } else {
        println!("policy is disabled, so not in force; {heading}:");
    }
    let blocked = blocked_lanes(&set, policy);
    if blocked.is_empty() {
        println!("  (none)");
    }
    for lane in blocked {
        println!("  {lane}");
    }
    Ok(0)
}

/// `when` as written, plus a note when it cannot be evaluated from the config.
fn when_text(policy: &Policy) -> String {
    match Expr::parse(&policy.when) {
        Ok(expr) if expr.names().is_empty() => {
            let none = |_: &str| -> Option<Value> { None };
            format!("{} (evaluates to {})", policy.when, expr.eval_bool(&none))
        }
        Ok(_) => format!("{}  -> condition depends on runtime state", policy.when),
        Err(e) => format!("{}  -> does not parse: {e}", policy.when),
    }
}

/// One line per lane the policy blocks, with its kind, role and providers.
fn blocked_lanes(set: &ConfigSet, policy: &Policy) -> Vec<String> {
    set.lanes
        .lane
        .iter()
        .filter(|lane| {
            let providers = providers_of(set, lane);
            let view = LaneView {
                name: &lane.name,
                kind: lane.kind,
                role: lane.role,
                tiers: &lane.tiers,
                providers,
                flags: &lane.flags,
                account: lane.account.as_deref(),
            };
            policy.blocks.matches_all(&view) && !policy.exempt.matches_any(&view)
        })
        .map(|lane| describe(set, lane))
        .collect()
}

/// Distinct provider names serving the lane's models, in first-seen order.
fn providers_of(set: &ConfigSet, lane: &Lane) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for (_, model, _) in set.lane_models(lane) {
        if let Some(p) = set.model_provider(&model) {
            if !out.contains(&p.name) {
                out.push(p.name.clone());
            }
        }
    }
    out
}

fn describe(set: &ConfigSet, lane: &Lane) -> String {
    let providers = providers_of(set, lane);
    let providers = if providers.is_empty() {
        "-".to_string()
    } else {
        providers.join(",")
    };
    let state = if lane.enabled { "enabled" } else { "disabled" };
    let info = json!({ "kind": lane.kind, "role": lane.role, "providers": providers });
    format!("{} ({state}) {info}", lane.name)
}
