//! One read-only status snapshot for the GUI: config, store, world, plan and view model, built
//! from a kads home directory without writing anything.
//!
//! The change probe (`event_id`) is read before the world, so an event appended while the
//! snapshot is being built makes the next probe see a larger id and rebuild. The reverse order
//! could hide an event that the snapshot already reflects.

use std::env::VarError;
use std::path::Path;
use std::sync::Once;
use std::time::Instant;

use anyhow::{anyhow, Context, Result};
use chrono::{DateTime, Utc};
use kads_core::config::ConfigSet;
use kads_dispatch::world::Resources;
use kads_dispatch::evaluate;
use kads_quota::resources::net::NetProbe;
use kads_quota::resources::{available_ram_gb, btrfs_space, free_disk_gb, BtrfsSpace, gaming_active, memory_psi_some_avg60, slice_memory, SliceMemory};
use kads_store::Store;
use serde_json::Value;

use crate::viewmodel;

/// Environment variable that pins host readings for [`live_resources`] (test and diagnostic aid).
pub const RESOURCES_ENV: &str = "KADS_RESOURCES";

/// Host readings pinned by `KADS_RESOURCES`. A field is `None` when the variable does not set it,
/// and that reading is then probed live.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ResourceOverride {
    pub ram_avail_gb: Option<f64>,
    pub disk_free_gb: Option<f64>,
    pub gaming: Option<bool>,
    /// `psi=<percent>` (D-135).
    pub psi_some_avg60: Option<f64>,
    /// `slice_high=<GB>` (D-135).
    pub slice_high_gb: Option<f64>,
    /// `slice_anon=<GB>` (D-135).
    pub slice_anon_gb: Option<f64>,
    /// `btrfs_meta=<GB>` (D-163): btrfs metadata headroom. Either btrfs pin makes the reading a
    /// pinned btrfs one; the other then reads as 1000 GB.
    pub btrfs_meta_gb: Option<f64>,
    /// `btrfs_unalloc=<GB>` (D-163): btrfs unallocated space.
    pub btrfs_unalloc_gb: Option<f64>,
    /// `net=<0|1>` (D-176): the network probe's answer, in place of the one kv `net.probe` holds.
    pub net_up: Option<bool>,
}

/// Parse `ram=<GB>,disk=<GB>,gaming=<0|1>,psi=<%>,slice_high=<GB>,slice_anon=<GB>,btrfs_meta=<GB>,btrfs_unalloc=<GB>,net=<0|1>`. Any subset of the keys is accepted; each key may
/// appear at most once. Sizes must be finite and non-negative. Returns the reason on failure.
pub fn parse_resource_override(raw: &str) -> Result<ResourceOverride, String> {
    if raw.is_empty() {
        return Err("empty value".to_string());
    }
    let mut out = ResourceOverride::default();
    let mut seen: Vec<&str> = Vec::new();
    for part in raw.split(',') {
        let (key, value) =
            part.split_once('=').ok_or_else(|| format!("'{part}' is not key=value"))?;
        if seen.contains(&key) {
            return Err(format!("duplicate key '{key}'"));
        }
        seen.push(key);
        match key {
            "ram" => out.ram_avail_gb = Some(parse_gb(key, value)?),
            "disk" => out.disk_free_gb = Some(parse_gb(key, value)?),
            "psi" => out.psi_some_avg60 = Some(parse_gb(key, value)?),
            "slice_high" => out.slice_high_gb = Some(parse_gb(key, value)?),
            "slice_anon" => out.slice_anon_gb = Some(parse_gb(key, value)?),
            "btrfs_meta" => out.btrfs_meta_gb = Some(parse_gb(key, value)?),
            "btrfs_unalloc" => out.btrfs_unalloc_gb = Some(parse_gb(key, value)?),
            "gaming" => {
                out.gaming = Some(match value {
                    "0" => false,
                    "1" => true,
                    _ => return Err(format!("gaming must be 0 or 1, got '{value}'")),
                })
            }
            "net" => {
                out.net_up = Some(match value {
                    "0" => false,
                    "1" => true,
                    _ => return Err(format!("net must be 0 or 1, got '{value}'")),
                })
            }
            _ => return Err(format!("unknown key '{key}'")),
        }
    }
    Ok(out)
}

