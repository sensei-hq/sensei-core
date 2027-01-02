//! Disk + memory guardrail MEASUREMENT (#53), slice 1: how big sensei's own
//! growth is, how much room the volume has, and pure threshold assessment.
//!
//! Enforcement (pruning execution, scan deferral, the memory watchdog) and
//! doctor/health surfacing are later slices; this module is the measuring
//! half everyone else consumes. Nothing here deletes or pauses anything.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Total/free bytes of the volume holding `path`, when the OS will say.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VolumeSpace {
    pub total_bytes: u64,
    pub free_bytes: u64,
}

/// The volume holding `path` (longest matching mount), or None when no
/// mount table entry covers it.
pub fn volume_space(path: &Path) -> Option<VolumeSpace> {
    fn best_for<'a>(disks: &'a sysinfo::Disks, path: &Path) -> Option<&'a sysinfo::Disk> {
        disks
            .iter()
            .filter(|d| path.starts_with(d.mount_point()))
            .max_by_key(|d| d.mount_point().as_os_str().len())
    }
    let disks = sysinfo::Disks::new_with_refreshed_list();
    // Try the path as given first; a symlinked spelling (`/tmp/...` on
    // macOS) may only prefix-match its canonical form against the mounts.
    let disk = best_for(&disks, path)
        .filter(|d| d.mount_point().as_os_str().len() > 1)
        .or_else(|| path.canonicalize().ok().and_then(|c| best_for(&disks, &c)))
        .or_else(|| best_for(&disks, path))?;
    Some(VolumeSpace { total_bytes: disk.total_space(), free_bytes: disk.available_space() })
}

/// Total bytes of regular files under `path`, recursively. Symlinks are not
/// followed and not counted; unreadable entries are skipped, never fatal —
/// a footprint estimate that errors on one protected file helps nobody.
pub fn dir_size_bytes(path: &Path) -> u64 {
    let mut total: u64 = 0;
    let mut stack: Vec<PathBuf> = vec![path.to_path_buf()];
    while let Some(p) = stack.pop() {
        let Ok(md) = std::fs::symlink_metadata(&p) else { continue };
        if md.file_type().is_symlink() {
            continue;
        }
        if md.is_dir() {
            if let Ok(rd) = std::fs::read_dir(&p) {
                stack.extend(rd.flatten().map(|e| e.path()));
            }
        } else if md.is_file() {
            total = total.saturating_add(md.len());
        }
    }
    total
}

/// What sensei's own growth measures right now. Filesystem-only: the
/// database size needs a query and is layered on by the surfacing slice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SenseiFootprint {
    /// Whole `~/.sensei/` tree.
    pub sensei_dir_bytes: u64,
    /// `senseid.log*` files directly in the sensei dir (current + rotations).
    pub log_bytes: u64,
    /// `backup/pre-reconcile/` total bytes.
    pub backups_bytes: u64,
    /// Number of pre-reconcile backup entries.
    pub backups_count: usize,
    /// Builds-volume bytes when a root was given and exists.
    pub builds_volume_bytes: Option<u64>,
}

/// Measure the sensei footprint under `sensei_dir` (pass
/// `SenseiConfig::sensei_dir()`), optionally including the builds volume.
pub fn measure_footprint(sensei_dir: &Path, builds_root: Option<&Path>) -> SenseiFootprint {
    let backups_dir = sensei_dir.join("backup").join("pre-reconcile");
    let backups_count = std::fs::read_dir(&backups_dir).map(|rd| rd.flatten().count()).unwrap_or(0);
    let log_bytes = std::fs::read_dir(sensei_dir)
        .map(|rd| {
            rd.flatten()
                .filter_map(|e| {
                    let name = e.file_name();
                    let is_log = name
                        .to_str()
                        .is_some_and(|n| n == "senseid.log" || n.starts_with("senseid.log."));
                    if is_log {
                        e.metadata().ok().filter(|m| m.is_file()).map(|m| m.len())
                    } else {
                        None
                    }
                })
                .sum()
        })
        .unwrap_or(0);
    SenseiFootprint {
        sensei_dir_bytes: dir_size_bytes(sensei_dir),
        log_bytes,
        backups_bytes: dir_size_bytes(&backups_dir),
        backups_count,
        builds_volume_bytes: builds_root.filter(|r| r.is_dir()).map(dir_size_bytes),
    }
}

/// Guardrail thresholds: warn/critical free-space lines (either the byte
/// floor OR the fraction of the volume trips — a 4 TiB volume at 4 % free
/// is fine in bytes and not fine in headroom) and how many pre-reconcile
/// backups always survive a prune.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GuardrailThresholds {
    pub warn_free_bytes: u64,
    pub warn_free_fraction: f64,
    pub critical_free_bytes: u64,
    pub critical_free_fraction: f64,
    pub keep_backups: usize,
}

