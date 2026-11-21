//! Reload-on-change for a config directory.
//!
//! [`ConfigWatcher::poll`] is cheap when nothing changed: it compares (length, mtime) of every
//! config file against the last poll. When something changed it re-reads and re-validates the
//! whole set. A valid set replaces the current one; an invalid set is reported and the previous
//! set stays live. The same invalid content is reported once, not on every poll.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};

use super::{from_sources, lane_includes, read_sources, ConfigError, ConfigSet, FILES, ROLE_FILES};
use crate::diff::sources_diff;

/// What one [`ConfigWatcher::poll`] found.
#[derive(Debug)]
pub enum WatchOutcome {
    /// Nothing changed, or the change did not alter the config (same fingerprint), or it is the
    /// same rejected content already reported.
    Unchanged,
    /// A new valid config is now current. `diff` is the [`sources_diff`] against the previous one.
    Applied {
        old_fingerprint: String,
        new_fingerprint: String,
        diff: String,
        warnings: Vec<String>,
    },
    /// The edited files do not validate. The previous config remains current.
    Rejected { errors: Vec<ConfigError> },
}

/// Watches one config directory. Holds the last good [`ConfigSet`] and the file stamps seen at
/// the last poll.
#[derive(Debug)]
pub struct ConfigWatcher {
    dir: PathBuf,
    current: Arc<ConfigSet>,
    stamps: Vec<(String, Option<(u64, SystemTime)>)>,
    /// Hash of the last content that failed validation, so it is reported only once.
    rejected: Option<String>,
}

impl ConfigWatcher {
    /// Load the directory once. Stamps are taken before the read, so a write that lands during
    /// the load is noticed by the next poll rather than lost.
    pub fn new(dir: &Path) -> Result<Self, Vec<ConfigError>> {
        let stamps = stamps_of(dir);
        let current = Arc::new(ConfigSet::load(dir)?);
        Ok(ConfigWatcher { dir: dir.to_path_buf(), current, stamps, rejected: None })
    }

    /// The config that is live right now.
    pub fn current(&self) -> Arc<ConfigSet> {
        Arc::clone(&self.current)
    }

    /// Check the directory for changes and apply them if they validate.
    pub fn poll(&mut self) -> WatchOutcome {
        let stamps = stamps_of(&self.dir);
        if stamps == self.stamps {
            return WatchOutcome::Unchanged;
        }
        self.stamps = stamps;

        let sources = match read_sources(&self.dir) {
            Ok(sources) => sources,
            Err(errors) => return WatchOutcome::Rejected { errors },
        };
        let hash = content_hash(&sources);
        if self.rejected.as_deref() == Some(hash.as_str()) {
            return WatchOutcome::Unchanged;
        }

        match from_sources(&self.dir, &sources) {
            Ok(new) => {
                // Valid again, so a later bad edit must be reported afresh.
                self.rejected = None;
                let old_fingerprint = self.current.fingerprint();
                let new_fingerprint = new.fingerprint();
                if new_fingerprint == old_fingerprint {
                    return WatchOutcome::Unchanged;
                }
                let diff = sources_diff(&self.current.sources, &new.sources);
                let warnings = new.warnings.clone();
                self.current = Arc::new(new);
                WatchOutcome::Applied { old_fingerprint, new_fingerprint, diff, warnings }
            }
            Err(errors) => {
                self.rejected = Some(hash);
                WatchOutcome::Rejected { errors }
            }
        }
    }
}

/// (length, mtime) of every config file, in [`FILES`] then [`ROLE_FILES`] order, then the lane
/// include files (D-120). `None` means absent.
fn stamps_of(dir: &Path) -> Vec<(String, Option<(u64, SystemTime)>)> {
    FILES
        .iter()
        .chain(ROLE_FILES.iter())
        .map(|name| name.to_string())
        .chain(lane_includes(dir))
        .map(|name| {
            let stamp = std::fs::metadata(dir.join(&name))
                .ok()
                .map(|m| (m.len(), m.modified().unwrap_or(UNIX_EPOCH)));
            (name, stamp)
        })
        .collect()
}

