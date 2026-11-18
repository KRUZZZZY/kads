//! Verified train repairs (D-58). A repair is a commit on top of a failed train's head, verified
//! by structured checks, pinned to the fix base it was made for. Rows are never deleted: a newer
//! repair marks the old one `superseded`, and a train that promotes an applied repair marks it
//! `promoted`. Only `pending` rows on the current base are applied.

use chrono::{DateTime, Utc};
use rusqlite::{params, OptionalExtension, Row, TransactionBehavior};

use super::{bad, col_ts, ts, Result, Store, StoreError};

/// Repair statuses, as stored.
pub const PENDING: &str = "pending";
pub const PROMOTED: &str = "promoted";
pub const SUPERSEDED: &str = "superseded";
/// Verified, and waiting for its review by a different model before a train may apply it.
pub const REVIEW: &str = "review";
/// Verified and then rejected by its review: never applied.
pub const REJECTED: &str = "rejected";
/// Pending, then found not to apply to a train (it conflicts with the merges or the base moved under
/// it): taken out of the way so it cannot stop every later train. Never applied.
pub const SET_ASIDE: &str = "set-aside";

const REPAIR_COLS: &str = "id, base, base_name, train, source_head, commit_sha, branch, worktree, \
     summary, paths, checks, status, supersedes, superseded_by, promoted_train, created, updated";

/// One repair row. `paths` and `supersedes` are JSON arrays of strings; `checks` is the proof
/// list the verification produced (argv, cwd, exit, log) as JSON.
#[derive(Debug, Clone, PartialEq)]
pub struct RepairRecord {
    pub id: String,
    /// Fix base commit the repair applies to.
    pub base: String,
    /// The fix base name it was queued under (for display).
    pub base_name: String,
    /// The failed train whose head the repair was built on.
    pub train: String,
    pub source_head: String,
    /// The repair commit (parent: `source_head`).
    pub commit: String,
    pub branch: String,
    pub worktree: String,
    pub summary: String,
    pub paths: Vec<String>,
    pub checks: serde_json::Value,
    pub status: String,
    pub supersedes: Vec<String>,
    pub superseded_by: Option<String>,
    pub promoted_train: Option<String>,
    pub created: DateTime<Utc>,
    pub updated: DateTime<Utc>,
}

fn row_to_repair(r: &Row<'_>) -> rusqlite::Result<RepairRecord> {
    let json_list = |idx: usize, s: String| -> rusqlite::Result<Vec<String>> {
        serde_json::from_str(&s).map_err(|e| bad(idx, e))
    };
    let paths: String = r.get(9)?;
    let checks: String = r.get(10)?;
    let supersedes: String = r.get(12)?;
    let created: String = r.get(15)?;
    let updated: String = r.get(16)?;
    Ok(RepairRecord {
        id: r.get(0)?,
        base: r.get(1)?,
        base_name: r.get(2)?,
        train: r.get(3)?,
        source_head: r.get(4)?,
        commit: r.get(5)?,
        branch: r.get(6)?,
        worktree: r.get(7)?,
        summary: r.get(8)?,
        paths: json_list(9, paths)?,
        checks: serde_json::from_str(&checks).map_err(|e| bad(10, e))?,
        status: r.get(11)?,
        supersedes: json_list(12, supersedes)?,
        superseded_by: r.get(13)?,
        promoted_train: r.get(14)?,
        created: col_ts(15, &created)?,
        updated: col_ts(16, &updated)?,
    })
}

