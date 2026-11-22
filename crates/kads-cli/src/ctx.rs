//! The config home a command works on: where the config files are, and where the store is.

use std::path::PathBuf;

use anyhow::{anyhow, Context, Result};
use kads_core::config::{ConfigError, ConfigSet};
use kads_store::Store;

/// One kads home directory. Config files live directly in it; the database lives under the
/// repository's `paths.state_dir`, which is resolved against the home when relative.
#[derive(Debug, Clone)]
pub struct Ctx {
    pub home: PathBuf,
}

impl Ctx {
    /// Home from the `--home` flag, else `$KADS_HOME`, else `~/.config/kads/<instance>`.
    pub fn resolve(flag: Option<PathBuf>, instance: &str) -> Result<Ctx> {
        // A relative home is made absolute here, once: run directories, worktrees and the jail's
        // binds are built from it, and a session's jail changes directory before it reads them.
        let absolute = |home: PathBuf| -> PathBuf {
            if home.is_absolute() {
                return home;
            }
            std::env::current_dir().map(|cwd| cwd.join(&home)).unwrap_or(home)
        };
        if let Some(home) = flag {
            return Ok(Ctx { home: absolute(home) });
        }
        if let Some(home) = std::env::var_os("KADS_HOME").filter(|h| !h.is_empty()) {
            return Ok(Ctx {
                home: absolute(PathBuf::from(home)),
            });
        }
        let base =
            std::env::var_os("HOME").ok_or_else(|| anyhow!("HOME is not set; pass --home"))?;
        Ok(Ctx {
            home: PathBuf::from(base)
                .join(".config")
                .join("kads")
                .join(instance),
        })
    }

    /// Load and validate the config set. Every problem is returned, one `ConfigError` each.
    pub fn load_set(&self) -> std::result::Result<ConfigSet, Vec<ConfigError>> {
        ConfigSet::load(&self.home)
    }

    /// Load the config set for a read-only command (`status`, `why`, `agents`, ...; D-117): a key
    /// this binary does not know is dropped and said once on stderr, instead of failing the set.
    /// The supervisor and every command that writes keep [`Ctx::load_set`].
    pub fn load_for_reading(&self) -> std::result::Result<ConfigSet, Vec<ConfigError>> {
        let set = ConfigSet::load_lenient(&self.home)?;
        for w in set.warnings.iter().filter(|w| w.contains("(this reader is lenient")) {
            eprintln!("kads: warning: {w}");
        }
        Ok(set)
    }

    /// Load the config set, or fail with an error whose message holds every error line.
    pub fn load_config(&self) -> Result<ConfigSet> {
        self.load_set()
            .map_err(|errs| anyhow!(format_errors(&errs)))
    }

    /// `<home>/<state_dir>/kads.db`. `Path::join` keeps an absolute `state_dir` as it is.
    pub fn db_path(&self, set: &ConfigSet) -> PathBuf {
        self.home.join(&set.repo.paths.state_dir).join("kads.db")
    }

    /// Open (and migrate) the store that belongs to this config set.
    pub fn open_store(&self, set: &ConfigSet) -> Result<Store> {
        let path = self.db_path(set);
        Store::open(&path).with_context(|| format!("cannot open store {}", path.display()))
    }

    pub fn path(&self, file: &str) -> PathBuf {
        self.home.join(file)
    }
}

/// One line per error, in the `file:line:col: message` form.
pub fn format_errors(errs: &[ConfigError]) -> String {
    errs.iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n")
}
