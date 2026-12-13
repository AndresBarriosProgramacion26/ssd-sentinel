//! Direct 4K-aligned block device I/O, HDD raw sector remap, ext badblocks marking, and FITRIM helpers.

use serde_json::{json, Value};
use std::{
    fs::OpenOptions,
    io::Write,
    os::unix::fs::{FileTypeExt, OpenOptionsExt},
    os::unix::io::AsRawFd,
    process::{Command, Stdio},
    time::Instant,
};

use super::validators::{
    encode_hex, find_trusted_binary, is_valid_block_dev_path, validate_local_mount_or_path,
};

#[repr(C)]
struct FitrimRange {
    start: u64,
    len: u64,
    minlen: u64,
}

#[cfg(target_pointer_width = "64")]
const BLKGETSIZE64: libc::c_ulong = 0x8008_1272;
#[cfg(target_pointer_width = "32")]
const BLKGETSIZE64: libc::c_ulong = 0x8004_1272;
// FITRIM = _IOWR('X', 121, struct fstrim_range) = 0xC0185879
const FITRIM_IOCTL: libc::c_ulong = 0xC018_5879;
// BLKFLSBUF = _IO(0x12, 97) = 0x1261
const BLKFLSBUF: libc::c_ulong = 0x0000_1261;

pub(crate) fn ensure_fd_is_block_device(file: &std::fs::File, device: &str) -> Result<(), String> {
    let meta = file
        .metadata()
        .map_err(|e| format!("{device} incelenemedi: {e}"))?;
    if !meta.file_type().is_block_device() {
        return Err(format!("{device} bir blok aygıtı değil."));
    }
    Ok(())
}

pub(super) struct RawAlignedBuf {
    ptr: *mut u8,
    layout: std::alloc::Layout,
}

impl RawAlignedBuf {
    pub(super) fn new_zeroed(aligned_len: usize) -> Result<Self, String> {
        let layout = std::alloc::Layout::from_size_align(aligned_len, 4096)
            .map_err(|e| format!("Bellek hizalaması başarısız: {e}"))?;
        let ptr = unsafe { std::alloc::alloc_zeroed(layout) };
        if ptr.is_null() {
            return Err("4K hizalı okuma arabelleği ayrılamadı.".into());
        }
        Ok(Self { ptr, layout })
    }

    pub(super) fn as_mut_slice(&mut self, len: usize) -> &mut [u8] {
        unsafe { std::slice::from_raw_parts_mut(self.ptr, len) }
    }
}

impl Drop for RawAlignedBuf {
    fn drop(&mut self) {
        unsafe { std::alloc::dealloc(self.ptr, self.layout) };
    }
}

pub fn query_block_device_size(device: &str) -> Result<u64, String> {
    if !is_valid_block_dev_path(device) {
        return Err("Geçersiz blok aygıt yolu.".into());
    }
    let file = OpenOptions::new()
        .read(true)
        .open(device)
        .map_err(|e| format!("{device} açılamadı: {e}"))?;
    ensure_fd_is_block_device(&file, device)?;
    let mut bytes: u64 = 0;
    let rc = unsafe { libc::ioctl(file.as_raw_fd(), BLKGETSIZE64 as _, &mut bytes) };
    if rc != 0 {
        return Err(format!(
            "BLKGETSIZE64 başarısız ({device}): {}",
            std::io::Error::last_os_error()
        ));
    }
    Ok(bytes)
}

