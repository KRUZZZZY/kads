//! `kads prove`: check a flow file, or the live configuration, exhaustively (D-86).

use std::fs;
use std::path::Path;

use anyhow::{Context, Result};
use kads_core::prove::{self, FlowsFile, Model, Report};
use serde_json::json;

use crate::ctx::Ctx;

fn prove_file(file: &FlowsFile, label: &str) -> std::result::Result<Report, Vec<String>> {
    let mut model = Model::compile(file)?;
    if model.name.is_empty() {
        model.name = label.to_string();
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
    match path {
        Some(p) => flows.push((p.display().to_string(), read(p)?, Vec::new())),
        None => {
            let set = ctx.load_config()?;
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
    for (label, file, notes) in &flows {
        if show {
            println!("# {label}\n{}", toml::to_string_pretty(file)?);
            continue;
        }
        match prove_file(file, label) {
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
