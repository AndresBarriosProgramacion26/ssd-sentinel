//! 4K-aligned `O_DIRECT`/helper raw block reader and adaptive 64 KiB -> 4 KiB chunk prober.

use super::super::ntfs_map::ReadAt;
use super::super::*;
use crate::linux_priv::{self, HelperOp};
use std::alloc::{alloc_zeroed, dealloc, Layout};
use std::fs::{File, OpenOptions};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::io::AsRawFd;

/// Stop probing individual 4K sectors inside a 1 MiB chunk after this many consecutive hard
/// read errors, total hard errors, or seconds spent on one chunk (protects failing HDD heads
/// against both contiguous dead zones and striped/intermittent bad tracks).
const CONSECUTIVE_4K_ERROR_LIMIT: u32 = 8;
const TOTAL_CHUNK_ERROR_LIMIT: u32 = 16;
const MAX_CHUNK_PROBE_SECS: u64 = 20;
const SUB_PROBE_BYTES: u64 = 64 * 1024;

pub(super) struct LinuxAlignedBuf {
    pub(super) ptr: *mut u8,
    layout: Layout,
}

impl LinuxAlignedBuf {
    pub(super) fn alloc(bytes: usize) -> Result<Self, String> {
        let size = bytes.max(4096).div_ceil(4096) * 4096;
        let layout = Layout::from_size_align(size, 4096).map_err(|e| e.to_string())?;
        let ptr = unsafe { alloc_zeroed(layout) };
        if ptr.is_null() {
            return Err("4K hizalı LBA arabelleği ayrılamadı.".into());
        }
        Ok(Self { ptr, layout })
    }

    pub(super) fn as_mut_slice(&mut self) -> &mut [u8] {
        unsafe { std::slice::from_raw_parts_mut(self.ptr, self.layout.size()) }
    }
}

impl Drop for LinuxAlignedBuf {
    fn drop(&mut self) {
        unsafe { dealloc(self.ptr, self.layout) };
    }
}

pub(super) enum RawDevReader {
    Direct(File, LinuxAlignedBuf),
    Helper(String),
}

pub(super) fn to_off64(offset: u64) -> Result<libc::off64_t, String> {
    libc::off64_t::try_from(offset)
        .map_err(|_| format!("Invalid LBA offset {offset}: exceeds off64_t range"))
}

impl RawDevReader {
    pub(super) fn open(device: &str, chunk_size: usize) -> Result<Self, String> {
        if linux_priv::has_direct_device_access(device) {
            let file = OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_DIRECT)
                .open(device)
                .or_else(|_| OpenOptions::new().read(true).open(device))
                .map_err(|e| format!("{device} açılamadı: {e}"))?;
            linux_priv::ensure_fd_is_block_device(&file, device)?;
            let buf = LinuxAlignedBuf::alloc(chunk_size)?;
            Ok(Self::Direct(file, buf))
        } else if linux_priv::is_helper_active() {
            Ok(Self::Helper(device.to_owned()))
        } else {
            Err(format!(
                "{device} ham okuma için Polkit yetkisi veya disk grubu erişimi gereklidir."
            ))
        }
    }

    pub(super) fn device_bytes(&self, device: &str) -> Result<u64, String> {
        match self {
            Self::Direct(..) => linux_priv::query_block_device_size(device),
            Self::Helper(dev) => {
                let res = linux_priv::call(HelperOp::RawDeviceSize {
                    device: dev.clone(),
                })?;
                res["bytes"]
                    .as_u64()
                    .ok_or_else(|| "Disk boyutu okunamadı.".into())
            }
        }
    }

    pub(super) fn read_timed(&mut self, offset: u64, len: usize) -> Result<f64, String> {
        match self {
            Self::Direct(file, buf) => {
                let raw_off = to_off64(offset)?;
                let slice = &mut buf.as_mut_slice()[..len];
                let t0 = Instant::now();
                let n = loop {
                    let rc = unsafe {
                        libc::pread64(
                            file.as_raw_fd(),
                            slice.as_mut_ptr().cast::<libc::c_void>(),
                            len,
                            raw_off,
                        )
                    };
                    if rc < 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR)
                    {
                        continue;
                    }
                    break rc;
                };
                let ms = t0.elapsed().as_secs_f64() * 1000.0;
                if n < 0 {
                    Err(format!(
                        "Ham okuma hatası: {}",
                        std::io::Error::last_os_error()
                    ))
                } else if (n as usize) < len {
                    Err("Eksik LBA sektör okuması.".into())
                } else {
                    Ok(ms)
                }
            }
            Self::Helper(dev) => {
                let res = linux_priv::call(HelperOp::RawDeviceRead {
                    device: dev.clone(),
                    offset,
                    len,
                    direct: true,
                    include_data: false,
                })?;
                let read = res["bytes_read"].as_u64().unwrap_or(0) as usize;
                if read < len {
                    return Err("Eksik LBA sektör okuması.".into());
                }
                Ok(res["latency_ms"].as_f64().unwrap_or(0.0))
            }
        }
    }
}