impl Default for GuardrailThresholds {
    fn default() -> Self {
        Self {
            warn_free_bytes: 5 * 1024 * 1024 * 1024,
            warn_free_fraction: 0.10,
            critical_free_bytes: 1024 * 1024 * 1024,
            critical_free_fraction: 0.02,
            keep_backups: 3,
        }
    }
}

/// How many backups a prune must always keep, from a config string:
/// positive values win, anything else (absent, zero, garbage) is the
/// default — a setting must never be able to mean "keep nothing", the
/// same rule as retention parsing in `config`.
pub fn parse_keep_backups(raw: Option<&str>) -> usize {
    raw.and_then(|s| s.trim().parse::<usize>().ok()).filter(|n| *n > 0).unwrap_or(3)
}

/// Free-space guardrail level for one volume measurement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuardrailLevel {
    Ok,
    Warn,
    Critical,
}

/// Assess one volume against the thresholds. Critical is checked first;
/// either bound (bytes or fraction) trips its level.
pub fn assess(space: &VolumeSpace, t: &GuardrailThresholds) -> GuardrailLevel {
    let frac = if space.total_bytes == 0 {
        1.0
    } else {
        space.free_bytes as f64 / space.total_bytes as f64
    };
    if space.free_bytes < t.critical_free_bytes || frac < t.critical_free_fraction {
        return GuardrailLevel::Critical;
    }
    if space.free_bytes < t.warn_free_bytes || frac < t.warn_free_fraction {
        return GuardrailLevel::Warn;
    }
    GuardrailLevel::Ok
}

/// Outcome of one backup prune run. Failures are named, never masked: a
/// candidate that could not be removed lands in `failed` with its error.
/// Callers must log/keep this report — it is the auditable record.
#[derive(Debug, Clone, PartialEq)]
pub struct BackupPruneReport {
    pub removed: Vec<PathBuf>,
    pub kept: Vec<PathBuf>,
    pub bytes_freed: u64,
    pub failed: Vec<(PathBuf, String)>,
}

/// Delete every prune candidate under `backups_dir`, keeping the newest
/// `keep_newest` entries (floored to 1 — the newest backup is never
/// deleted). A missing directory is an empty report, not an error;
/// entries that cannot be stat'ed or removed are reported in `failed`,
/// never silently skipped.
pub fn prune_backups(backups_dir: &Path, keep_newest: usize) -> Result<BackupPruneReport, String> {
    let rd = match std::fs::read_dir(backups_dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(BackupPruneReport {
                removed: Vec::new(),
                kept: Vec::new(),
                bytes_freed: 0,
                failed: Vec::new(),
            });
        }
        Err(e) => {
            return Err(format!("cannot list backups in {}: {e}", backups_dir.display()));
        }
    };

    let mut failed: Vec<(PathBuf, String)> = Vec::new();
    let mut entries: Vec<(PathBuf, SystemTime)> = Vec::new();
    for entry in rd {
        match entry {
            Ok(e) => {
                let p = e.path();
                match e.metadata() {
                    // Modified time is the only ordering signal a backup dir
                    // carries; an entry we cannot stat cannot be judged
                    // new or old, so it is named in `failed`, never pruned.
                    Ok(md) => match md.modified() {
                        Ok(m) => entries.push((p, m)),
                        Err(err) => failed.push((p, err.to_string())),
                    },
                    Err(err) => failed.push((p, err.to_string())),
                }
            }
            Err(err) => failed.push((backups_dir.to_path_buf(), err.to_string())),
        }
    }

    let candidates = backup_prune_candidates(&entries, keep_newest);
    let kept: Vec<PathBuf> =
        entries.iter().map(|(p, _)| p.clone()).filter(|p| !candidates.contains(p)).collect();

    let mut removed: Vec<PathBuf> = Vec::new();
    let mut bytes_freed: u64 = 0;
    for cand in &candidates {
        let size = dir_size_bytes(cand);
        let outcome = match std::fs::symlink_metadata(cand) {
            Ok(md) if md.is_dir() && !md.file_type().is_symlink() => std::fs::remove_dir_all(cand),
            Ok(_) => std::fs::remove_file(cand),
            Err(e) => Err(e),
        };
        match outcome {
            Ok(()) => {
                removed.push(cand.clone());
                bytes_freed = bytes_freed.saturating_add(size);
            }
            Err(e) => failed.push((cand.clone(), e.to_string())),
        }
    }

    Ok(BackupPruneReport { removed, kept, bytes_freed, failed })
}

/// Whether indexing should defer at this guardrail level (#53): only
/// Critical defers. Indexing is rebuildable; capture never defers —
/// callers must not apply this to capture paths.
pub fn should_defer_indexing(level: GuardrailLevel) -> bool {
    level == GuardrailLevel::Critical
}