pub fn read_raw_device_chunk(
    device: &str,
    offset: u64,
    len: usize,
    direct: bool,
    include_data: bool,
) -> Result<Value, String> {
    if !is_valid_block_dev_path(device) {
        return Err("Geçersiz blok aygıt yolu.".into());
    }
    let raw_offset = libc::off64_t::try_from(offset)
        .map_err(|_| format!("Invalid LBA offset {offset}: exceeds off_t range"))?;
    let clamped_len = len.clamp(512, 8 * 1024 * 1024);
    let aligned_len = clamped_len.div_ceil(4096) * 4096;

    let (mut file, mut used_direct) = if direct {
        match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECT)
            .open(device)
        {
            Ok(f) => (f, true),
            Err(_) => (
                OpenOptions::new()
                    .read(true)
                    .open(device)
                    .map_err(|e| format!("{device} açılamadı: {e}"))?,
                false,
            ),
        }
    } else {
        (
            OpenOptions::new()
                .read(true)
                .open(device)
                .map_err(|e| format!("{device} açılamadı: {e}"))?,
            false,
        )
    };
    ensure_fd_is_block_device(&file, device)?;

    // Allocate 4K-aligned buffer so O_DIRECT works cleanly across all block drivers.
    let mut aligned_buf = RawAlignedBuf::new_zeroed(aligned_len)?;
    let buf = aligned_buf.as_mut_slice(aligned_len);

    let started = Instant::now();
    let mut read_req = if used_direct {
        aligned_len
    } else {
        clamped_len
    };
    let read_bytes = loop {
        let rc = unsafe {
            libc::pread64(
                file.as_raw_fd(),
                buf.as_mut_ptr().cast::<libc::c_void>(),
                read_req,
                raw_offset,
            )
        };
        if rc >= 0 {
            break rc as usize;
        }
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::EINTR) {
            continue;
        }
        if used_direct && err.raw_os_error() == Some(libc::EINVAL) {
            file = OpenOptions::new()
                .read(true)
                .open(device)
                .map_err(|e| format!("{device} açılamadı: {e}"))?;
            ensure_fd_is_block_device(&file, device)?;
            used_direct = false;
            read_req = clamped_len;
            continue;
        }
        return Err(format!("Ham okuma hatası (LBA offset {offset}): {err}"));
    };
    let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;

    let n = read_bytes.min(clamped_len);
    let hex = if include_data {
        Value::String(encode_hex(&buf[..n]))
    } else {
        Value::Null
    };
    Ok(json!({
        "bytes_read": n,
        "latency_ms": elapsed_ms,
        "data_hex": hex
    }))
}

