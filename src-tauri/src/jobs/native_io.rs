//! Windows IOCP asynchronous direct-I/O (`FILE_FLAG_NO_BUFFERING | FILE_FLAG_OVERLAPPED`) benchmark engine.

use super::*;
use std::marker::PhantomPinned;
use std::pin::Pin;
use std::ptr::{null, null_mut};
use std::sync::atomic::Ordering;
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_IO_PENDING, GENERIC_READ, GENERIC_WRITE, HANDLE,
    INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, ReadFile, WriteFile, FILE_FLAG_NO_BUFFERING, FILE_FLAG_OVERLAPPED,
    FILE_FLAG_WRITE_THROUGH, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows_sys::Win32::System::Memory::{
    VirtualAlloc, VirtualFree, MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE,
};
use windows_sys::Win32::System::IO::{
    CancelIoEx, CreateIoCompletionPort, GetQueuedCompletionStatus, OVERLAPPED,
};

struct OwnedHandle(HANDLE);
impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

struct PageAlignedBuf {
    ptr: *mut u8,
    len: usize,
}
impl PageAlignedBuf {
    fn alloc(len: usize, zero: bool) -> Result<Self, String> {
        let ptr = unsafe { VirtualAlloc(null(), len, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) }
            as *mut u8;
        if ptr.is_null() {
            return Err("Doğrudan I/O tamponu ayrılamadı.".into());
        }
        if !zero {
            let slice = unsafe { std::slice::from_raw_parts_mut(ptr, len) };
            getrandom::fill(slice).map_err(|e| {
                unsafe {
                    VirtualFree(ptr.cast(), 0, MEM_RELEASE);
                }
                e.to_string()
            })?;
        }
        Ok(Self { ptr, len })
    }
}
impl Drop for PageAlignedBuf {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            unsafe {
                VirtualFree(self.ptr.cast(), 0, MEM_RELEASE);
            }
        }
    }
}

#[repr(C)]
struct IoSlot {
    overlapped: OVERLAPPED,
    buf: PageAlignedBuf,
    started: Instant,
    is_write: bool,
    active: bool,
    _pin: PhantomPinned,
}

fn xorshift64(state: &mut u64) -> u64 {
    let mut x = *state;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *state = x;
    x
}

#[derive(Default)]
struct WorkerStats {
    read_bytes: u128,
    write_bytes: u128,
    reads: u128,
    writes: u128,
    latency_ns_sum: u128,
}

#[allow(clippy::too_many_arguments)]
fn submit_slot(
    handle: HANDLE,
    mut slot: Pin<&mut IoSlot>,
    total_blocks: u64,
    random: bool,
    direction: &str,
    rng: &mut u64,
    seq: &mut u64,
) -> Result<(), String> {
    let slot_ref = unsafe { slot.as_mut().get_unchecked_mut() };
    slot_ref.overlapped = unsafe { std::mem::zeroed() };
    let block_idx = if random {
        xorshift64(rng) % total_blocks
    } else {
        let cur = *seq % total_blocks;
        *seq = seq.wrapping_add(1);
        cur
    };
    let offset = block_idx * slot_ref.buf.len as u64;
    slot_ref.overlapped.Anonymous.Anonymous.Offset = offset as u32;
    slot_ref.overlapped.Anonymous.Anonymous.OffsetHigh = (offset >> 32) as u32;
    let is_write = match direction {
        "write" => true,
        "mix" => (xorshift64(rng) % 10) < 3,
        _ => false,
    };
    slot_ref.is_write = is_write;
    slot_ref.started = Instant::now();
    let ov_ptr = &raw mut slot_ref.overlapped;
    let len = slot_ref.buf.len as u32;
    let ok = unsafe {
        if is_write {
            WriteFile(handle, slot_ref.buf.ptr, len, null_mut(), ov_ptr)
        } else {
            ReadFile(handle, slot_ref.buf.ptr, len, null_mut(), ov_ptr)
        }
    };
    if ok != 0 || unsafe { GetLastError() } == ERROR_IO_PENDING {
        slot_ref.active = true;
        Ok(())
    } else {
        Err(std::io::Error::last_os_error().to_string())
    }
}