/// Default daemon RSS ceiling (2 GiB) for the memory guardrail (#53
/// slice 3). Above it, indexing defers; capture and reads do not.
pub const DEFAULT_MEMORY_LIMIT_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// True when `rss_bytes` is at or over `limit_bytes`. A limit of 0
/// disables the guardrail (never pressure) — the retention-style rule
/// that a setting must not silently mean "always defer".
pub fn memory_under_pressure(rss_bytes: u64, limit_bytes: u64) -> bool {
    limit_bytes > 0 && rss_bytes >= limit_bytes
}

/// Resident set size of `pid` in bytes, when the OS will say (None for a
/// dead/foreign pid). The watchdog's measurement half; the pause/resume
/// wiring around it is daemon-side.
pub fn process_rss_bytes(pid: u32) -> Option<u64> {
    let sys = sysinfo::System::new_with_specifics(
        sysinfo::RefreshKind::nothing().with_processes(sysinfo::ProcessRefreshKind::everything()),
    );
    sys.process(sysinfo::Pid::from(pid as usize)).map(|p| p.memory())
}

/// Which backups a prune may delete: everything older than the newest
/// `keep_newest` — and the newest overall is NEVER a candidate, even when
/// `keep_newest` is 0 (floored to 1). Input is (path, modified) pairs in
/// any order; ties break by path so the answer is deterministic.
pub fn backup_prune_candidates(
    backups: &[(PathBuf, SystemTime)],
    keep_newest: usize,
) -> Vec<PathBuf> {
    let keep = keep_newest.max(1);
    let mut sorted: Vec<&(PathBuf, SystemTime)> = backups.iter().collect();
    // Newest first; path descending breaks time ties deterministically.
    sorted.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.0.cmp(&a.0)));
    // Oldest first in the answer: prune order.
    sorted
        .into_iter()
        .skip(keep)
        .map(|(p, _)| p.clone())
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(root: &Path, rel: &str, bytes: usize) {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, vec![7u8; bytes]).unwrap();
    }

    #[test]
    fn volume_space_reports_a_real_volume() {
        let t = tempfile::tempdir().unwrap();
        let got = volume_space(t.path()).expect("tempdir sits on a real volume");
        assert!(got.total_bytes > 0);
        assert!(got.free_bytes <= got.total_bytes);
    }

    #[test]
    fn dir_size_sums_files_and_never_follows_symlinks() {
        let t = tempfile::tempdir().unwrap();
        w(t.path(), "a.bin", 10);
        w(t.path(), "sub/b.bin", 20);
        // Symlink to a file and a cycle back to the parent: neither counted,
        // neither hangs the walk.
        std::os::unix::fs::symlink(t.path().join("a.bin"), t.path().join("link.bin")).unwrap();
        std::os::unix::fs::symlink(t.path(), t.path().join("sub/cycle")).unwrap();

        assert_eq!(dir_size_bytes(t.path()), 30);
        assert_eq!(dir_size_bytes(&t.path().join("does-not-exist")), 0);
    }

    #[test]
    fn measure_footprint_breaks_out_logs_and_backups() {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path();
        w(dir, "senseid.log", 100);
        w(dir, "senseid.log.1", 50);
        w(dir, "other.txt", 10);
        w(dir, "backup/pre-reconcile/b1/f.dump", 30);
        w(dir, "backup/pre-reconcile/b2/f.dump", 20);

        let got = measure_footprint(dir, None);
        assert_eq!(got.sensei_dir_bytes, 210);
        assert_eq!(got.log_bytes, 150);
        assert_eq!(got.backups_bytes, 50);
        assert_eq!(got.backups_count, 2);
        assert_eq!(got.builds_volume_bytes, None);

        let builds = t.path().join("builds");
        w(&builds, "ws/out.bin", 40);
        let got = measure_footprint(dir, Some(&builds));
        assert_eq!(got.builds_volume_bytes, Some(40));
    }

    #[test]
    fn assess_trips_on_either_bound_critical_first() {
        let t = GuardrailThresholds::default();
        let gib = 1024 * 1024 * 1024u64;
        let space =
            |free_gib: u64| VolumeSpace { total_bytes: 100 * gib, free_bytes: free_gib * gib };
        assert_eq!(assess(&space(20), &t), GuardrailLevel::Ok);
        // 9 GiB free: above the byte floor, below 10% of 100 GiB.
        assert_eq!(assess(&space(9), &t), GuardrailLevel::Warn);
        // 4 GiB free: below the 5 GiB byte floor.
        assert_eq!(assess(&space(4), &t), GuardrailLevel::Warn);
        // 3 GiB free: 3% — above critical fraction, below warn bytes.
        assert_eq!(assess(&space(3), &t), GuardrailLevel::Warn);
        // 0 GiB: below every critical bound.
        assert_eq!(assess(&space(0), &t), GuardrailLevel::Critical);
        // Small volume: 600 MiB of 10 GiB trips critical bytes AND fraction.
        let small = VolumeSpace { total_bytes: 10 * gib, free_bytes: gib / 2 };
        assert_eq!(assess(&small, &t), GuardrailLevel::Critical);
    }

    #[test]
    fn backup_prune_candidates_keep_the_newest_never_zero() {
        let base = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        let at = |name: &str, secs: u64| {
            (PathBuf::from(name), base + std::time::Duration::from_secs(secs))
        };
        let backups =
            vec![at("b3", 300), at("b1", 100), at("b5", 500), at("b2", 200), at("b4", 400)];

        assert_eq!(
            backup_prune_candidates(&backups, 3),
            vec![PathBuf::from("b1"), PathBuf::from("b2")]
        );
        assert_eq!(backup_prune_candidates(&backups, 99), Vec::<PathBuf>::new());
        // keep_newest = 0 floors to 1: the newest backup always survives.
        let got = backup_prune_candidates(&backups, 0);
        assert_eq!(got.len(), 4);
        assert!(!got.contains(&PathBuf::from("b5")));
    }

    #[test]
    fn prune_backups_deletes_only_candidates_and_reports() {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("pre-reconcile");
        for (name, bytes) in [("b1", 10usize), ("b2", 20), ("b3", 30), ("b4", 40), ("b5", 50)] {
            w(&dir, &format!("{name}/f.dump"), bytes);
        }

        let report = prune_backups(&dir, 3).unwrap();
        assert_eq!(report.removed, vec![dir.join("b1"), dir.join("b2")], "oldest first");
        assert_eq!(report.bytes_freed, 30);
        assert!(report.failed.is_empty(), "failures: {:?}", report.failed);
        let mut kept = report.kept.clone();
        kept.sort();
        assert_eq!(kept, vec![dir.join("b3"), dir.join("b4"), dir.join("b5")]);
        assert!(dir.join("b5/f.dump").exists(), "newest survives");
        assert!(!dir.join("b1").exists());
    }

    #[test]
    fn prune_backups_missing_dir_is_empty_and_zero_keep_still_protects_newest() {
        let t = tempfile::tempdir().unwrap();
        let missing = t.path().join("nope");
        let report = prune_backups(&missing, 3).unwrap();
        assert_eq!(report.removed, Vec::<PathBuf>::new());
        assert_eq!(report.bytes_freed, 0);

        let dir = t.path().join("pre");
        w(&dir, "only/f.dump", 10);
        let report = prune_backups(&dir, 0).unwrap();
        assert!(report.removed.is_empty(), "keep floored to 1 protects the only backup");
        assert!(dir.join("only/f.dump").exists());
    }

    #[test]
    fn prune_backups_names_failures_instead_of_masking() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("pre-reconcile");
        for name in ["b1", "b2", "b3"] {
            w(&dir, &format!("{name}/f.dump"), 10);
        }
        // Read-only parent: removals fail; the report must NAME them.
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).unwrap();
        let report = prune_backups(&dir, 1);
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let report = report.unwrap();
        assert!(report.removed.is_empty());
        assert_eq!(report.failed.len(), 2, "both candidates named: {:?}", report.failed);
    }

    #[test]
    fn memory_pressure_trips_at_the_limit_and_zero_disables() {
        assert!(!memory_under_pressure(0, 100));
        assert!(!memory_under_pressure(99, 100));
        assert!(memory_under_pressure(100, 100), "at the limit is pressure");
        assert!(memory_under_pressure(101, 100));
        assert!(
            !memory_under_pressure(u64::MAX, 0),
            "limit 0 disables the guardrail, never always-defers"
        );
        assert_eq!(DEFAULT_MEMORY_LIMIT_BYTES, 2 * 1024 * 1024 * 1024);
    }

    #[test]
    fn process_rss_reads_self_and_misses_the_dead() {
        let me = process_rss_bytes(std::process::id()).expect("self has an RSS");
        assert!(me > 0);
        assert_eq!(process_rss_bytes(999_999_999), None);
    }

    #[test]
    fn only_critical_defers_indexing() {
        assert!(!should_defer_indexing(GuardrailLevel::Ok));
        assert!(!should_defer_indexing(GuardrailLevel::Warn));
        assert!(should_defer_indexing(GuardrailLevel::Critical));
    }

    #[test]
    fn keep_backups_parsing_never_means_keep_nothing() {
        assert_eq!(parse_keep_backups(None), 3);
        assert_eq!(parse_keep_backups(Some("5")), 5);
        assert_eq!(parse_keep_backups(Some("0")), 3);
        assert_eq!(parse_keep_backups(Some("-2")), 3);
        assert_eq!(parse_keep_backups(Some("junk")), 3);
    }
}