/// Performs a bounded, 4K-aligned `O_DIRECT | O_SYNC` zero-write + read-back verification
/// on an **unmounted rotational HDD** block range to trigger firmware pending-sector remap.
///
/// Safety invariants enforced at the privileged boundary (S6, S9):
/// - Strict block-device path validation + post-open `fstat` `S_IFBLK` + `BLKGETSIZE64` bounds.
/// - Refuses any non-rotational SSD/NVMe (`queue/rotational == 0`).
/// - Refuses if ANY overlapping partition or whole-disk mount exists in `/proc/self/mountinfo`.
/// - Requires 4096-byte aligned `offset` and `len` within `4 KiB..=1 MiB`.
pub fn remap_raw_device_sector(
    device: &str,
    offset: u64,
    len: usize,
    verify_limit_ms: f64,
) -> Result<Value, String> {
    if !is_valid_block_dev_path(device) {
        return Err("Geçersiz blok aygıt yolu.".into());
    }
    if !offset.is_multiple_of(4096) {
        return Err(format!(
            "Ham sektör onarım ofseti 4096 bayt hizalı olmalıdır (ofset {offset})."
        ));
    }
    if !(4096..=1024 * 1024).contains(&len) || !len.is_multiple_of(4096) {
        return Err(format!(
            "Ham sektör onarım uzunluğu 4 KiB–1 MiB arası 4096 katı olmalıdır ({len})."
        ));
    }
    let end = offset
        .checked_add(len as u64)
        .ok_or_else(|| "Target sector range overflow.".to_string())?;
    let raw_offset = libc::off64_t::try_from(offset)
        .map_err(|_| format!("Invalid LBA offset {offset}: exceeds off64_t range"))?;
    let _ = libc::off64_t::try_from(end)
        .map_err(|_| format!("Invalid LBA end offset {end}: exceeds off64_t range"))?;

    if crate::platform_linux::is_block_device_rotational(device) == Some(false) {
        return Err(
            "Ham sektör yeniden yazımı SSD/NVMe aygıtlarda kapalıdır (S6 NAND koruması).".into(),
        );
    }

    let overlapping =
        crate::platform_linux::overlapping_mounts_for_disk_range(device, offset, len as u64)?;
    if !overlapping.is_empty() {
        let mps: Vec<String> = overlapping
            .iter()
            .map(|(mp, src, ro)| format!("{mp} ({src}, {})", if *ro { "ro" } else { "rw" }))
            .collect();
        return Err(format!(
            "Güvenlik engeli: hedef sektör aralığı şu an bağlı bir bölümle çakışıyor ({}). Ham sektör onarımı için önce bölümü ayırın (umount).",
            mps.join(", ")
        ));
    }

    let (mut file, mut used_direct) = match OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_DIRECT | libc::O_SYNC)
        .open(device)
    {
        Ok(f) => (f, true),
        Err(_) => (
            OpenOptions::new()
                .read(true)
                .write(true)
                .custom_flags(libc::O_SYNC)
                .open(device)
                .map_err(|e| format!("{device} yazma için açılamadı: {e}"))?,
            false,
        ),
    };
    ensure_fd_is_block_device(&file, device)?;

    let mut disk_bytes: u64 = 0;
    let sz_rc = unsafe { libc::ioctl(file.as_raw_fd(), BLKGETSIZE64 as _, &mut disk_bytes) };
    if sz_rc != 0 {
        return Err(format!(
            "BLKGETSIZE64 başarısız ({device}): {}",
            std::io::Error::last_os_error()
        ));
    }
    if end > disk_bytes {
        return Err(format!(
            "Hedef sektör aralığı ({offset}..{end}) disk boyutunu ({disk_bytes}) aşıyor."
        ));
    }

    let mut write_buf = RawAlignedBuf::new_zeroed(len)?;
    let mut read_buf = RawAlignedBuf::new_zeroed(len)?;
    let wslice = write_buf.as_mut_slice(len);
    let rslice = read_buf.as_mut_slice(len);

    // Write zeroes in 4K-aligned direct-sync I/O so firmware recomputes ECC or reallocates.
    let t_write = Instant::now();
    let mut written_total = 0usize;
    while written_total < len {
        let rc = unsafe {
            libc::pwrite64(
                file.as_raw_fd(),
                wslice[written_total..].as_ptr().cast::<libc::c_void>(),
                len - written_total,
                raw_offset + written_total as libc::off64_t,
            )
        };
        if rc > 0 {
            written_total += rc as usize;
            continue;
        }
        if rc == 0 {
            return Err("Ham sektör yazımı beklenmeden 0 bayt döndü.".into());
        }
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::EINTR) {
            continue;
        }
        if used_direct && written_total == 0 && err.raw_os_error() == Some(libc::EINVAL) {
            file = OpenOptions::new()
                .read(true)
                .write(true)
                .custom_flags(libc::O_SYNC)
                .open(device)
                .map_err(|e| format!("{device} açılamadı: {e}"))?;
            ensure_fd_is_block_device(&file, device)?;
            used_direct = false;
            continue;
        }
        return Err(format!("Ham sektör yazma hatası (ofset {offset}): {err}"));
    }
    let _ = file.sync_data();
    let write_ms = t_write.elapsed().as_secs_f64() * 1000.0;

    // Flush Linux block buffer cache (best-effort) so read-back genuinely exercises media.
    unsafe {
        let _ = libc::ioctl(file.as_raw_fd(), BLKFLSBUF as _);
    }

    // Read-back verification.
    let t_read = Instant::now();
    let mut read_total = 0usize;
    let mut read_err: Option<String> = None;
    while read_total < len {
        let rc = unsafe {
            libc::pread64(
                file.as_raw_fd(),
                rslice[read_total..].as_mut_ptr().cast::<libc::c_void>(),
                len - read_total,
                raw_offset + read_total as libc::off64_t,
            )
        };
        if rc > 0 {
            read_total += rc as usize;
            continue;
        }
        if rc == 0 {
            read_err = Some("Geri okuma beklenmeden EOF döndü.".into());
            break;
        }
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::EINTR) {
            continue;
        }
        read_err = Some(err.to_string());
        break;
    }
    let read_ms = t_read.elapsed().as_secs_f64() * 1000.0;
    let read_ok = read_err.is_none() && read_total == len;
    let data_match = read_ok && rslice == wslice;
    let limit = if verify_limit_ms.is_finite() && verify_limit_ms > 0.0 {
        verify_limit_ms
    } else {
        80.0
    };
    let verified = data_match && read_ms <= limit;

    Ok(json!({
        "remapped": true,
        "verified": verified,
        "read_ok": read_ok,
        "data_match": data_match,
        "read_error": read_err,
        "write_ms": write_ms,
        "read_ms": read_ms,
        "verify_limit_ms": limit,
        "bytes_written": written_total,
        "direct_io": used_direct,
    }))
}

