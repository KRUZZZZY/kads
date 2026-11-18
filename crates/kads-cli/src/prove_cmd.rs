//! `kads prove`: check a flow file, or the live configuration, exhaustively (D-86).

use std::fs;
use std::path::Path;

use anyhow::{Context, Result};
use kads_core::config::ConfigSet;
use kads_core::prove::drive::{Drive, Mode};
use kads_core::prove::{self, FlowsFile, Model, Report};
use serde_json::json;

use crate::ctx::Ctx;

/// Compile, bind (D-97) and check. With bindings, the completeness check is added from the roles of
/// `set` (the steps the bound states stand for). The notes carry the small-scope caveat when driving.
fn prove_file(file: &FlowsFile, label: &str, set: Option<&ConfigSet>, notes: &mut Vec<String>) -> std::result::Result<Report, Vec<String>> {
    let mut model = Model::compile(file)?;
    if model.name.is_empty() {
        model.name = label.to_string();
    }
    let drive = Drive::compile(file, model.clone())?;
    if drive.is_bound() {
        if let Some(set) = set {
            let expect = drive.expectations(&|step| Some(set.role(&set.step(step)?.role)?.declared_outcomes()));
            model = model.with_expect(expect);
        }
    }
    if drive.mode != Mode::Off {
        notes.push(format!(
            "drive = \"{}\": this is a small-scope proof. It holds for the model's instance counts and counter ranges; the supervisor evaluates the guards over the real units, whatever their number",
            drive.mode.as_str()
        ));
    }
    Ok(prove::check(&model))
}

fn read(path: &Path) -> Result<FlowsFile> {
    let text = fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))
}

/// Exit 0 when every law holds, 1 when one is broken or a flow does not compile.
pub fn run(ctx: &Ctx, path: Option<&Path>, show: bool, json_out: bool) -> Result<i32> {
    // (label, flow, notes)
    let mut flows: Vec<(String, FlowsFile, Vec<String>)> = Vec::new();
    let set_for_roles: Option<ConfigSet>;
    match path {
        Some(p) => {
            set_for_roles = ctx.load_config().ok();
            flows.push((p.display().to_string(), read(p)?, Vec::new()));
        }
        None => {
            let set = ctx.load_config()?;
            set_for_roles = Some(set.clone());
            let (live, notes) = prove::derive(&set);
            flows.push(("live configuration".to_string(), live, notes));
            let own = set.dir.join("flows.toml");
            if own.exists() {
                flows.push((own.display().to_string(), read(&own)?, Vec::new()));
            }
        }
    }
    let mut bad = false;
    let mut out = Vec::new();
    for (label, file, notes) in &mut flows {
        if show {
            println!("# {label}\n{}", toml::to_string_pretty(file)?);
            continue;
        }
        let derived = label == "live configuration";
        match prove_file(file, label, if derived { None } else { set_for_roles.as_ref() }, notes) {
            Ok(report) => {
                bad |= !report.ok();
                if json_out {
                    out.push(json!({"flow": label, "report": report, "notes": notes}));
                } else {
                    print!("{}", report.render());
                    for n in notes {
                        println!("  note    {n}");
                    }
                    println!();
                }
            }
            Err(errs) => {
                bad = true;
                if json_out {
                    out.push(json!({"flow": label, "errors": errs}));
                } else {
                    println!("flow `{label}` does not make sense yet:");
                    for e in errs {
                        println!("  error   {e}");
                    }
                    println!();
                }
            }
        }
    }
    if json_out {
        println!("{}", serde_json::to_string_pretty(&out)?);
    }
    Ok(i32::from(bad))
}