#[allow(clippy::too_many_arguments)]
fn run_worker(
    worker_id: usize,
    path_w: &[u16],
    file_size: u64,
    block_bytes: usize,
    queue: usize,
    random: bool,
    direction: &str,
    deadline: Instant,
    zero_data: bool,
    cancel: &AtomicBool,
) -> Result<WorkerStats, String> {
    let access = GENERIC_READ
        | if direction == "read" {
            0
        } else {
            GENERIC_WRITE
        };
    let raw_handle = unsafe {
        CreateFileW(
            path_w.as_ptr(),
            access,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            null(),
            OPEN_EXISTING,
            FILE_FLAG_NO_BUFFERING | FILE_FLAG_WRITE_THROUGH | FILE_FLAG_OVERLAPPED,
            null_mut(),
        )
    };
    if raw_handle == INVALID_HANDLE_VALUE || raw_handle.is_null() {
        return Err(format!(
            "Doğrudan I/O hedefi açılamadı: {}",
            std::io::Error::last_os_error()
        ));
    }
    let handle = OwnedHandle(raw_handle);
    let raw_iocp = unsafe { CreateIoCompletionPort(handle.0, null_mut(), 0, 1) };
    if raw_iocp.is_null() {
        return Err(format!(
            "IOCP oluşturulamadı: {}",
            std::io::Error::last_os_error()
        ));
    }
    let iocp = OwnedHandle(raw_iocp);

    let mut slots = Vec::with_capacity(queue);
    for _ in 0..queue {
        let buf = PageAlignedBuf::alloc(block_bytes, zero_data)?;
        slots.push(Box::pin(IoSlot {
            overlapped: unsafe { std::mem::zeroed() },
            buf,
            started: Instant::now(),
            is_write: false,
            active: false,
            _pin: PhantomPinned,
        }));
    }

    let total_blocks = (file_size / block_bytes as u64).max(1);
    let mut rng = 0x9E37_79B9_7F4A_7C15u64 ^ ((worker_id as u64 + 1) * 0xBF58_476D_1CE4_E5B9);
    let mut seq = (worker_id as u64 * (total_blocks / 16).max(1)) % total_blocks;
    let mut in_flight = 0usize;
    let mut stopping = false;
    let mut cancelled_io = false;
    let mut aborted_by_cancel = false;
    let mut worker_err: Option<String> = None;
    let mut stats = WorkerStats::default();

    for slot in &mut slots {
        if cancel.load(Ordering::SeqCst) {
            aborted_by_cancel = true;
            stopping = true;
            break;
        }
        if Instant::now() >= deadline {
            stopping = true;
            break;
        }
        match submit_slot(
            handle.0,
            slot.as_mut(),
            total_blocks,
            random,
            direction,
            &mut rng,
            &mut seq,
        ) {
            Ok(()) => in_flight += 1,
            Err(e) => {
                worker_err = Some(e);
                stopping = true;
                break;
            }
        }
    }

    if stopping && in_flight > 0 && (aborted_by_cancel || worker_err.is_some()) {
        unsafe {
            CancelIoEx(handle.0, null());
        }
        cancelled_io = true;
    }

    while in_flight > 0 {
        if !stopping && (cancel.load(Ordering::SeqCst) || Instant::now() >= deadline) {
            stopping = true;
            if cancel.load(Ordering::SeqCst) {
                aborted_by_cancel = true;
                if !cancelled_io {
                    unsafe {
                        CancelIoEx(handle.0, null());
                    }
                    cancelled_io = true;
                }
            }
        }

        let mut bytes_xfer = 0u32;
        let mut key = 0usize;
        let mut ov_ptr: *mut OVERLAPPED = null_mut();
        let timeout_ms = if stopping { 500 } else { 50 };
        let gqcs_ok = unsafe {
            GetQueuedCompletionStatus(iocp.0, &mut bytes_xfer, &mut key, &mut ov_ptr, timeout_ms)
        };
        if !ov_ptr.is_null() {
            if let Some(idx) = slots
                .iter()
                .position(|s| (&raw const s.overlapped) == ov_ptr.cast_const())
            {
                let slot_mut = unsafe { slots[idx].as_mut().get_unchecked_mut() };
                slot_mut.active = false;
                in_flight -= 1;
                if gqcs_ok != 0 {
                    if !aborted_by_cancel && worker_err.is_none() {
                        let ns = slot_mut.started.elapsed().as_nanos();
                        if slot_mut.is_write {
                            stats.writes += 1;
                            stats.write_bytes += u128::from(bytes_xfer);
                        } else {
                            stats.reads += 1;
                            stats.read_bytes += u128::from(bytes_xfer);
                        }
                        stats.latency_ns_sum += ns;
                    }
                } else if !aborted_by_cancel && !cancelled_io && worker_err.is_none() {
                    worker_err = Some(std::io::Error::last_os_error().to_string());
                    stopping = true;
                    unsafe {
                        CancelIoEx(handle.0, null());
                    }
                    cancelled_io = true;
                }

                if !stopping && !cancel.load(Ordering::SeqCst) && Instant::now() < deadline {
                    if let Err(e) = submit_slot(
                        handle.0,
                        slots[idx].as_mut(),
                        total_blocks,
                        random,
                        direction,
                        &mut rng,
                        &mut seq,
                    ) {
                        worker_err = Some(e);
                        stopping = true;
                        if !cancelled_io {
                            unsafe {
                                CancelIoEx(handle.0, null());
                            }
                            cancelled_io = true;
                        }
                    } else {
                        in_flight += 1;
                    }
                }
            }
        } else if cancel.load(Ordering::SeqCst) {
            aborted_by_cancel = true;
            stopping = true;
            if !cancelled_io {
                unsafe {
                    CancelIoEx(handle.0, null());
                }
                cancelled_io = true;
            }
        } else if Instant::now() >= deadline {
            stopping = true;
            if Instant::now() >= deadline + Duration::from_secs(2) && !cancelled_io {
                unsafe {
                    CancelIoEx(handle.0, null());
                }
                cancelled_io = true;
            }
        }
    }

    // Handles drop strictly before slots so no IRP references freed memory.
    drop(iocp);
    drop(handle);
    drop(slots);

    if aborted_by_cancel || cancel.load(Ordering::SeqCst) {
        return Err(process::CANCELLED.into());
    }
    if let Some(err) = worker_err {
        return Err(err);
    }
    Ok(stats)
}