impl ReadAt for RawDevReader {
    fn read_at(&mut self, offset: u64, out: &mut [u8]) -> Result<usize, String> {
        if out.is_empty() {
            return Ok(0);
        }
        match self {
            Self::Direct(file, buf) => {
                let cap = buf.layout.size();
                let mut done = 0usize;
                while done < out.len() {
                    let want = (out.len() - done).min(cap);
                    let aligned_want = want.div_ceil(4096) * 4096;
                    let req = aligned_want.min(cap);
                    let cur_off = offset
                        .checked_add(done as u64)
                        .ok_or_else(|| "Read offset overflow.".to_string())?;
                    let raw_off = to_off64(cur_off)?;
                    let slice = &mut buf.as_mut_slice()[..req];
                    let rc = unsafe {
                        libc::pread64(
                            file.as_raw_fd(),
                            slice.as_mut_ptr().cast::<libc::c_void>(),
                            req,
                            raw_off,
                        )
                    };
                    if rc < 0 {
                        let err = std::io::Error::last_os_error();
                        if err.raw_os_error() == Some(libc::EINTR) {
                            continue;
                        }
                        return Err(format!("Ham okuma hatası: {err}"));
                    }
                    let got = (rc as usize).min(want);
                    if got == 0 {
                        break;
                    }
                    out[done..done + got].copy_from_slice(&slice[..got]);
                    done += got;
                    if (rc as usize) < req {
                        break;
                    }
                }
                Ok(done)
            }
            Self::Helper(dev) => {
                const MAX_RPC_CHUNK: usize = 1024 * 1024;
                let mut done = 0usize;
                while done < out.len() {
                    let want = (out.len() - done).min(MAX_RPC_CHUNK);
                    let res = linux_priv::call(HelperOp::RawDeviceRead {
                        device: dev.clone(),
                        offset: offset + done as u64,
                        len: want,
                        direct: true,
                        include_data: true,
                    })?;
                    let hex = res["data_hex"]
                        .as_str()
                        .ok_or_else(|| "Yardımcı ham veri döndürmedi.".to_string())?;
                    let bytes = linux_priv::decode_hex(hex)?;
                    let got = bytes.len().min(want);
                    if got == 0 {
                        break;
                    }
                    out[done..done + got].copy_from_slice(&bytes[..got]);
                    done += got;
                    if got < want {
                        break;
                    }
                }
                Ok(done)
            }
        }
    }
}

/// `(byte_offset, byte_len, latency_if_slow, error_if_unreadable)`
pub(super) type ProbeHit = (u64, u64, Option<f64>, Option<String>);
pub(super) type ProbeChunkResult = (Vec<ProbeHit>, u64);

pub(super) fn probe_chunk_4k(
    core: &Core,
    reader: &mut RawDevReader,
    chunk_off: u64,
    chunk_len: u64,
) -> ProbeChunkResult {
    let mut hits = Vec::new();
    let mut probed = 0u64;
    let mut total_errors = 0u32;
    let probe_start = Instant::now();
    let end = chunk_off.saturating_add(chunk_len);
    let mut sub_off = chunk_off;

    // 2-level adaptive subdivision (64 KiB -> 4 KiB) with consecutive, total-error, and
    // wall-clock budgets so striped bad tracks never stall a scan for minutes per MiB.
    while sub_off < end {
        if cancelled(core).is_err() {
            break;
        }
        let sub_len = (end - sub_off).min(SUB_PROBE_BYTES);
        let sub_end = sub_off + sub_len;
        if total_errors >= TOTAL_CHUNK_ERROR_LIMIT
            || probe_start.elapsed() >= Duration::from_secs(MAX_CHUNK_PROBE_SECS)
        {
            let rest = end.saturating_sub(sub_off);
            if rest > 0 {
                hits.push((
                    sub_off,
                    rest,
                    None,
                    Some(format!(
                        "Ardışık okuma hatası; kalan {} KiB okunamaz kabul edildi",
                        rest.div_ceil(1024)
                    )),
                ));
            }
            break;
        }
        // Coarse 64 KiB check skips healthy 16x4K regions in a single read.
        if sub_len > 4096 {
            probed += 1;
            if let Ok(ms) = reader.read_timed(sub_off, sub_len as usize) {
                if ms <= SLOW_LBA_MS {
                    sub_off = sub_end;
                    continue;
                }
            }
        }
        // Subdivide this failing/slow 64 KiB block into exact 4 KiB sectors.
        let mut consecutive_errors = 0u32;
        let mut pos = sub_off;
        while pos < sub_end {
            if cancelled(core).is_err() {
                break;
            }
            let len = (sub_end - pos).min(4096) as usize;
            probed += 1;
            match reader.read_timed(pos, len) {
                Ok(ms) => {
                    consecutive_errors = 0;
                    if ms > SLOW_LBA_MS {
                        hits.push((pos, len as u64, Some(ms), None));
                    }
                }
                Err(e) => {
                    consecutive_errors += 1;
                    total_errors += 1;
                    hits.push((pos, len as u64, None, Some(e)));
                    if consecutive_errors >= CONSECUTIVE_4K_ERROR_LIMIT
                        || total_errors >= TOTAL_CHUNK_ERROR_LIMIT
                        || probe_start.elapsed() >= Duration::from_secs(MAX_CHUNK_PROBE_SECS)
                    {
                        let rest_start = pos.saturating_add(len as u64);
                        let rest_sub = sub_end.saturating_sub(rest_start);
                        if rest_sub > 0 {
                            hits.push((
                                rest_start,
                                rest_sub,
                                None,
                                Some(format!(
                                    "Ardışık okuma hatası; kalan {} KiB okunamaz kabul edildi",
                                    rest_sub.div_ceil(1024)
                                )),
                            ));
                        }
                        break;
                    }
                }
            }
            pos += 4096;
        }
        sub_off = sub_end;
    }
    (hits, probed)
}
