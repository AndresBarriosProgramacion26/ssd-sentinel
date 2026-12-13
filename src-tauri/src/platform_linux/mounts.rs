//! Mountpoint resolution, FITRIM helpers, `FS_IOC_FIEMAP` extent queries, and partition span checks.

use super::parsers::{
    mount_is_read_only_in_str, parse_mountinfo_str, unescape_mount_field, MountEntry,
};
use super::{read_u64, resolve_dm_parent_disks};
use crate::linux_priv::{self, HelperOp};
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::Path,
};

pub fn mounted_volumes() -> Vec<MountEntry> {
    let Ok(raw) = fs::read_to_string("/proc/self/mountinfo") else {
        return Vec::new();
    };
    parse_mountinfo_str(&raw)
        .into_iter()
        .filter(|e| {
            e.mount_point.starts_with('/')
                && !matches!(
                    e.fstype.as_str(),
                    "proc"
                        | "sysfs"
                        | "devtmpfs"
                        | "tmpfs"
                        | "overlay"
                        | "devpts"
                        | "cgroup"
                        | "cgroup2"
                        | "pstore"
                        | "bpf"
                        | "tracefs"
                        | "securityfs"
                        | "debugfs"
                        | "hugetlbfs"
                        | "mqueue"
                        | "configfs"
                        | "fusectl"
                        | "autofs"
                        | "efivarfs"
                        | "binfmt_misc"
                )
        })
        .collect()
}

