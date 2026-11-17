//! `kads init`: write an example config where it is missing, then validate.

use anyhow::{bail, Result};

use crate::check;
use crate::ctx::Ctx;
use crate::templates::{template_files, write_set, Outcome};

/// Write the named template (`classic`, `code-review` or `minimal`) into the home. Existing files
/// are kept unless `force`. Then the config is checked; the exit code is the check's.
pub fn run(ctx: &Ctx, force: bool, template: &str) -> Result<i32> {
    let Some(files) = template_files(template) else {
        bail!("unknown template '{template}' (classic, code-review, minimal)");
    };
    for (name, outcome) in write_set(&ctx.home, files, force)? {
        match outcome {
            Outcome::Written => println!("wrote {name}"),
            Outcome::Skipped => println!("skipped {name} (exists; --force overwrites)"),
        }
    }
    check::run(ctx, false)
}
