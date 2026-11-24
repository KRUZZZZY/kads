//! `kads agents` and `kads health` (stream/observe): what is working right now, and one verdict
//! the owner can trust. Read-only.

use std::fs;

use anyhow::Result;
use chrono::Utc;
use kads_core::config::ConfigSet;
use kads_ui::health::{health, render_health, Check, Health};
use serde_json::json;

use crate::ctx::Ctx;
use crate::dispatch_cmds::{parse_now, tick};
use crate::supervisor::{is_kads_run, PID_FILE};

/// The config to read with: the files on disk, or (when they are rejected) the supervisor's last
/// good copy, with the rejection as text. Fails only when neither loads.
pub fn config_for_reading(ctx: &Ctx) -> Result<(ConfigSet, Option<String>)> {
    match ctx.load_for_reading() {
        Ok(set) => Ok((set, None)),
        Err(errors) => {
            let text = crate::ctx::format_errors(&errors);
            let set = crate::supervisor::load_last_good(&ctx.home)
                .map_err(|e| anyhow::anyhow!("config rejected and no last-good copy: {text}\n{e:#}"))?;
            Ok((set, Some(text)))
        }
    }
}

/// Whether the pid file names a live `kads run`. None when there is no pid file.
pub fn supervisor_alive(ctx: &Ctx, set: &ConfigSet) -> Option<bool> {
    let text = fs::read_to_string(ctx.home.join(&set.repo.paths.state_dir).join(PID_FILE)).ok()?;
    let pid: u32 = text.trim().parse().ok()?;
    Some(is_kads_run(pid))
}

/// `kads agents`: every agent working now with its phase, and the last finished.
pub fn agents(ctx: &Ctx, now_arg: Option<&str>, json_out: bool, recent: usize) -> Result<i32> {
    let (set, _) = config_for_reading(ctx)?;
    let store = ctx.open_store(&set)?;
    let now = parse_now(now_arg)?;
    let v = kads_ui::agents::agents_json(&set, &store, now, recent)?;
    if json_out {
        println!("{}", serde_json::to_string_pretty(&v)?);
    } else {
        if let Some(line) = crate::supervisor::status_line(ctx) {
            println!("{line}");
        }
        print!("{}", kads_ui::agents::render_agents(&v));
    }
    Ok(0)
}

/// The full health, with the store's integrity and the on-disk config added to the shared checks.
pub fn full_health(ctx: &Ctx, now_arg: Option<&str>) -> Result<Health> {
    let (set, rejected) = config_for_reading(ctx)?;
    let store = ctx.open_store(&set)?;
    let now = parse_now(now_arg)?;
    let (world, _plan) = tick(&set, &store, now)?;
    let mut h = health(&set, &store, &world, now, supervisor_alive(ctx, &set));
    if let Some(text) = rejected {
        if !h.checks.iter().any(|c| c.name == "config") {
            h.checks.push(Check {
                name: "config".into(),
                level: "bad",
                text: format!("config on disk rejected: {}", text.lines().next().unwrap_or("")),
                fix: "kads config check; fix the file it names".into(),
                notify: true,
                detail: String::new(),
            });
        }
    }
    match store.quick_check() {
        Ok(None) => {}
        Ok(Some(problems)) => h.checks.push(Check {
            name: "store".into(),
            level: "bad",
            text: format!("store integrity check failed: {problems}"),
            fix: "stop the service; restore the newest state/backups/kads-db-*.db over state/kads.db".into(),
            notify: true,
            detail: String::new(),
        }),
        Err(e) => h.checks.push(Check {
            name: "store".into(),
            level: "bad",
            text: format!("store integrity check could not run: {e}"),
            fix: "check that the store is readable and not locked by a stuck process".into(),
            notify: true,
            detail: String::new(),
        }),
    }
    Ok(h)
}

/// Exit code of `kads health` while a live supervisor drains for a restart or stop and no check is bad.
pub const HEALTH_EXIT_DRAINING: i32 = 3;

/// `kads health`: exit 0 when green, 1 when red, [`HEALTH_EXIT_DRAINING`] (3) while draining.
pub fn run_health(ctx: &Ctx, now_arg: Option<&str>, json_out: bool) -> Result<i32> {
    let h = match full_health(ctx, now_arg) {
        Ok(h) => h,
        Err(e) => {
            // Health that cannot even be read is red, never an empty green.
            let text = format!("{e:#}");
            if json_out {
                println!("{}", json!({ "green": false, "state": "red", "line": format!("RED: {text}"), "checks": [] }));
            } else {
                println!("health: RED: {text}");
            }
            return Ok(1);
        }
    };
    if json_out {
        let mut v = h.to_json();
        v["at"] = json!(Utc::now().to_rfc3339());
        println!("{}", serde_json::to_string_pretty(&v)?);
    } else {
        print!("{}", render_health(&h));
    }
    Ok(match h.state() {
        "green" => 0,
        "draining" => HEALTH_EXIT_DRAINING,
        _ => 1,
    })
}