/// SHA-256 (hex) over `name\0text\0` for each source, in file-name order.
fn content_hash(sources: &BTreeMap<String, String>) -> String {
    let mut h = Sha256::new();
    for (name, text) in sources {
        h.update(name.as_bytes());
        h.update([0u8]);
        h.update(text.as_bytes());
        h.update([0u8]);
    }
    format!("{:x}", h.finalize())
}

#[cfg(test)]
mod tests {
    use super::*;

    const REPO: &str = "[repo]\nname = \"x\"\npath = \"/tmp/x\"\n";
    const PROVIDERS: &str = "\
[[provider]]
name = \"fake\"
adapter = \"fake\"

[[model]]
id = \"m\"
provider = \"fake\"
";
    const LANES: &str = "[[lane]]\nname = \"a\"\nrunner = { model = \"m\" }\n";

    fn write(dir: &Path, name: &str, text: &str) {
        std::fs::write(dir.join(name), text).unwrap();
    }

    fn setup() -> (tempfile::TempDir, ConfigWatcher) {
        let tmp = tempfile::tempdir().unwrap();
        write(tmp.path(), "repo.toml", REPO);
        write(tmp.path(), "providers.toml", PROVIDERS);
        write(tmp.path(), "lanes.toml", LANES);
        let watcher = ConfigWatcher::new(tmp.path()).unwrap();
        (tmp, watcher)
    }

    #[test]
    fn initial_load_and_quiet_poll() {
        let (_tmp, mut w) = setup();
        assert_eq!(w.current().lane("a").unwrap().priority, 50);
        assert!(matches!(w.poll(), WatchOutcome::Unchanged));
    }

    #[test]
    fn valid_edit_is_applied_with_diff_then_invalid_edit_is_rejected_and_fixing_applies() {
        let (tmp, mut w) = setup();
        let before = w.current().fingerprint();

        // Valid edit: a new key on the lane. The length changes, so the stamp changes.
        let valid = format!("{LANES}priority = 10\n");
        write(tmp.path(), "lanes.toml", &valid);
        match w.poll() {
            WatchOutcome::Applied { old_fingerprint, new_fingerprint, diff, .. } => {
                assert_eq!(old_fingerprint, before);
                assert_eq!(new_fingerprint, w.current().fingerprint());
                assert_ne!(old_fingerprint, new_fingerprint);
                assert!(diff.contains("--- lanes.toml"), "{diff}");
                assert!(diff.contains("+priority = 10"), "{diff}");
            }
            other => panic!("expected Applied, got {other:?}"),
        }
        assert_eq!(w.current().lane("a").unwrap().priority, 10);
        let applied = w.current().fingerprint();

        // Invalid edit: an unknown key. The previous config stays live.
        let invalid = format!("{LANES}bogus = 1\n");
        write(tmp.path(), "lanes.toml", &invalid);
        match w.poll() {
            WatchOutcome::Rejected { errors } => {
                assert_eq!(errors.len(), 1, "{errors:?}");
                assert_eq!(errors[0].file, "lanes.toml");
                assert!(errors[0].message.contains("bogus"), "{errors:?}");
            }
            other => panic!("expected Rejected, got {other:?}"),
        }
        assert_eq!(w.current().fingerprint(), applied);

        // Same content, nothing new on disk: not reported a second time.
        assert!(matches!(w.poll(), WatchOutcome::Unchanged));

        // Fixing the file applies again. Its length differs from the rejected content.
        let fixed = format!("{LANES}priority = 200\n");
        write(tmp.path(), "lanes.toml", &fixed);
        match w.poll() {
            WatchOutcome::Applied { diff, .. } => {
                assert!(diff.contains("+priority = 200"), "{diff}");
            }
            other => panic!("expected Applied, got {other:?}"),
        }
        assert_eq!(w.current().lane("a").unwrap().priority, 200);
        assert!(matches!(w.poll(), WatchOutcome::Unchanged));
    }

    #[test]
    fn edit_that_keeps_the_config_identical_is_unchanged() {
        let (tmp, mut w) = setup();
        // Rewriting identical text changes nothing the fingerprint can see.
        write(tmp.path(), "lanes.toml", LANES);
        assert!(matches!(w.poll(), WatchOutcome::Unchanged));
    }
}
