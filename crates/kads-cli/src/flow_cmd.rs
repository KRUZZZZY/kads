//! `kads flow status`: what the flow is bound to, how many decisions it has been compared on, and
//! every real state it does not describe (D-97). Read only.

use std::path::Path;

use anyhow::{Context, Result};
use chrono::Utc;
use kads_dispatch::{Resources, World};
use kads_store::Store;

use crate::ctx::Ctx;

/// Exit 0 when the flow is off or healthy; 1 when it is broken, disagrees or leaves state undescribed.
pub fn status(ctx: &Ctx, db: Option<&Path>, json_out: bool) -> Result<i32> {
    let set = ctx.load_config()?;
    let store = match db {
        Some(p) => Store::open(p).with_context(|| format!("cannot open store {}", p.display()))?,
        None => ctx.open_store(&set)?,
    };
    let world = World::load(&store, Utc::now(), Resources::default())?;
    let st = kads_dispatch::flow::status(&set, &store, &world);
    if json_out {
        println!("{}", serde_json::to_string_pretty(&st)?);
    } else {
        print!("{}", st.render(true));
    }
    Ok(i32::from(st.broken.is_some() || (st.mode != "off" && (st.disagreements > 0 || !st.unmapped.is_empty() || st.faults > 0))))
}