fn parse_gb(key: &str, value: &str) -> Result<f64, String> {
    match value.parse::<f64>() {
        Ok(gb) if gb.is_finite() && gb >= 0.0 => Ok(gb),
        _ => Err(format!("{key} must be a non-negative number of GB, got '{value}'")),
    }
}

/// The override from the environment. An invalid value is ignored as a whole and logged to stderr
/// once per process.
fn resource_override() -> ResourceOverride {
    static WARNED: Once = Once::new();
    let parsed = match std::env::var(RESOURCES_ENV) {
        Ok(raw) => parse_resource_override(&raw),
        Err(VarError::NotPresent) => return ResourceOverride::default(),
        Err(VarError::NotUnicode(_)) => Err("value is not valid UTF-8".to_string()),
    };
    match parsed {
        Ok(over) => over,
        Err(reason) => {
            WARNED.call_once(|| eprintln!("{RESOURCES_ENV} ignored: {reason}"));
            ResourceOverride::default()
        }
    }
}

/// The view model and the facts it was built from.
#[derive(Debug, Clone)]
pub struct Snapshot {
    pub vm: Value,
    /// Largest event id when the snapshot started; compare with `Store::max_event_id`.
    pub event_id: i64,
    /// The clock the view model judged at (`now`, or the wall clock when none was given).
    pub built_at: DateTime<Utc>,
    pub build_ms: u128,
}

/// Host resources as the live tick reads them. Free disk is read at `repo.resources.disk_path`,
/// or the repository path when that is unset. `KADS_RESOURCES` pins any subset of the three
/// readings; the rest are probed as usual.
pub fn live_resources(cfg: &ConfigSet) -> Resources {
    let pinned = resource_override();
    let res = &cfg.repo.resources;
    let disk_root =
        if res.disk_path.is_empty() { cfg.repo.repo.path.as_str() } else { res.disk_path.as_str() };
    // The lowest free space of the disk path and the worktree root (where trees and their builds
    // go), so a nearly full worktree filesystem stops new starts too (stream/observe). A path that
    // cannot be read is left out; when none can be read the gate fails closed.
    let disk = || {
        let mut free = free_disk_gb(Path::new(disk_root));
        let wt = Path::new(&cfg.repo.repo.worktree_root);
        if !cfg.repo.repo.worktree_root.is_empty() && wt.exists() {
            if let Some(w) = free_disk_gb(wt) {
                free = Some(free.map_or(w, |f| f.min(w)));
            }
        }
        free
    };
    // Admission readings (D-135) are read only when `[admission]` is on: the PSI file and the
    // slice's cgroup (or one `systemctl show` when the slice has no cgroup yet).
    let adm = cfg.policy.admission.enabled;
    let slice = if adm && (pinned.slice_high_gb.is_none() || pinned.slice_anon_gb.is_none()) {
        slice_memory(&cfg.policy.sessions.slice, &cfg.policy.sessions.systemctl)
    } else {
        SliceMemory::default()
    };
    // D-163: the btrfs allocation of the disk path (or, when that is not btrfs, of the worktree root).
    let btrfs = || {
        if pinned.btrfs_meta_gb.is_some() || pinned.btrfs_unalloc_gb.is_some() {
            return Some(BtrfsSpace::pinned(pinned.btrfs_meta_gb.unwrap_or(1000.0), pinned.btrfs_unalloc_gb.unwrap_or(1000.0)));
        }
        btrfs_space(Path::new(disk_root)).or_else(|| {
            let wt = Path::new(&cfg.repo.repo.worktree_root);
            (!cfg.repo.repo.worktree_root.is_empty() && wt.exists()).then(|| btrfs_space(wt)).flatten()
        })
    };
    Resources {
        ram_avail_gb: pinned.ram_avail_gb.or_else(available_ram_gb),
        disk_free_gb: pinned.disk_free_gb.or_else(disk),
        gaming: pinned.gaming.unwrap_or_else(|| gaming_active(&res.gaming_command)),
        psi_some_avg60: pinned.psi_some_avg60.or_else(|| if adm { memory_psi_some_avg60() } else { None }),
        slice_high_gb: pinned.slice_high_gb.or(slice.high_gb),
        slice_anon_gb: pinned.slice_anon_gb.or(slice.anon_gb),
        btrfs: btrfs(),
        // D-176: the probe itself runs in the supervisor; `World::load` reads its record.
        network: pinned.net_up.map(|up| NetProbe {
            at: Utc::now(),
            up,
            detail: format!("pinned by {RESOURCES_ENV}"),
            down_since: None,
        }),
    }
}