impl Store {
    /// Inserts a pending repair and, in the same transaction, marks each id in `record.supersedes`
    /// as superseded by it. Every superseded id must exist, be pending and be on the same base;
    /// otherwise nothing is written and the error names the refusal.
    pub fn insert_repair(&mut self, record: &RepairRecord) -> Result<()> {
        let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        for old in &record.supersedes {
            let row: Option<(String, String)> = tx
                .query_row("SELECT status, base FROM repairs WHERE id = ?1", params![old], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })
                .optional()?;
            match row {
                Some((status, base)) if status == PENDING && base == record.base => {}
                _ => {
                    return Err(StoreError::Other(
                        "supersedes names a repair that is not pending on this base".into(),
                    ))
                }
            }
        }
        let now = ts(&record.updated);
        for old in &record.supersedes {
            tx.execute(
                "UPDATE repairs SET status = ?2, superseded_by = ?3, updated = ?4 WHERE id = ?1",
                params![old, SUPERSEDED, record.id, now],
            )?;
        }
        tx.execute(
            &format!(
                "INSERT INTO repairs ({REPAIR_COLS}) VALUES \
                 (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17)"
            ),
            params![
                record.id,
                record.base,
                record.base_name,
                record.train,
                record.source_head,
                record.commit,
                record.branch,
                record.worktree,
                record.summary,
                serde_json::to_string(&record.paths)?,
                serde_json::to_string(&record.checks)?,
                record.status,
                serde_json::to_string(&record.supersedes)?,
                record.superseded_by,
                record.promoted_train,
                ts(&record.created),
                now,
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Imports legacy rows as they are: no supersession checks, since a legacy row may already be
    /// superseded or promoted. A row whose id is already stored is left unchanged. One transaction.
    /// Returns (inserted, already present).
    pub fn import_repairs(&mut self, rows: &[RepairRecord]) -> Result<(usize, usize)> {
        let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (mut added, mut present) = (0, 0);
        for record in rows {
            let exists: bool = tx
                .query_row("SELECT 1 FROM repairs WHERE id = ?1", params![record.id], |_| Ok(true))
                .optional()?
                .unwrap_or(false);
            if exists {
                present += 1;
                continue;
            }
            tx.execute(
                &format!(
                    "INSERT INTO repairs ({REPAIR_COLS}) VALUES \
                     (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17)"
                ),
                params![
                    record.id,
                    record.base,
                    record.base_name,
                    record.train,
                    record.source_head,
                    record.commit,
                    record.branch,
                    record.worktree,
                    record.summary,
                    serde_json::to_string(&record.paths)?,
                    serde_json::to_string(&record.checks)?,
                    record.status,
                    serde_json::to_string(&record.supersedes)?,
                    record.superseded_by,
                    record.promoted_train,
                    ts(&record.created),
                    ts(&record.updated),
                ],
            )?;
            added += 1;
        }
        tx.commit()?;
        Ok((added, present))
    }

    /// One repair by id.
    pub fn repair(&self, id: &str) -> Result<Option<RepairRecord>> {
        let sql = format!("SELECT {REPAIR_COLS} FROM repairs WHERE id = ?1");
        Ok(self.conn.query_row(&sql, params![id], row_to_repair).optional()?)
    }

    /// Every repair, oldest first. With `base`, only the repairs made for that base commit.
    pub fn repairs(&self, base: Option<&str>) -> Result<Vec<RepairRecord>> {
        let rows = match base {
            Some(b) => {
                let sql = format!("SELECT {REPAIR_COLS} FROM repairs WHERE base = ?1 ORDER BY created, id");
                let mut stmt = self.conn.prepare(&sql)?;
                let rows = stmt.query_map(params![b], row_to_repair)?.collect::<rusqlite::Result<Vec<_>>>()?;
                rows
            }
            None => {
                let sql = format!("SELECT {REPAIR_COLS} FROM repairs ORDER BY created, id");
                let mut stmt = self.conn.prepare(&sql)?;
                let rows = stmt.query_map([], row_to_repair)?.collect::<rusqlite::Result<Vec<_>>>()?;
                rows
            }
        };
        Ok(rows)
    }

    /// Moves one repair from status `from` to `to` (a compare-and-set). Returns whether it moved.
    pub fn set_repair_status(&mut self, id: &str, from: &str, to: &str, now: DateTime<Utc>) -> Result<bool> {
        let changed = self.conn.execute(
            "UPDATE repairs SET status = ?3, updated = ?4 WHERE id = ?1 AND status = ?2",
            params![id, from, to, ts(&now)],
        )?;
        Ok(changed == 1)
    }

    /// Marks the listed pending repairs on `base` as promoted by `train`. Returns how many changed.
    pub fn mark_repairs_promoted(&mut self, base: &str, train: &str, ids: &[String], now: DateTime<Utc>) -> Result<usize> {
        let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut changed = 0;
        for id in ids {
            changed += tx.execute(
                "UPDATE repairs SET status = ?4, promoted_train = ?3, updated = ?5 \
                 WHERE id = ?1 AND base = ?2 AND status = ?6",
                params![id, base, train, PROMOTED, ts(&now), PENDING],
            )?;
        }
        tx.commit()?;
        Ok(changed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn at(s: i64) -> DateTime<Utc> {
        Utc.timestamp_opt(1_800_000_000 + s, 0).unwrap()
    }

    fn row(id: &str, base: &str, supersedes: &[&str]) -> RepairRecord {
        RepairRecord {
            id: id.into(),
            base: base.into(),
            base_name: "050/m0-train-1".into(),
            train: "050/m0-train-2".into(),
            source_head: "src".into(),
            commit: format!("c-{id}"),
            branch: format!("fix/{id}"),
            worktree: "/tmp/wt".into(),
            summary: "s".into(),
            paths: vec!["a.txt".into()],
            checks: serde_json::json!([]),
            status: PENDING.into(),
            supersedes: supersedes.iter().map(|s| s.to_string()).collect(),
            superseded_by: None,
            promoted_train: None,
            created: at(0),
            updated: at(0),
        }
    }

    #[test]
    fn insert_then_read_round_trips() {
        let mut store = Store::open_in_memory().unwrap();
        store.insert_repair(&row("r1", "b1", &[])).unwrap();
        let got = store.repair("r1").unwrap().unwrap();
        assert_eq!(got.status, PENDING);
        assert_eq!(got.paths, vec!["a.txt".to_string()]);
        assert_eq!(got.created, at(0));
    }

    #[test]
    fn supersede_keeps_the_old_row() {
        let mut store = Store::open_in_memory().unwrap();
        store.insert_repair(&row("r1", "b1", &[])).unwrap();
        store.insert_repair(&row("r2", "b1", &["r1"])).unwrap();
        assert_eq!(store.repair("r1").unwrap().unwrap().status, SUPERSEDED);
        assert_eq!(store.repair("r1").unwrap().unwrap().superseded_by.as_deref(), Some("r2"));
        assert_eq!(store.repairs(None).unwrap().len(), 2);
    }

    #[test]
    fn supersede_of_unknown_or_other_base_is_refused_and_writes_nothing() {
        let mut store = Store::open_in_memory().unwrap();
        store.insert_repair(&row("r1", "b1", &[])).unwrap();
        assert!(store.insert_repair(&row("r2", "b1", &["missing"])).is_err());
        assert!(store.insert_repair(&row("r3", "b2", &["r1"])).is_err());
        assert_eq!(store.repair("r1").unwrap().unwrap().status, PENDING);
        assert!(store.repair("r2").unwrap().is_none());
        assert!(store.repair("r3").unwrap().is_none());
    }

    #[test]
    fn import_leaves_stored_rows_alone_and_inserts_only_new_ids() {
        let mut store = Store::open_in_memory().unwrap();
        store.insert_repair(&row("r1", "b1", &[])).unwrap();
        let mut promoted = row("r1", "b1", &[]);
        promoted.status = PROMOTED.into();
        promoted.promoted_train = Some("train-2".into());
        let mut old = row("r0", "b1", &[]);
        old.status = SUPERSEDED.into();
        old.superseded_by = Some("r1".into());
        assert_eq!(store.import_repairs(&[promoted, old.clone()]).unwrap(), (1, 1));
        assert_eq!(store.repair("r1").unwrap().unwrap().status, PENDING);
        let r0 = store.repair("r0").unwrap().unwrap();
        assert_eq!((r0.status.as_str(), r0.superseded_by.as_deref()), (SUPERSEDED, Some("r1")));
        assert_eq!(store.import_repairs(&[old]).unwrap(), (0, 1));
    }

    #[test]
    fn promotion_marks_only_pending_rows_on_that_base() {
        let mut store = Store::open_in_memory().unwrap();
        store.insert_repair(&row("r1", "b1", &[])).unwrap();
        store.insert_repair(&row("r2", "b2", &[])).unwrap();
        let n = store.mark_repairs_promoted("b1", "train-2", &["r1".into(), "r2".into()], at(5)).unwrap();
        assert_eq!(n, 1);
        assert_eq!(store.repair("r1").unwrap().unwrap().status, PROMOTED);
        assert_eq!(store.repair("r2").unwrap().unwrap().status, PENDING);
    }
}
