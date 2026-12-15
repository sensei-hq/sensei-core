//! Builds-volume setup primitives for install/configure (#30): the
//! approved creation step lives here (host probes belong to
//! foundation), while the daemon ticks in `sensei-engine` only ever
//! consume a volume somebody already created. Detection is
//! disk-derived; creation is `diskutil apfs addVolume` on the boot
//! volume's container, run only from the explicit setup action.

use std::path::{Path, PathBuf};

/// The default builds-volume root (the scripts' `BUILD_VOLUME`).
pub const DEFAULT_ROOT: &str = "/Volumes/Builds";

/// The configured builds-volume root for setup surfaces: the
/// `BUILD_VOLUME` environment override the scripts honor, else the
/// default. (The daemon's `builds_volume.root` setting is the
/// runtime twin; setup happens before/independent of a daemon DB.)
pub fn configured_root() -> PathBuf {
    match std::env::var("BUILD_VOLUME") {
        Ok(v) if !v.trim().is_empty() => PathBuf::from(v.trim()),
        _ => PathBuf::from(DEFAULT_ROOT),
    }
}

/// Whether the volume root exists as a directory.
pub fn exists(root: &Path) -> bool {
    root.is_dir()
}

/// The volume name `diskutil` should create for `root` (its final
/// component, e.g. `Builds` for `/Volumes/Builds`).
pub fn volume_name(root: &Path) -> Option<String> {
    root.file_name().map(|n| n.to_string_lossy().to_string())
}

/// The boot volume's APFS container, from `diskutil info /`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootContainer {
    /// Container reference disk identifier (e.g. `disk3`).
    pub container: String,
    /// Free bytes in the container, when diskutil reported them.
    pub free_bytes: Option<u64>,
}

/// Parse `diskutil info /` output into the boot container. Pure so
/// the shape is pinned by fixtures, not by a live disk.
pub fn parse_boot_container(info: &str) -> Option<BootContainer> {
    let mut container: Option<String> = None;
    let mut free_bytes: Option<u64> = None;
    for line in info.lines() {
        let Some((key, value)) = line.split_once(':') else { continue };
        match key.trim() {
            "APFS Container" => {
                let token = value.split_whitespace().next();
                container = token.map(str::to_string);
            }
            "Container Free Space" => {
                // `76.2 GB (76194676736 Bytes) (...)` — the exact
                // byte count sits in the first parentheses.
                if let Some(start) = value.find('(') {
                    let rest = &value[start + 1..];
                    if let Some(end) = rest.find(" Bytes)") {
                        free_bytes = rest[..end].trim().parse::<u64>().ok();
                    }
                }
            }
            _ => {}
        }
    }
    container.map(|container| BootContainer { container, free_bytes })
}

/// The `diskutil` arguments that create a pool-shared APFS volume
/// (no `-reserve`: the volume grows into the container like the
/// hand-made one the scripts assume).
pub fn create_argv(container: &str, name: &str) -> Vec<String> {
    vec![
        "apfs".to_string(),
        "addVolume".to_string(),
        container.to_string(),
        "APFS".to_string(),
        name.to_string(),
    ]
}

/// Identify the boot volume's container by asking diskutil.
#[cfg(target_os = "macos")]
pub fn boot_container() -> Result<BootContainer, String> {
    let out = std::process::Command::new("diskutil")
        .args(["info", "/"])
        .output()
        .map_err(|e| format!("run diskutil info /: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let last = err.lines().last().unwrap_or("diskutil info failed");
        return Err(format!("diskutil info / failed: {last}"));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    parse_boot_container(&text)
        .ok_or_else(|| "no APFS container found for the boot volume".to_string())
}

/// Volume creation is a macOS setup path; other platforms refuse
/// with a named reason.
#[cfg(not(target_os = "macos"))]
pub fn boot_container() -> Result<BootContainer, String> {
    Err("builds volume setup is only supported on macOS".to_string())
}

/// Create the volume with `sudo diskutil apfs addVolume …`. Stdout
/// and stderr are captured (sudo still prompts on the tty) so a
/// failure can name diskutil's own last line.
#[cfg(target_os = "macos")]
pub fn create_volume(container: &str, name: &str) -> Result<(), String> {
    let out = std::process::Command::new("sudo")
        .arg("diskutil")
        .args(create_argv(container, name))
        .output()
        .map_err(|e| format!("run sudo diskutil: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    let err = String::from_utf8_lossy(&out.stderr);
    let last = err.lines().last().unwrap_or("diskutil addVolume failed");
    Err(format!("diskutil addVolume failed: {last}"))
}

/// Volume creation is a macOS setup path; other platforms refuse
/// with a named reason.
#[cfg(not(target_os = "macos"))]
pub fn create_volume(_container: &str, _name: &str) -> Result<(), String> {
    Err("builds volume setup is only supported on macOS".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    // Captured shape from a real `diskutil info /` on this host class
    // (values differ per machine; the line shapes are diskutil's).
    const INFO: &str = "   Device Node:               /dev/disk3s1s1\n   Volume Name:               Macintosh HD\n   File System Personality:   APFS\n   Container Total Space:     994.7 GB (994662584320 Bytes) (exactly 1942700360 512-Byte-Units)\n   Container Free Space:      76.2 GB (76194676736 Bytes) (exactly 148817728 512-Byte-Units)\n   APFS Container:            disk3\n";

    #[test]
    fn parse_boot_container_reads_container_and_free_bytes() {
        let got = parse_boot_container(INFO).expect("container parsed");
        assert_eq!(got.container, "disk3");
        assert_eq!(got.free_bytes, Some(76_194_676_736));
    }

    #[test]
    fn parse_boot_container_missing_container_is_none() {
        assert!(parse_boot_container("   Volume Name:               USB\n").is_none());
    }

    #[test]
    fn create_argv_is_pool_shared_add_volume() {
        assert_eq!(
            create_argv("disk3", "Builds"),
            vec!["apfs", "addVolume", "disk3", "APFS", "Builds"]
        );
    }

    #[test]
    fn volume_name_is_the_final_component() {
        assert_eq!(volume_name(Path::new("/Volumes/Builds")).as_deref(), Some("Builds"));
        assert_eq!(volume_name(Path::new("/")).as_deref(), None);
    }

    #[test]
    fn exists_tracks_directory_presence() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(!exists(&tmp.path().join("missing")));
        std::fs::create_dir_all(tmp.path().join("Builds")).unwrap();
        assert!(exists(&tmp.path().join("Builds")));
    }
}
