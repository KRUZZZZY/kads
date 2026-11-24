//! Btrfs-aware free space (D-163).
//!
//! `statvfs` on btrfs reports the free space a file write could still use *if* the filesystem can
//! allocate new chunks. When every byte of the device is already allocated to chunks, metadata
//! cannot grow: renames and ref writes fail with ENOSPC while `df` still shows tens of GB free (the
//! 2026-11-24 incident). This module reads the chunk allocation from sysfs, without root:
//!
//! - **Which filesystem.** `statfs(2)` `f_type == BTRFS_SUPER_MAGIC` first (a non-btrfs path costs
//!   one syscall and nothing else). Then the mount that holds the path is the longest mount point
//!   in `/proc/self/mountinfo` that is a component prefix of the path (canonicalised; a path that
//!   does not exist yet uses its nearest existing ancestor). Its mount source (`/dev/nvme0n1p2`,
//!   or `/dev/mapper/x`, canonicalised to `/dev/dm-0`) names a block device; the filesystem is the
//!   `/sys/fs/btrfs/<uuid>` whose `devices/` directory has an entry of that name. When no entry
//!   matches and exactly one btrfs filesystem is mounted, that one is used. The `st_dev` of a btrfs
//!   path is an anonymous per-subvolume device and cannot be matched, so it is not used.
//! - **What is read.** `allocation/{data,metadata,system}/{total_bytes,bytes_used,disk_total}` and
//!   the device size `devices/<dev>/size` (512-byte sectors; summed over the devices). The kernel
//!   on the box (CachyOS 7.3) has no `devinfo/<id>/total_bytes`, so the block device size is used.
//! - **What is computed.** unallocated = device total − Σ `disk_total`. A profile's ratio is
//!   `disk_total / total_bytes` (1 for single, 2 for DUP/RAID1). Data free = data (total − used) +
//!   unallocated / data ratio. Metadata headroom = metadata (total − used) + unallocated /
//!   metadata ratio. The effective free space for admission is `min(statvfs, data free)`.
//!
//! The sysfs and mountinfo locations are injectable ([`Roots`]) so tests run on fake trees.

use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};

use kads_core::config::repo::Resources;
use serde::Serialize;

/// `statfs.f_type` of a btrfs filesystem.
pub const BTRFS_SUPER_MAGIC: i64 = 0x9123_683E;

const GIB: f64 = 1024.0 * 1024.0 * 1024.0;

/// Where the reader looks: the sysfs mount and the mountinfo file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Roots {
    /// The sysfs mount (`/sys`); the filesystems are under `<sysfs>/fs/btrfs`.
    pub sysfs: PathBuf,
    /// The mount table (`/proc/self/mountinfo`).
    pub mountinfo: PathBuf,
}

impl Default for Roots {
    fn default() -> Self {
        Roots { sysfs: PathBuf::from("/sys"), mountinfo: PathBuf::from("/proc/self/mountinfo") }
    }
}

/// The chunk allocation of one btrfs filesystem, in bytes.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BtrfsSpace {
    pub uuid: String,
    /// The mount point that holds the path read.
    pub mount: PathBuf,
    /// Σ size of the filesystem's devices.
    pub device_bytes: u64,
    /// Σ `disk_total` of data, metadata and system (raw bytes allocated to chunks).
    pub allocated_bytes: u64,
    pub data_total: u64,
    pub data_used: u64,
    pub metadata_total: u64,
    pub metadata_used: u64,
    /// Raw bytes per logical byte of data chunks (1 single, 2 DUP/RAID1).
    pub data_ratio: f64,
    /// Raw bytes per logical byte of metadata chunks (2 for DUP).
    pub metadata_ratio: f64,
}

impl BtrfsSpace {
    /// Device bytes not allocated to any chunk.
    pub fn unallocated_bytes(&self) -> u64 {
        self.device_bytes.saturating_sub(self.allocated_bytes)
    }
    pub fn unallocated_gb(&self) -> f64 {
        self.unallocated_bytes() as f64 / GIB
    }
    /// Data a write could still use: free space in data chunks plus what new data chunks could take.
    pub fn data_free_gb(&self) -> f64 {
        (self.data_total.saturating_sub(self.data_used) as f64 + self.unallocated_bytes() as f64 / self.data_ratio) / GIB
    }
    /// Metadata room: free space in metadata chunks plus what new metadata chunks could take.
    pub fn metadata_headroom_gb(&self) -> f64 {
        (self.metadata_total.saturating_sub(self.metadata_used) as f64 + self.unallocated_bytes() as f64 / self.metadata_ratio)
            / GIB
    }

