//! `kads status` (text and `--view-model`) and `kads tui`: the status view model over the store,
//! and its text and terminal renderings. Read-only: nothing here writes to the store.

use std::time::Duration;

use anyhow::{anyhow, Result};
use kads_core::timeutil::parse_duration;
use kads_job::task_card::{task_card, Format};
use kads_ui::{build, render_text, run_tui};
use serde_json::Value;

use crate::ctx::Ctx;
use crate::dispatch_cmds::{parse_now, tick};

/// The view model judged at `now_arg` (RFC 3339), or now.
pub fn view_model(ctx: &Ctx, now_arg: Option<&str>) -> Result<Value> {
    // A rejected config on disk still shows status, read with the supervisor's last good copy (the
    // health line says the config is rejected).
    let (set, _) = crate::observe::config_for_reading(ctx)?;
    let store = ctx.open_store(&set)?;
    let now = parse_now(now_arg)?;
    let (w, plan) = tick(&set, &store, now)?;
    Ok(build(&set, &store, &w, &plan, now))
}

/// `kads status --view-model`: the view model as pretty JSON.
pub fn print_view_model(ctx: &Ctx, now_arg: Option<&str>) -> Result<i32> {
    let vm = view_model(ctx, now_arg)?;
    println!("{}", serde_json::to_string_pretty(&vm)?);
    Ok(0)
}

/// `kads status --panel`: the compact panel read-out on one line. Always prints JSON: when the
/// view model cannot be built the read-out says so with level bad, and the exit code is 0 so a
/// panel widget shows the error instead of going blank.
pub fn print_panel(ctx: &Ctx, now_arg: Option<&str>) -> Result<i32> {
    let out = match view_model(ctx, now_arg) {
        Ok(vm) => {
            let state_dir = crate::observe::config_for_reading(ctx)
                .map(|(set, _)| ctx.home.join(&set.repo.paths.state_dir))
                .unwrap_or_else(|_| ctx.home.join("state"));
            kads_ui::panel::panel(&vm, crate::supervisor::supervisor_state(&state_dir))
        }
        Err(e) => {
            let now = chrono::Utc::now();
            let at = now.with_timezone(&chrono::Local).format("%H:%M:%S").to_string();
            kads_ui::panel::panel_error(&format!("{e:#}"), now.timestamp_millis() as f64 / 1000.0, &at)
        }
    };
    println!("{}", serde_json::to_string(&out)?);
    Ok(0)
}

/// `kads status` (text): the view model as four text sections.
pub fn print_status_text(ctx: &Ctx, now_arg: Option<&str>) -> Result<i32> {
    let vm = view_model(ctx, now_arg)?;
    print!("{}", render_text(&vm));
    Ok(0)
}

/// `kads tui --refresh <dur>`: the terminal view, reloaded every `refresh` and on `r`.
pub fn tui(ctx: &Ctx, refresh: &str) -> Result<i32> {
    let every = parse_refresh(refresh)?;
    let load = || view_model(ctx, None);
    // The Tasks tab's card: the text dossier of one unit, read from the store.
    let card = |unit: &str| {
        let set = ctx.load_config()?;
        let store = ctx.open_store(&set)?;
        task_card(&store, &set, unit, Format::Text)
    };
    run_tui(&load, &card, every)?;
    Ok(0)
}

/// A reload interval: a duration of at least one second (15s, 10m, 3h).
pub fn parse_refresh(text: &str) -> Result<Duration> {
    let d = parse_duration(text).map_err(|e| anyhow!("--refresh: {e}"))?;
    let every = d
        .to_std()
        .map_err(|_| anyhow!("--refresh must not be negative"))?;
    if every < Duration::from_secs(1) {
        return Err(anyhow!("--refresh must be at least 1s"));
    }
    Ok(every)
}

#[cfg(test)]
mod tests {
    use super::parse_refresh;
    use std::time::Duration;

    #[test]
    fn refresh_accepts_units_and_rejects_short_or_bad_values() {
        assert_eq!(parse_refresh("15s").unwrap(), Duration::from_secs(15));
        assert_eq!(parse_refresh("2m").unwrap(), Duration::from_secs(120));
        assert!(parse_refresh("0s").is_err());
        assert!(parse_refresh("soon").is_err());
    }
}