pub fn fstrim_volume(mount_point: &str) -> Result<Value, String> {
    if linux_priv::is_root() {
        return linux_priv::trim_mount_point_local(mount_point);
    }
    if linux_priv::is_helper_active() {
        return linux_priv::call(HelperOp::FsTrim {
            mount_point: mount_point.to_owned(),
        });
    }
    linux_priv::trim_mount_point_local(mount_point)
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct FiemapExtentRaw {
    fe_logical: u64,
    fe_physical: u64,
    fe_length: u64,
    fe_reserved64: [u64; 2],
    fe_flags: u32,
    fe_reserved: [u32; 3],
}

#[repr(C)]
struct FiemapHeaderRaw {
    fm_start: u64,
    fm_length: u64,
    fm_flags: u32,
    fm_mapped_extents: u32,
    fm_extent_count: u32,
    fm_reserved: u32,
}

const FS_IOC_FIEMAP: libc::c_ulong = 0xC020_660B;
const FIEMAP_FLAG_SYNC: u32 = 0x0000_0001;
const FIEMAP_EXTENT_LAST: u32 = 0x0000_0001;

/// Queries physical extents `(physical_byte_offset, length_bytes)` for a regular file
/// via Linux `FS_IOC_FIEMAP` (read-only, zero mutation).
pub fn fiemap_extents(path: &Path) -> Option<Vec<(u64, u64)>> {
    use std::os::unix::io::AsRawFd;
    let file = fs::File::open(path).ok()?;
    let mut all = Vec::new();
    let mut start = 0u64;
    const BATCH: usize = 64;
    let hdr_size = std::mem::size_of::<FiemapHeaderRaw>();
    let ext_size = std::mem::size_of::<FiemapExtentRaw>();
    let mut buf = vec![0u8; hdr_size + BATCH * ext_size];

    for _ in 0..256 {
        buf.fill(0);
        let hdr = FiemapHeaderRaw {
            fm_start: start,
            fm_length: u64::MAX - start,
            fm_flags: FIEMAP_FLAG_SYNC,
            fm_mapped_extents: 0,
            fm_extent_count: BATCH as u32,
            fm_reserved: 0,
        };
        unsafe {
            std::ptr::write_unaligned(buf.as_mut_ptr().cast::<FiemapHeaderRaw>(), hdr);
        }
        let rc = unsafe { libc::ioctl(file.as_raw_fd(), FS_IOC_FIEMAP as _, buf.as_mut_ptr()) };
        if rc != 0 {
            return (!all.is_empty()).then_some(all);
        }
        let out_hdr = unsafe { std::ptr::read_unaligned(buf.as_ptr().cast::<FiemapHeaderRaw>()) };
        let count = (out_hdr.fm_mapped_extents as usize).min(BATCH);
        if count == 0 {
            break;
        }
        let mut last = false;
        let mut next_start = start;
        for i in 0..count {
            let off = hdr_size + i * ext_size;
            let ext = unsafe {
                std::ptr::read_unaligned(
                    buf[off..off + ext_size].as_ptr().cast::<FiemapExtentRaw>(),
                )
            };
            const FIEMAP_EXTENT_NON_PHYSICAL: u32 = 0x0000_0002 // UNKNOWN
                | 0x0000_0004 // DELALLOC
                | 0x0000_0008 // ENCODED
                | 0x0000_0200 // DATA_INLINE
                | 0x0000_0400; // DATA_TAIL
            if ext.fe_flags & FIEMAP_EXTENT_NON_PHYSICAL == 0 && ext.fe_length > 0 {
                all.push((ext.fe_physical, ext.fe_length));
            }
            next_start = ext.fe_logical.saturating_add(ext.fe_length);
            if ext.fe_flags & FIEMAP_EXTENT_LAST != 0 {
                last = true;
            }
        }
        if last || next_start <= start {
            break;
        }
        start = next_start;
    }
    Some(all)
}

/// Returns `(partition_offset_bytes, partition_size_bytes)` for a Linux volume mount point.
pub fn volume_disk_span(device_path: &str) -> Option<(u64, u64)> {
    let canonical = fs::canonicalize(device_path).ok()?;
    let name = canonical.file_name()?.to_string_lossy().into_owned();
    if name.starts_with("dm-")
        || name.starts_with("md")
        || name.starts_with("loop")
        || name.starts_with("zram")
    {
        return None;
    }
    let class_dir = Path::new("/sys/class/block").join(&name);
    let start_sectors = read_u64(&class_dir.join("start")).unwrap_or(0);
    let size_sectors = read_u64(&class_dir.join("size"))?;
    Some((
        start_sectors.saturating_mul(512),
        size_sectors.saturating_mul(512),
    ))
}

/// Returns true when half-open byte intervals `[a_start, a_start + a_len)` and
/// `[b_start, b_start + b_len)` share at least one byte.
pub fn ranges_overlap(a_start: u64, a_len: u64, b_start: u64, b_len: u64) -> bool {
    if a_len == 0 || b_len == 0 {
        return false;
    }
    let a_end = a_start.saturating_add(a_len);
    let b_end = b_start.saturating_add(b_len);
    a_start < b_end && b_start < a_end
}

/// Resolves a Linux block device node (`/dev/sda`, `/dev/sda1`, `/dev/nvme0n1p2`) to
/// `(parent_disk_name, partition_start_bytes)` using `/sys/class/block`.
fn resolve_disk_and_offset(device_path: &str) -> Option<(String, u64)> {
    let canonical = fs::canonicalize(device_path).ok()?;
    let name = canonical.file_name()?.to_string_lossy().into_owned();
    let class_dir = Path::new("/sys/class/block").join(&name);
    if class_dir.join("partition").is_file() {
        let start_bytes = read_u64(&class_dir.join("start"))
            .unwrap_or(0)
            .saturating_mul(512);
        let resolved_sys = fs::canonicalize(&class_dir).ok()?;
        let parent_name = resolved_sys
            .parent()?
            .file_name()?
            .to_string_lossy()
            .into_owned();
        Some((parent_name, start_bytes))
    } else if class_dir.exists() {
        Some((name, 0))
    } else {
        None
    }
}

/// Lists all kernel partitions on a physical disk as `(device_path, start_bytes, size_bytes)`.
pub fn disk_partition_spans(disk_device: &str) -> Vec<(String, u64, u64)> {
    let Some((disk_name, _)) = resolve_disk_and_offset(disk_device) else {
        return Vec::new();
    };
    let bdir = Path::new("/sys/block").join(&disk_name);
    let Ok(entries) = fs::read_dir(&bdir) else {
        return Vec::new();
    };
    let mut parts = Vec::new();
    for entry in entries.filter_map(Result::ok) {
        let sp = entry.path();
        if !sp.join("partition").is_file() {
            continue;
        }
        let pname = entry.file_name().to_string_lossy().into_owned();
        let start = read_u64(&sp.join("start")).unwrap_or(0).saturating_mul(512);
        let size = read_u64(&sp.join("size")).unwrap_or(0).saturating_mul(512);
        if size > 0 {
            parts.push((format!("/dev/{pname}"), start, size));
        }
    }
    parts.sort_by_key(|&(_, start, _)| start);
    parts
}

/// Returns `Some(true)` if the block device is rotational (mechanical HDD), `Some(false)` for
/// non-rotational SSD/NVMe, or `None` if `/sys/block/<disk>/queue/rotational` is unavailable.
pub fn is_block_device_rotational(device_path: &str) -> Option<bool> {
    let (disk_name, _) = resolve_disk_and_offset(device_path)?;
    read_u64(
        &Path::new("/sys/block")
            .join(disk_name)
            .join("queue/rotational"),
    )
    .map(|v| v != 0)
}

/// Checks `/proc/self/mountinfo` to determine whether `mount_point` is currently mounted read-only.
pub fn mount_is_read_only(mount_point: &str) -> Option<bool> {
    let raw = fs::read_to_string("/proc/self/mountinfo").ok()?;
    mount_is_read_only_in_str(&raw, mount_point)
}

/// Lists all active mounts overlapping byte range `[offset, offset + len)` on `device_path`.
/// Fails closed (returns `Err`) if `/proc/self/mountinfo` cannot be read.
pub fn overlapping_mounts_for_disk_range(
    device_path: &str,
    offset: u64,
    len: u64,
) -> Result<Vec<(String, String, bool)>, String> {
    let raw = fs::read_to_string("/proc/self/mountinfo")
        .map_err(|e| format!("/proc/self/mountinfo okunamadı: {e}"))?;
    let Some((disk_name, base_off)) = resolve_disk_and_offset(device_path) else {
        return Err(format!(
            "{device_path} için çekirdek blok disk eşlemesi doğrulanamadı."
        ));
    };
    let abs_start = base_off.saturating_add(offset);
    let mut part_spans: HashMap<String, (u64, u64)> = HashMap::new();
    let mut part_to_disk: HashMap<String, String> = HashMap::new();
    for (pdev, pstart, psize) in disk_partition_spans(&format!("/dev/{disk_name}")) {
        if let Some(pname) = Path::new(&pdev).file_name().and_then(|s| s.to_str()) {
            part_spans.insert(pname.to_owned(), (pstart, psize));
            part_to_disk.insert(pname.to_owned(), disk_name.clone());
        }
    }
    let mut phys_set = HashSet::new();
    phys_set.insert(disk_name.clone());

    let mut hits = Vec::new();
    for line in raw.lines() {
        let Some((left, right)) = line.split_once(" - ") else {
            continue;
        };
        let lparts: Vec<&str> = left.split(' ').collect();
        let rparts: Vec<&str> = right.split(' ').collect();
        if lparts.len() < 6 || rparts.len() < 3 {
            continue;
        }
        let src = unescape_mount_field(rparts[1]);
        if !src.starts_with("/dev/") {
            continue;
        }
        let canon = fs::canonicalize(&src)
            .ok()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| src.clone());
        let Some(src_name) = Path::new(&canon).file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        let overlaps = if src_name == disk_name {
            true
        } else if let Some(&(pstart, psize)) = part_spans.get(src_name) {
            ranges_overlap(abs_start, len, pstart, psize)
        } else if src_name.starts_with("dm-") || src_name.starts_with("md") {
            let mut visited = HashSet::new();
            resolve_dm_parent_disks(src_name, &phys_set, &part_to_disk, &mut visited)
                .iter()
                .any(|p| p == &disk_name)
        } else {
            false
        };
        if overlaps {
            let mp = unescape_mount_field(lparts[4]);
            let is_ro =
                lparts[5].split(',').any(|o| o == "ro") || rparts[2].split(',').any(|o| o == "ro");
            hits.push((mp, canon, is_ro));
        }
    }
    Ok(hits)
}