    /// A reading with the given headroom and unallocated space (the `KADS_RESOURCES` pins and tests).
    pub fn pinned(metadata_headroom_gb: f64, unallocated_gb: f64) -> BtrfsSpace {
        let un = (unallocated_gb * GIB) as u64;
        let meta_free = ((metadata_headroom_gb - unallocated_gb / 2.0).max(0.0) * GIB) as u64;
        BtrfsSpace {
            uuid: "pinned".into(),
            mount: PathBuf::from("/"),
            device_bytes: un + meta_free * 2 + (1 << 30) * 2,
            allocated_bytes: meta_free * 2 + (1 << 30) * 2,
            data_total: 1 << 30,
            data_used: 0,
            metadata_total: meta_free + (1 << 30) / 2,
            metadata_used: (1 << 30) / 2,
            data_ratio: 1.0,
            metadata_ratio: 2.0,
        }
    }

    /// One line with the numbers, for `kads health` and gate reasons.
    pub fn describe(&self) -> String {
        format!(
            "btrfs {}: unallocated {:.1} GB, metadata headroom {:.1} GB (used {:.1} of {:.1} GB), data free {:.1} GB",
            self.mount.display(),
            self.unallocated_gb(),
            self.metadata_headroom_gb(),
            self.metadata_used as f64 / GIB,
            self.metadata_total as f64 / GIB,
            self.data_free_gb()
        )
    }
}

/// The floors a reading breaks, with `[resources]` `btrfs_metadata_floor_gb` and
/// `btrfs_unallocated_floor_gb` (a floor of 0 is off). Empty: none. The text names only the floors,
/// not the numbers, so it stays the same while the episode lasts (one notice per episode).
pub fn floors_broken(space: &BtrfsSpace, res: &Resources) -> Vec<String> {
    let mut out = Vec::new();
    if res.btrfs_metadata_floor_gb > 0.0 && space.metadata_headroom_gb() < res.btrfs_metadata_floor_gb {
        out.push(format!("metadata headroom under {} GB", res.btrfs_metadata_floor_gb));
    }
    if res.btrfs_unallocated_floor_gb > 0.0 && space.unallocated_gb() < res.btrfs_unallocated_floor_gb {
        out.push(format!("unallocated under {} GB", res.btrfs_unallocated_floor_gb));
    }
    out
}

/// Why new work must not start: the floors broken and the numbers. None when none is broken.
pub fn floor_reason(space: &BtrfsSpace, res: &Resources) -> Option<String> {
    let broken = floors_broken(space, res);
    (!broken.is_empty()).then(|| format!("btrfs floor: {} ({})", broken.join(", "), space.describe()))
}

/// The command that gives unallocated space back (data chunks at most half full are rewritten).
pub fn balance_hint(mount: &Path) -> String {
    format!("sudo btrfs balance start -dusage=50 -dlimit=10 {}", mount.display())
}

/// The btrfs allocation of the filesystem holding `path`, or None when it is not btrfs or cannot
/// be read.
pub fn space(path: &Path) -> Option<BtrfsSpace> {
    let dir = existing(path);
    if !is_btrfs(&dir) {
        return None;
    }
    space_with(&dir, &Roots::default())
}

/// [`space`] without the `statfs` check, reading from `roots`.
pub fn space_with(path: &Path, roots: &Roots) -> Option<BtrfsSpace> {
    let dir = existing(path);
    let canon = std::fs::canonicalize(&dir).unwrap_or(dir);
    let table = std::fs::read_to_string(&roots.mountinfo).ok()?;
    let (mount, fstype, source) = mount_for(&canon, &table)?;
    if fstype != "btrfs" {
        return None;
    }
    let base = roots.sysfs.join("fs/btrfs");
    let uuid = uuid_for(&base, &source)?;
    let mut s = read_allocation(&base.join(&uuid))?;
    s.uuid = uuid;
    s.mount = mount;
    Some(s)
}

/// The nearest existing ancestor of `path` (itself when it exists).
fn existing(path: &Path) -> PathBuf {
    path.ancestors().find(|p| p.exists()).unwrap_or(Path::new("/")).to_path_buf()
}

fn is_btrfs(path: &Path) -> bool {
    let Ok(c) = std::ffi::CString::new(path.as_os_str().as_bytes()) else { return false };
    // SAFETY: statfs fills the zeroed struct on success; the path is NUL-terminated.
    let mut st: libc::statfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statfs(c.as_ptr(), &mut st) } != 0 {
        return false;
    }
    #[allow(clippy::unnecessary_cast)]
    let t = st.f_type as i64;
    t == BTRFS_SUPER_MAGIC
}

