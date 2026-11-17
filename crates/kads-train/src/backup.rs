//! Local backup of the train state (DESIGN §9). A JSON snapshot of trains, train members,
//! the accepted ledger and the last 1000 events is written to a new directory. Every file is
//! secret-scanned before the backup counts. Any finding deletes the snapshot and fails.
//! Nothing is pushed and nothing leaves the machine.

use crate::versions;
use anyhow::{bail, Context, Result};
use chrono::{DateTime, Utc};
use kads_core::config::repo::VersionsCfg;
use kads_store::{EventFilter, Store};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

/// Newest events in a snapshot.
const EVENT_LIMIT: usize = 1000;

/// (kind label, pattern). Findings report the label, never the matched text.
const PATTERNS: &[(&str, &str)] = &[
    ("private key", r"-----BEGIN [A-Z ]*PRIVATE KEY-----"),
    ("api key (sk-)", r"sk-[A-Za-z0-9]{20,}"),
    ("github token (ghp_)", r"ghp_[A-Za-z0-9]{30,}"),
    ("aws access key id", r"AKIA[0-9A-Z]{16}"),
    ("slack token (xox)", r"xox[baprs]-[A-Za-z0-9-]{10,}"),
    ("oauth token field", r#""(access|refresh)_token"\s*:\s*"[^"]{12,}""#),
];

#[derive(Debug, Clone, PartialEq)]
pub struct BackupReport {
    pub dir: PathBuf,
    pub files: Vec<PathBuf>,
    pub trains: usize,
    pub members: usize,
    pub accepted: usize,
    pub events: usize,
}

/// Scans files for common secret shapes. Each finding is `path:line: kind`. The secret text
/// is never included. A file that cannot be read is a finding too, so the scan fails closed.
pub fn secret_scan(paths: &[PathBuf]) -> Vec<String> {
    let patterns: Vec<(&str, Regex)> = PATTERNS
        .iter()
        .map(|(kind, pat)| (*kind, Regex::new(pat).expect("static regex")))
        .collect();
    let mut findings = Vec::new();
    for path in paths {
        let bytes = match fs::read(path) {
            Ok(b) => b,
            Err(_) => {
                findings.push(format!("{}:0: unreadable", path.display()));
                continue;
            }
        };
        let text = String::from_utf8_lossy(&bytes);
        for (n, line) in text.lines().enumerate() {
            for (kind, re) in &patterns {
                if re.is_match(line) {
                    findings.push(format!("{}:{}: {}", path.display(), n + 1, kind));
                }
            }
        }
    }
    findings
}

/// Writes a snapshot to `out_dir/kads-backup-<stamp>/` and secret-scans it. On any finding
/// the snapshot directory is removed and an error lists the findings.
pub fn backup(store: &Store, out_dir: &Path, now: DateTime<Utc>) -> Result<BackupReport> {
    fs::create_dir_all(out_dir).with_context(|| format!("creating {}", out_dir.display()))?;
    let dir = out_dir.join(format!("kads-backup-{}", now.format("%Y%m%dT%H%M%S%3fZ")));
    fs::create_dir(&dir).with_context(|| format!("creating snapshot {}", dir.display()))?;

    let written = match write_snapshot(store, &dir) {
        Ok(w) => w,
        Err(e) => {
            let _ = fs::remove_dir_all(&dir);
            return Err(e.context("writing snapshot; the partial snapshot was removed"));
        }
    };
    let findings = secret_scan(&written.files);
    if !findings.is_empty() {
        fs::remove_dir_all(&dir)
            .with_context(|| format!("removing refused snapshot {}", dir.display()))?;
        bail!(
            "backup refused, secret-like content found ({} finding(s)); snapshot removed: {}",
            findings.len(),
            findings.join("; ")
        );
    }
    Ok(BackupReport { dir, ..written })
}

/// Writes the four JSON files and returns the report, with `dir` left empty.
fn write_snapshot(store: &Store, dir: &Path) -> Result<BackupReport> {
    let trains = train_rows(store)?;
    let members = member_rows(store)?;
    let accepted = store.accepted_rows()?;
    let events = store.events(&EventFilter { limit: Some(EVENT_LIMIT), ..Default::default() })?;

    let mut files = Vec::new();
    let mut put = |name: &str, value: &Value| -> Result<()> {
        let path = dir.join(name);
        fs::write(&path, serde_json::to_string_pretty(value)?)
            .with_context(|| format!("writing {}", path.display()))?;
        files.push(path);
        Ok(())
    };
    put("trains.json", &Value::Array(trains.clone()))?;
    put("train_members.json", &Value::Array(members.clone()))?;
    put("accepted.json", &serde_json::to_value(&accepted)?)?;
    put("events.json", &serde_json::to_value(&events)?)?;

    Ok(BackupReport {
        dir: PathBuf::new(),
        files,
        trains: trains.len(),
        members: members.len(),
        accepted: accepted.len(),
        events: events.len(),
    })
}

fn train_rows(store: &Store) -> Result<Vec<Value>> {
    let mut stmt = store.conn().prepare(
        "SELECT id, name, base, branch, started, finished, verdict, reason, sha, json FROM trains ORDER BY id",
    )?;
    let rows = stmt
        .query_map([], |r| {
            Ok(json!({
                "id": r.get::<_, i64>(0)?,
                "name": r.get::<_, String>(1)?,
                "base": r.get::<_, String>(2)?,
                "branch": r.get::<_, String>(3)?,
                "started": r.get::<_, String>(4)?,
                "finished": r.get::<_, Option<String>>(5)?,
                "verdict": r.get::<_, Option<String>>(6)?,
                "reason": r.get::<_, String>(7)?,
                "sha": r.get::<_, Option<String>>(8)?,
                "details": r.get::<_, String>(9)?,
            }))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(rows)
}

fn member_rows(store: &Store) -> Result<Vec<Value>> {
    let mut stmt = store.conn().prepare(
        "SELECT train_id, unit, branch, sha, outcome FROM train_members ORDER BY rowid",
    )?;
    let rows = stmt
        .query_map([], |r| {
            Ok(json!({
                "train_id": r.get::<_, i64>(0)?,
                "unit": r.get::<_, String>(1)?,
                "branch": r.get::<_, String>(2)?,
                "sha": r.get::<_, String>(3)?,
                "outcome": r.get::<_, String>(4)?,
            }))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(rows)
}

// ----- train record: evidence of each promoted train -------------------------------------------

/// Result of [`train_record`].
#[derive(Debug, Clone, PartialEq)]
pub struct TrainRecordReport {
    pub dir: PathBuf,
    /// Promoted trains recorded: one folder per ledger row.
    pub trains: usize,
    /// Evidence files kept (gzip'd), over all trains.
    pub evidence: usize,
}

/// One evidence file of a train record, as listed in its `evidence-index.json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct EvidenceEntry {
    /// Path of the gzip'd file, relative to the train folder.
    pub file: String,
    /// Size of the original bytes.
    pub bytes: u64,
    /// SHA-256 (hex) of the original bytes. The check for a round trip.
    pub sha256_uncompressed: String,
}

/// Writes a train record to `out_dir/kads-train-record-<stamp>/` and secret-scans it. Local only:
/// nothing is pushed.
///
/// The record holds `versions.json` (the whole ledger), and per promoted train a folder with
/// `version.json` (its ledger row), `source.json` (the promoted sha), and `evidence/` with that
/// train's bar log gzip'd (mtime 0) and listed in `evidence-index.json` by the SHA-256 of the
/// original bytes. A train whose bar log is no longer on disk has no evidence entry: missing stays
/// missing. KADS keeps no CI status and no repair table in this tree, so the record carries neither.
///
/// Fails closed when `versions` is None or the ledger has no promotion history.
pub fn train_record(
    store: &Store,
    versions: Option<&VersionsCfg>,
    out_dir: &Path,
    now: DateTime<Utc>,
) -> Result<TrainRecordReport> {
    let Some(cfg) = versions else {
        bail!("no train version ledger configured ([train.versions]); refusing an empty backup");
    };
    let ledger = versions::history(store, cfg)?;
    if ledger.is_empty() {
        bail!("no validated promotion history; refusing an empty backup");
    }
    fs::create_dir_all(out_dir).with_context(|| format!("creating {}", out_dir.display()))?;
    let dir = out_dir.join(format!("kads-train-record-{}", now.format("%Y%m%dT%H%M%S%3fZ")));
    fs::create_dir(&dir).with_context(|| format!("creating record {}", dir.display()))?;

    let raw = match write_record(store, &ledger, &dir) {
        Ok(raw) => raw,
        Err(e) => {
            let _ = fs::remove_dir_all(&dir);
            return Err(e.context("writing train record; the partial record was removed"));
        }
    };
    // Scan the original bytes, as the snapshot scan does, before anything is compressed.
    let mut scanned = walk(&dir);
    scanned.sort();
    let findings = secret_scan(&scanned);
    if !findings.is_empty() {
        fs::remove_dir_all(&dir).with_context(|| format!("removing refused record {}", dir.display()))?;
        bail!(
            "train record refused, secret-like content found ({} finding(s)); record removed: {}",
            findings.len(),
            findings.join("; ")
        );
    }
    let evidence = compress_evidence(&dir, &raw)?;
    verify_train_record(&dir)?;
    Ok(TrainRecordReport { dir, trains: ledger.len(), evidence })
}

/// Writes the ledger, and per train its row, sha and raw bar log. Returns the raw evidence files
/// with their train folder, to be compressed.
fn write_record(store: &Store, ledger: &[versions::VersionRow], dir: &Path) -> Result<Vec<(PathBuf, PathBuf)>> {
    write_json(&dir.join("versions.json"), &serde_json::to_value(ledger)?)?;
    let mut raw = Vec::new();
    for row in ledger {
        let folder = dir.join("trains").join(row.train.rsplit('/').next().unwrap_or(&row.train));
        fs::create_dir_all(&folder).with_context(|| format!("creating {}", folder.display()))?;
        write_json(&folder.join("version.json"), &serde_json::to_value(row)?)?;
        write_json(&folder.join("source.json"), &json!({ "train": row.train, "sha": row.sha }))?;
        if let Some(log) = bar_log_of(store, &row.train, &row.sha)? {
            if log.is_file() {
                let target = folder.join("evidence").join("bar.log");
                fs::create_dir_all(target.parent().unwrap_or(&folder))?;
                fs::copy(&log, &target).with_context(|| format!("copying {}", log.display()))?;
                raw.push((folder.clone(), target));
            }
        }
    }
    Ok(raw)
}

/// The bar log of the promoted run of `train` at `sha`, from its `trains` row (`json.logs`).
fn bar_log_of(store: &Store, train: &str, sha: &str) -> Result<Option<PathBuf>> {
    let mut stmt = store.conn().prepare(
        "SELECT json FROM trains WHERE name = ?1 AND verdict = 'promoted' AND sha = ?2 ORDER BY id DESC LIMIT 1",
    )?;
    let details: Option<String> = stmt
        .query_map((train, sha), |r| r.get::<_, String>(0))?
        .next()
        .transpose()?;
    let Some(details) = details else { return Ok(None) };
    let value: Value = serde_json::from_str(&details).unwrap_or(Value::Null);
    Ok(value.get("logs").and_then(Value::as_str).map(|dir| PathBuf::from(dir).join("bar.log")))
}

/// Gzips each raw evidence file (mtime 0, so the bytes are reproducible), removes the raw file, and
/// writes one `evidence-index.json` per train folder. Returns the number of files kept.
fn compress_evidence(dir: &Path, raw: &[(PathBuf, PathBuf)]) -> Result<usize> {
    let mut by_folder: BTreeMap<PathBuf, Vec<EvidenceEntry>> = BTreeMap::new();
    for (folder, file) in raw {
        let bytes = fs::read(file).with_context(|| format!("reading {}", file.display()))?;
        let gz = gzip_reproducible(&bytes)?;
        let packed = PathBuf::from(format!("{}.gz", file.display()));
        fs::write(&packed, gz).with_context(|| format!("writing {}", packed.display()))?;
        fs::remove_file(file).with_context(|| format!("removing {}", file.display()))?;
        let name = packed.file_name().unwrap_or_default().to_string_lossy().into_owned();
        by_folder.entry(folder.clone()).or_default().push(EvidenceEntry {
            file: format!("evidence/{name}"),
            bytes: bytes.len() as u64,
            sha256_uncompressed: hex(&Sha256::digest(&bytes)),
        });
    }
    let kept = raw.len();
    for folder in train_folders(dir) {
        let entries = by_folder.remove(&folder).unwrap_or_default();
        write_json(&folder.join("evidence-index.json"), &serde_json::to_value(&entries)?)?;
    }
    Ok(kept)
}

/// gzip of `bytes` with mtime 0 and no file name: the same input gives the same bytes.
fn gzip_reproducible(bytes: &[u8]) -> Result<Vec<u8>> {
    use flate2::{Compression, GzBuilder};
    use std::io::Write;
    let mut enc = GzBuilder::new().mtime(0).write(Vec::new(), Compression::default());
    enc.write_all(bytes)?;
    Ok(enc.finish()?)
}

/// Checks a train record: every evidence file in every `evidence-index.json` must gunzip to the
/// recorded length and SHA-256. Returns the number of files verified.
pub fn verify_train_record(dir: &Path) -> Result<usize> {
    use flate2::read::GzDecoder;
    use std::io::Read;
    let mut verified = 0;
    for folder in train_folders(dir) {
        let index_path = folder.join("evidence-index.json");
        let index: Vec<EvidenceEntry> = serde_json::from_str(
            &fs::read_to_string(&index_path).with_context(|| format!("reading {}", index_path.display()))?,
        )?;
        for entry in index {
            let mut out = Vec::new();
            GzDecoder::new(fs::File::open(folder.join(&entry.file))?).read_to_end(&mut out)?;
            if out.len() as u64 != entry.bytes || hex(&Sha256::digest(&out)) != entry.sha256_uncompressed {
                bail!("evidence {} does not match its index entry", entry.file);
            }
            verified += 1;
        }
    }
    Ok(verified)
}

/// The per-train folders of a record: `dir/trains/<name>`.
fn train_folders(dir: &Path) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = fs::read_dir(dir.join("trains"))
        .map(|rd| rd.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect())
        .unwrap_or_default();
    out.sort();
    out
}

/// Every regular file under `dir`.
fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = fs::read_dir(&d) else { continue };
        for entry in rd.flatten() {
            let p = entry.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.is_file() {
                out.push(p);
            }
        }
    }
    out
}

fn write_json(path: &Path, value: &Value) -> Result<()> {
    fs::write(path, serde_json::to_string_pretty(value)?).with_context(|| format!("writing {}", path.display()))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