pub(super) fn mark_ext_bad_blocks(
    device: &str,
    block_size: u32,
    blocks: &[u64],
) -> Result<Value, String> {
    if !is_valid_block_dev_path(device) {
        return Err("Geçersiz blok aygıtı.".into());
    }
    if !matches!(block_size, 1024 | 2048 | 4096) {
        return Err(format!("Desteklenmeyen ext blok boyutu: {block_size}"));
    }
    if blocks.is_empty() || blocks.len() > 65536 {
        return Err("Bozuk blok listesi 1 ile 65536 arasında olmalıdır.".into());
    }
    let file = OpenOptions::new()
        .read(true)
        .open(device)
        .map_err(|e| format!("{device} açılamadı: {e}"))?;
    ensure_fd_is_block_device(&file, device)?;
    drop(file);

    let size = query_block_device_size(device)?;
    let overlapping = crate::platform_linux::overlapping_mounts_for_disk_range(device, 0, size)?;
    if !overlapping.is_empty() {
        return Err(
            "ext2/3/4 bozuk blok kaydı (e2fsck -l) için bölümün ayrılmış (unmounted) olması gerekir."
                .into(),
        );
    }

    let e2fsck = find_trusted_binary(&["e2fsck"])
        .ok_or_else(|| "e2fsck aracı sistemde kurulu değil.".to_string())?;
    let mut sorted = blocks.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    let max_block = size / u64::from(block_size);
    sorted.retain(|&b| b < max_block);
    if sorted.is_empty() {
        return Err("Geçerli bölüm aralığında işaretlenecek blok bulunamadı.".into());
    }

    let mut tmp = tempfile::Builder::new()
        .prefix("ssd-sentinel-badblocks-")
        .suffix(".txt")
        .tempfile()
        .map_err(|e| format!("Geçici badblocks listesi oluşturulamadı: {e}"))?;
    for b in &sorted {
        writeln!(tmp, "{b}").map_err(|e| e.to_string())?;
    }
    tmp.flush().map_err(|e| e.to_string())?;
    let list_path = tmp.path().to_string_lossy().into_owned();

    // `-l` appends bad blocks to the ext bad-block inode without clearing existing entries.
    let out = Command::new(e2fsck)
        .args(["-p", "-l", &list_path, device])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("e2fsck çalıştırılamadı: {e}"))?;
    let code = out.status.code().unwrap_or(-1);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    // e2fsck exit code 0 = clean, 1 = filesystem errors corrected (normal after -l).
    let ok = matches!(code, 0 | 1);
    Ok(json!({
        "ok": ok,
        "exit_code": code,
        "marked_blocks": sorted.len(),
        "output": format!("{stdout}\n{stderr}").trim().chars().take(1800).collect::<String>()
    }))
}

pub fn trim_mount_point_local(mount_point: &str) -> Result<Value, String> {
    let mp = validate_local_mount_or_path(mount_point)?;
    if let Ok(dir) = OpenOptions::new().read(true).open(&mp) {
        let mut range = FitrimRange {
            start: 0,
            len: u64::MAX,
            minlen: 0,
        };
        let rc = unsafe { libc::ioctl(dir.as_raw_fd(), FITRIM_IOCTL as _, &mut range) };
        if rc == 0 {
            return Ok(json!({
                "status": "ok",
                "method": "FITRIM ioctl",
                "trimmed_bytes": range.len,
                "mount_point": mount_point
            }));
        }
    }
    let fstrim = find_trusted_binary(&["fstrim"])
        .ok_or_else(|| "FITRIM izni yok ve fstrim komutu bulunamadı.".to_string())?;
    let out = Command::new(fstrim)
        .arg("-v")
        .arg(mount_point)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("fstrim çalıştırılamadı: {e}"))?;
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
    if !out.status.success() {
        return Err(if stderr.is_empty() { stdout } else { stderr });
    }
    Ok(json!({
        "status": "ok",
        "method": "fstrim",
        "output": stdout,
        "mount_point": mount_point
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_aligned_buf_is_page_aligned_zeroed_and_writable() {
        for len in [4096usize, 8192usize] {
            let mut buf = RawAlignedBuf::new_zeroed(len).unwrap();
            let slice = buf.as_mut_slice(len);
            assert_eq!(slice.len(), len);
            assert_eq!((slice.as_ptr() as usize) % 4096, 0);
            assert!(slice.iter().all(|&b| b == 0));
            slice[0] = 0x5A;
            slice[len - 1] = 0xA5;
            assert_eq!(slice[0], 0x5A);
            assert_eq!(slice[len - 1], 0xA5);
        }
    }

    #[test]
    fn ensure_fd_is_block_device_rejects_regular_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("regular.img");
        std::fs::write(&path, b"not a block device").unwrap();
        let f = OpenOptions::new().read(true).open(&path).unwrap();
        let err = ensure_fd_is_block_device(&f, &path.to_string_lossy()).unwrap_err();
        assert!(err.contains("blok aygıtı değil"), "err: {err}");
    }

    #[test]
    fn raw_io_helpers_reject_invalid_paths_and_bad_block_limits() {
        assert!(query_block_device_size("/dev/mem").is_err());
        assert!(query_block_device_size("/tmp/notdev").is_err());

        assert!(read_raw_device_chunk("/dev/null", 0, 512, false, false).is_err());
        assert!(read_raw_device_chunk("/dev/sda/../mem", 0, 512, false, false).is_err());

        assert!(mark_ext_bad_blocks("/dev/mem", 4096, &[1]).is_err());
        assert!(mark_ext_bad_blocks("/dev/sda1", 8192, &[1]).is_err());
        assert!(mark_ext_bad_blocks("/dev/sda1", 4096, &[]).is_err());
        let too_many = vec![0u64; 65537];
        assert!(mark_ext_bad_blocks("/dev/sda1", 4096, &too_many).is_err());
    }
}