/// Undo mountinfo's octal escapes (`\040` for a space, `\011`, `\012`, `\134`).
fn unescape(field: &str) -> String {
    let b = field.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\' && i + 4 <= b.len() && b[i + 1..i + 4].iter().all(|c| (b'0'..=b'7').contains(c)) {
            let v = u32::from(b[i + 1] - b'0') * 64 + u32::from(b[i + 2] - b'0') * 8 + u32::from(b[i + 3] - b'0');
            out.push((v & 0xff) as u8);
            i += 4;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The mount holding `path` (canonical) in a mountinfo table: (mount point, fs type, source). The
/// longest mount point that is a component prefix of the path wins; a later line for the same
/// mount point (mounted over) wins over an earlier one.
pub fn mount_for(path: &Path, table: &str) -> Option<(PathBuf, String, String)> {
    let mut best: Option<(usize, PathBuf, String, String)> = None;
    for line in table.lines() {
        let fields: Vec<&str> = line.split(' ').collect();
        let Some(sep) = fields.iter().position(|f| *f == "-") else { continue };
        if fields.len() < 5 || fields.len() < sep + 3 {
            continue;
        }
        let mount = PathBuf::from(unescape(fields[4]));
        if !path.starts_with(&mount) {
            continue;
        }
        let depth = mount.components().filter(|c| matches!(c, Component::Normal(_))).count();
        if best.as_ref().is_none_or(|(d, ..)| depth >= *d) {
            best = Some((depth, mount, fields[sep + 1].to_string(), unescape(fields[sep + 2])));
        }
    }
    best.map(|(_, m, t, s)| (m, t, s))
}

/// The filesystem uuid under `base` (`<sysfs>/fs/btrfs`) with a device named like `source`'s
/// block device. With no match and exactly one filesystem, that one.
pub fn uuid_for(base: &Path, source: &str) -> Option<String> {
    let src = Path::new(source);
    let mut names: Vec<String> = Vec::new();
    if let Some(n) = src.file_name() {
        names.push(n.to_string_lossy().into_owned());
    }
    if let Ok(real) = std::fs::canonicalize(src) {
        if let Some(n) = real.file_name() {
            names.push(n.to_string_lossy().into_owned());
        }
    }
    let mut all = Vec::new();
    for e in std::fs::read_dir(base).ok()?.flatten() {
        let dir = e.path();
        if !dir.join("allocation").is_dir() {
            continue;
        }
        let uuid = e.file_name().to_string_lossy().into_owned();
        if names.iter().any(|n| dir.join("devices").join(n).exists()) {
            return Some(uuid);
        }
        all.push(uuid);
    }
    (all.len() == 1).then(|| all.remove(0))
}

fn read_u64(p: &Path) -> Option<u64> {
    std::fs::read_to_string(p).ok()?.trim().parse().ok()
}

/// The allocation numbers of one filesystem directory (`<sysfs>/fs/btrfs/<uuid>`).
pub fn read_allocation(fs: &Path) -> Option<BtrfsSpace> {
    let a = fs.join("allocation");
    let get = |kind: &str, file: &str| read_u64(&a.join(kind).join(file));
    let data_total = get("data", "total_bytes")?;
    let data_used = get("data", "bytes_used")?;
    let data_disk = get("data", "disk_total")?;
    let metadata_total = get("metadata", "total_bytes")?;
    let metadata_used = get("metadata", "bytes_used")?;
    let meta_disk = get("metadata", "disk_total")?;
    let system_disk = get("system", "disk_total").unwrap_or(0);
    let mut device_bytes = 0u64;
    for e in std::fs::read_dir(fs.join("devices")).ok()?.flatten() {
        device_bytes += read_u64(&e.path().join("size"))?.saturating_mul(512);
    }
    if device_bytes == 0 {
        return None;
    }
    let ratio = |disk: u64, total: u64, fallback: f64| if total > 0 && disk >= total { disk as f64 / total as f64 } else { fallback };
    Some(BtrfsSpace {
        uuid: String::new(),
        mount: PathBuf::new(),
        device_bytes,
        allocated_bytes: data_disk + meta_disk + system_disk,
        data_total,
        data_used,
        metadata_total,
        metadata_used,
        data_ratio: ratio(data_disk, data_total, 1.0),
        metadata_ratio: ratio(meta_disk, metadata_total, 2.0),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const G: u64 = 1 << 30;

    /// A fake `<root>/fs/btrfs/<uuid>` with one device `dev` of `dev_gib` and the allocation given.
    fn fake_fs(root: &Path, uuid: &str, dev: &str, dev_gib: u64, data: (u64, u64, u64), meta: (u64, u64, u64)) {
        let fs_dir = root.join("fs/btrfs").join(uuid);
        for (kind, (total, used, disk)) in [("data", data), ("metadata", meta), ("system", (8 << 20, 1 << 17, 16 << 20))] {
            let d = fs_dir.join("allocation").join(kind);
            fs::create_dir_all(&d).unwrap();
            fs::write(d.join("total_bytes"), format!("{total}\n")).unwrap();
            fs::write(d.join("bytes_used"), format!("{used}\n")).unwrap();
            fs::write(d.join("disk_total"), format!("{disk}\n")).unwrap();
        }
        let d = fs_dir.join("devices").join(dev);
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join("size"), format!("{}\n", dev_gib * G / 512)).unwrap();
    }

    fn roots(tmp: &Path, mountinfo: &str) -> Roots {
        let mi = tmp.join("mountinfo");
        fs::write(&mi, mountinfo).unwrap();
        Roots { sysfs: tmp.join("sys"), mountinfo: mi }
    }

    #[test]
    fn the_incident_layout_reads_as_no_unallocated_space_and_thin_metadata() {
        let tmp = tempfile::tempdir().unwrap();
        let home = fs::canonicalize(tmp.path()).unwrap().join("home");
        fs::create_dir_all(&home).unwrap();
        // 2026-11-24: device 950 GiB, data 915.85 total / 849 used, metadata DUP 17.00 / 16.49.
        let data = (91585 * G / 100, 849 * G, 91585 * G / 100);
        let meta = (17 * G, 1649 * G / 100, 34 * G);
        let dev = (91585 * G / 100 + 34 * G) / G + 1;
        fake_fs(&tmp.path().join("sys"), "6de2f25f", "nvme0n1p2", dev, data, meta);
        let mi = format!(
            "41 1 0:35 /@ / rw shared:1 - btrfs /dev/nvme0n1p2 rw,subvol=/@\n62 41 0:35 /@home {} rw shared:227 - btrfs /dev/nvme0n1p2 rw,subvol=/@home\n",
            home.display()
        );
        let r = roots(tmp.path(), &mi);
        let s = space_with(&home.join("not/yet/made"), &r).expect("btrfs read");
        assert_eq!(s.uuid, "6de2f25f");
        assert_eq!(s.mount, home);
        assert!(s.unallocated_gb() < 1.0, "{}", s.unallocated_gb());
        assert!((s.metadata_headroom_gb() - 0.51).abs() < 0.6, "{}", s.metadata_headroom_gb());
        assert!((s.metadata_ratio - 2.0).abs() < 1e-9);
        let res = Resources::default();
        let broken = floors_broken(&s, &res);
        assert_eq!(broken.len(), 2, "{broken:?}");
        let reason = floor_reason(&s, &res).unwrap();
        assert!(reason.contains("metadata headroom under 2 GB") && reason.contains("unallocated under 5 GB"), "{reason}");
    }

    #[test]
    fn healthy_btrfs_breaks_no_floor_and_counts_unallocated_space() {
        let tmp = tempfile::tempdir().unwrap();
        let mnt = fs::canonicalize(tmp.path()).unwrap();
        fake_fs(&tmp.path().join("sys"), "aaaa", "sda1", 500, (200 * G, 150 * G, 200 * G), (5 * G, 2 * G, 10 * G));
        let r = roots(tmp.path(), &format!("1 0 0:40 / {} rw - btrfs /dev/sda1 rw\n", mnt.display()));
        let s = space_with(&mnt, &r).unwrap();
        // unallocated = 500 - 200 - 10 - 0.016 GiB
        assert!((s.unallocated_gb() - 289.98).abs() < 0.1, "{}", s.unallocated_gb());
        assert!((s.data_free_gb() - (50.0 + s.unallocated_gb())).abs() < 0.01);
        assert!((s.metadata_headroom_gb() - (3.0 + s.unallocated_gb() / 2.0)).abs() < 0.01);
        assert!(floors_broken(&s, &Resources::default()).is_empty());
        assert!(floor_reason(&s, &Resources::default()).is_none());
    }

    #[test]
    fn floors_of_zero_are_off() {
        let s = BtrfsSpace::pinned(0.1, 0.0);
        let res = Resources { btrfs_metadata_floor_gb: 0.0, btrfs_unallocated_floor_gb: 0.0, ..Resources::default() };
        assert!(floors_broken(&s, &res).is_empty());
        let only_meta = Resources { btrfs_unallocated_floor_gb: 0.0, ..Resources::default() };
        assert_eq!(floors_broken(&s, &only_meta), vec!["metadata headroom under 2 GB".to_string()]);
    }

    #[test]
    fn pinned_readings_round_trip() {
        let s = BtrfsSpace::pinned(3.0, 1.0);
        assert!((s.unallocated_gb() - 1.0).abs() < 1e-6);
        assert!((s.metadata_headroom_gb() - 3.0).abs() < 1e-6);
    }

    #[test]
    fn a_non_btrfs_mount_reads_none() {
        let tmp = tempfile::tempdir().unwrap();
        let mnt = fs::canonicalize(tmp.path()).unwrap();
        fake_fs(&tmp.path().join("sys"), "aaaa", "sda1", 500, (200 * G, 150 * G, 200 * G), (5 * G, 2 * G, 10 * G));
        let mi = format!("1 0 0:40 / / rw - btrfs /dev/sda1 rw\n2 1 8:2 / {} rw - ext4 /dev/sda2 rw\n", mnt.display());
        assert!(space_with(&mnt, &roots(tmp.path(), &mi)).is_none());
    }

    #[test]
    fn the_device_is_matched_among_several_filesystems() {
        let tmp = tempfile::tempdir().unwrap();
        let mnt = fs::canonicalize(tmp.path()).unwrap();
        let sys = tmp.path().join("sys");
        fake_fs(&sys, "one", "sda1", 100, (50 * G, 10 * G, 50 * G), (G, G / 2, 2 * G));
        fake_fs(&sys, "two", "sdb1", 900, (100 * G, 10 * G, 100 * G), (G, G / 2, 2 * G));
        let r = roots(tmp.path(), &format!("1 0 0:40 / {} rw - btrfs /dev/sdb1 rw\n", mnt.display()));
        assert_eq!(space_with(&mnt, &r).unwrap().uuid, "two");
        // No device match and two filesystems: unknown, not a guess.
        let r = roots(tmp.path(), &format!("1 0 0:40 / {} rw - btrfs /dev/sdz9 rw\n", mnt.display()));
        assert!(space_with(&mnt, &r).is_none());
        // No device match and one filesystem: that one.
        fs::remove_dir_all(sys.join("fs/btrfs/one")).unwrap();
        assert_eq!(space_with(&mnt, &r).unwrap().uuid, "two");
    }

    #[test]
    fn mount_lookup_takes_the_longest_prefix_and_unescapes() {
        let t = "1 0 0:1 / / rw - ext4 /dev/sda1 rw\n2 1 0:2 / /home rw - btrfs /dev/nvme0n1p2 rw\n3 2 0:3 / /home/a\\040b rw - xfs /dev/sdc rw\n";
        assert_eq!(mount_for(Path::new("/home/x/y"), t).unwrap().1, "btrfs");
        assert_eq!(mount_for(Path::new("/home/a b/c"), t).unwrap().1, "xfs");
        assert_eq!(mount_for(Path::new("/homes"), t).unwrap().1, "ext4");
        assert_eq!(mount_for(Path::new("/home"), t).unwrap().0, PathBuf::from("/home"));
    }

    /// Prints this host's reading for `KADS_BTRFS_PATH` (default `/home`). Run by hand:
    /// `cargo test -p kads-quota host_reading -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn host_reading() {
        let path = PathBuf::from(std::env::var("KADS_BTRFS_PATH").unwrap_or_else(|_| "/home".into()));
        let s = space(&path);
        println!("{}: {:?}", path.display(), s);
        if let Some(s) = s {
            println!("{}", s.describe());
            println!("statvfs {:?} GB, effective {:?} GB", crate::resources::statvfs_free_gb(&path), crate::resources::free_disk_gb(&path));
            println!("floors broken (defaults): {:?}", floors_broken(&s, &Resources::default()));
        }
    }

    #[test]
    fn a_tree_missing_a_file_reads_none() {
        let tmp = tempfile::tempdir().unwrap();
        fake_fs(tmp.path(), "u", "sda1", 100, (50 * G, 10 * G, 50 * G), (G, G / 2, 2 * G));
        fs::remove_file(tmp.path().join("fs/btrfs/u/allocation/metadata/bytes_used")).unwrap();
        assert!(read_allocation(&tmp.path().join("fs/btrfs/u")).is_none());
    }
}