/// Build a snapshot of the kads home `home`. `now` defaults to the wall clock. Config and store
/// problems are returned as errors, never panics.
pub fn snapshot(home: &Path, now: Option<DateTime<Utc>>) -> Result<Snapshot> {
    let started = Instant::now();
    let cfg = ConfigSet::load_lenient(home).map_err(|errs| {
        anyhow!(errs.iter().map(ToString::to_string).collect::<Vec<_>>().join("\n"))
    })?;
    let db = home.join(&cfg.repo.paths.state_dir).join("kads.db");
    let store = Store::open_read_only(&db)
        .with_context(|| format!("cannot open store {}", db.display()))?;
    let event_id = store.max_event_id().context("cannot read the event log position")?;
    let now = now.unwrap_or_else(Utc::now);
    let world = kads_train::sweep::dispatch_world(&cfg, &store, now, live_resources(&cfg))
        .context("cannot load the world")?;
    let plan = evaluate(&cfg, &world);
    let vm = viewmodel::build(&cfg, &store, &world, &plan, now);
    Ok(Snapshot { vm, event_id, built_at: now, build_ms: started.elapsed().as_millis() })
}

#[cfg(test)]
mod tests {
    use super::{parse_resource_override, ResourceOverride};

    #[test]
    fn full_override_sets_all_three_readings() {
        let got = parse_resource_override("ram=64,disk=500,gaming=0").unwrap();
        assert_eq!(
            got,
            ResourceOverride {
                ram_avail_gb: Some(64.0),
                disk_free_gb: Some(500.0),
                gaming: Some(false),
                ..Default::default()
            }
        );
        let adm = parse_resource_override("psi=2.5,slice_high=16,slice_anon=11.7").unwrap();
        assert_eq!((adm.psi_some_avg60, adm.slice_high_gb, adm.slice_anon_gb), (Some(2.5), Some(16.0), Some(11.7)));
        let b = parse_resource_override("btrfs_meta=0.5,btrfs_unalloc=0").unwrap();
        assert_eq!((b.btrfs_meta_gb, b.btrfs_unalloc_gb), (Some(0.5), Some(0.0)));
        assert!(parse_resource_override("btrfs_meta=-1").is_err());
        assert_eq!(parse_resource_override("net=0").unwrap().net_up, Some(false));
        assert!(parse_resource_override("net=yes").is_err());
        let on = parse_resource_override("gaming=1,ram=6.5,disk=40").unwrap();
        assert_eq!(on.gaming, Some(true));
        assert_eq!(on.ram_avail_gb, Some(6.5));
    }

    #[test]
    fn partial_override_leaves_other_fields_unset() {
        let ram_only = parse_resource_override("ram=19.6").unwrap();
        assert_eq!(ram_only, ResourceOverride { ram_avail_gb: Some(19.6), ..Default::default() });

        let disk_gaming = parse_resource_override("disk=12.5,gaming=1").unwrap();
        assert_eq!(disk_gaming.ram_avail_gb, None);
        assert_eq!(disk_gaming.disk_free_gb, Some(12.5));
        assert_eq!(disk_gaming.gaming, Some(true));

        assert_eq!(parse_resource_override("gaming=0").unwrap().gaming, Some(false));
    }

    #[test]
    fn invalid_values_are_rejected() {
        let bad = [
            "",
            "ram",
            "ram=",
            "ram=abc",
            "ram=-1",
            "ram=NaN",
            "disk=inf",
            "gaming=yes",
            "gaming=2",
            "gaming=true",
            "foo=1",
            "ram=1,ram=2",
            "ram=1,",
        ];
        for raw in bad {
            assert!(parse_resource_override(raw).is_err(), "expected error for {raw:?}");
        }
    }

    #[test]
    fn errors_name_the_offending_part() {
        assert!(parse_resource_override("ram=abc").unwrap_err().contains("ram"));
        assert!(parse_resource_override("gaming=2").unwrap_err().contains("'2'"));
        assert!(parse_resource_override("foo=1").unwrap_err().contains("foo"));
    }
}