pub fn run(
    path: &Path,
    file_size: u64,
    row: &Row,
    direction: &str,
    seconds: u64,
    zero_data: bool,
    cancel: &AtomicBool,
) -> Result<Value, String> {
    if !matches!(direction, "read" | "write" | "mix") {
        return Err("Geçersiz benchmark yönü.".into());
    }
    let block_bytes = (row.block_kib as usize).saturating_mul(1024).max(4096);
    let workers = (row.threads as usize).clamp(1, 16);
    let queue = (row.queue as usize).clamp(1, 128);
    let path_w: Vec<u16> = path
        .to_string_lossy()
        .encode_utf16()
        .chain(Some(0))
        .collect();
    let started = Instant::now();
    let deadline = started + Duration::from_secs(seconds.max(1));

    let all_stats = std::thread::scope(|scope| -> Result<Vec<WorkerStats>, String> {
        let mut handles = Vec::with_capacity(workers);
        for id in 0..workers {
            let pw = &path_w;
            handles.push(scope.spawn(move || {
                run_worker(
                    id,
                    pw,
                    file_size,
                    block_bytes,
                    queue,
                    row.random,
                    direction,
                    deadline,
                    zero_data,
                    cancel,
                )
            }));
        }
        let mut results = Vec::with_capacity(workers);
        for h in handles {
            results.push(h.join().map_err(|_| "I/O işçisi beklenmeden sonlandı.")??);
        }
        Ok(results)
    })?;

    let elapsed = started.elapsed().as_secs_f64().max(0.001);
    let mut total_read = 0u128;
    let mut total_write = 0u128;
    let mut total_ops = 0u128;
    let mut total_lat_ns = 0u128;
    for s in all_stats {
        total_read += s.read_bytes;
        total_write += s.write_bytes;
        total_ops += s.reads + s.writes;
        total_lat_ns += s.latency_ns_sum;
    }
    let latency_us = if total_ops > 0 {
        Some((total_lat_ns as f64 / total_ops as f64) / 1000.0)
    } else {
        None
    };
    let mb_s = (total_read + total_write) as f64 / elapsed / 1_000_000.0;
    let iops = total_ops as f64 / elapsed;
    Ok(json!({
        "mb_s": mb_s,
        "iops": iops,
        "latency_us": latency_us,
        "seconds": elapsed,
        "read_bytes": total_read.to_string(),
        "write_bytes": total_write.to_string()
    }))
}
