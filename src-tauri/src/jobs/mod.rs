//! Background job validation, native direct-I/O execution, and maintenance workflows.
//!
//! Organized into focused submodules:
//! - `options`: job option validation, benchmark profiles, auto-budget sizing, and XML parser.
//! - `area`: verified target resolution, owned temporary test workspace, and progress tracking.
//! - `autopilot`: HDD/SSD one-click health & tuning workflows with safety guards.
//! - `native_io` (Windows): Win32 IOCP direct-I/O benchmark engine.

use crate::{
    core::{lock, Core, JobRequest},
    model::Disk,
    platform, process,
};

use chrono::Utc;
use serde_json::{json, Value};
#[cfg(windows)]
use std::sync::atomic::Ordering;
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom, Write},
    path::Path,
    sync::atomic::AtomicBool,
    time::{Duration, Instant},
};

mod area;
mod autopilot;
mod options;
use area::increment;
pub(crate) use area::{add_block, cancelled, phase_bi, skip_sample, OwnedArea, SampleFailure};
pub use area::{candidate_samples, candidate_samples_with_cancel, classify, validate_target};
use autopilot::run_autopilot;
pub use autopilot::{
    autopilot_hdd_defrag_guard, autopilot_hdd_defrag_guard_for_lang, autopilot_ssd_advisories,
    autopilot_ssd_advisories_for_lang,
};
pub use options::{
    auto_budget_mib, benchmark_options, check_engine, command, engine_info, parse_benchmark,
    profiles, recovery_options, surface_options, validate_options, Row, Sample, BLOCKS,
};

#[cfg(windows)]
mod native_io {
    use super::*;
    use std::marker::PhantomPinned;
    use std::pin::Pin;
    use std::ptr::{null, null_mut};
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
                GetQueuedCompletionStatus(
                    iocp.0,
                    &mut bytes_xfer,
                    &mut key,
                    &mut ov_ptr,
                    timeout_ms,
                )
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
}

pub fn run_native_io_step(
    path: &Path,
    file_size: u64,
    row: &Row,
    direction: &str,
    seconds: u64,
    zero_data: bool,
    cancel: &AtomicBool,
) -> Result<Value, String> {
    #[cfg(windows)]
    {
        native_io::run(path, file_size, row, direction, seconds, zero_data, cancel)
    }
    #[cfg(target_os = "linux")]
    {
        crate::io_linux::run(path, file_size, row, direction, seconds, zero_data, cancel)
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = (path, file_size, row, direction, seconds, zero_data, cancel);
        Err("Native Direct-I/O hız testi bu platformda desteklenmiyor.".into())
    }
}

fn defrag(core: &Core, request: &JobRequest, disk: &Disk) -> Result<(), String> {
    let en = core.is_en();
    if disk.kind != "HDD" {
        return Err(core
            .t(
                "SSD'lerde disk birleştirme (Defrag) NAND ömrünü kısaltır ve engellenmiştir; ReTrim kullanın.",
                "Defragmenting SSDs shortens NAND lifetime and is blocked; use ReTrim.",
            )
            .into());
    }
    if !platform::is_admin() {
        return Err(core
            .t(
                "Disk birleştirme / analiz işlemi yönetici erişimi gerektirir.",
                "Defragmentation / analysis requires administrator access.",
            )
            .into());
    }
    #[cfg(target_os = "linux")]
    {
        let mode = request.options["mode"].as_str().unwrap_or("analyze");
        let fs = disk
            .volumes
            .iter()
            .find(|v| v["letter"] == request.letter)
            .and_then(|v| v["filesystem"].as_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        lock(&core.job)["total"] = json!(1);
        phase_bi(
            core,
            &format!("HDD Linux birleştirme ({mode}) · {}", request.letter),
            &format!("HDD Linux optimization ({mode}) · {}", request.letter),
        );
        let out = if mode == "analyze" {
            if fs == "ext4" {
                let exe =
                    crate::linux_priv::find_trusted_binary(&["e4defrag"]).ok_or_else(|| {
                        if en {
                            "e4defrag is not installed (e2fsprogs package).".to_string()
                        } else {
                            "e4defrag kurulu değil (e2fsprogs paketi).".to_string()
                        }
                    })?;
                let res = process::run(
                    &exe,
                    &["-c".into(), request.letter.clone()],
                    Duration::from_secs(600),
                    &core.job_cancel,
                )?;
                json!({ "status": "ok", "code": res.code, "output": res.stdout })
            } else {
                json!({
                    "status": "ok",
                    "code": 0,
                    "output": if en {
                        format!("Analysis ready for {fs}; run defrag if fragmentation is suspected.")
                    } else {
                        format!("{fs} dosya sistemi için analiz tamamlandı; gerekirse defrag çalıştırabilirsiniz.")
                    }
                })
            }
        } else {
            crate::linux_priv::call(crate::linux_priv::HelperOp::FsDefrag {
                path: request.letter.clone(),
                fstype: fs,
            })?
        };
        let mut job = lock(&core.job);
        job["completed"] = json!(1);
        job["progress"] = json!(100);
        job["repair_summary"] = json!({
            "mode": mode,
            "code": out.get("code").cloned().unwrap_or_else(|| json!(0)),
            "output": out["output"].as_str().unwrap_or("").chars().take(12000).collect::<String>()
        });
        Ok(())
    }
    #[cfg(windows)]
    {
        let mode = request.options["mode"].as_str().unwrap_or("analyze");
        let (flag, title_tr, title_en) = match mode {
            "defrag" => (
                "/O",
                "HDD akıllı birleştirme · defrag /O",
                "HDD smart optimization · defrag /O",
            ),
            "consolidate" => (
                "/X",
                "HDD boş alan birleştirme · defrag /X",
                "HDD free-space consolidation · defrag /X",
            ),
            _ => (
                "/A",
                "HDD parçalanma analizi · defrag /A",
                "HDD fragmentation analysis · defrag /A",
            ),
        };
        lock(&core.job)["total"] = json!(1);
        phase_bi(core, title_tr, title_en);
        let output = process::run(
            &platform::system_executable("defrag.exe"),
            &[format!("{}:", request.letter), flag.into(), "/V".into()],
            Duration::from_secs(1800),
            &core.job_cancel,
        )?;
        let mut job = lock(&core.job);
        job["completed"] = json!(1);
        job["progress"] = json!(100);
        job["repair_summary"] = json!({
            "mode": mode,
            "code": output.code,
            "output": output.stdout.chars().take(12000).collect::<String>()
        });
        if output.code != 0 {
            return Err(if en {
                format!("defrag.exe returned error code: {}", output.code)
            } else {
                format!("defrag.exe hata kodu döndürdü: {}", output.code)
            });
        }
        Ok(())
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = en;
        Err("Bu platformda desteklenmiyor.".into())
    }
}

pub fn run(core: &Core, request: &JobRequest, disk: &Disk) {
    let mut area = None;
    let result = (|| {
        cancelled(core)?;
        let mode = request.options["mode"].as_str().unwrap_or("");
        let is_linux_raw_surface = cfg!(target_os = "linux")
            && request.kind == "surface"
            && matches!(
                mode,
                "physical_scan" | "magnetic_refresh" | "bad_zone_isolate"
            )
            && request.letter == disk.device
            && request.letter.starts_with("/dev/");
        let needed = if is_linux_raw_surface {
            0
        } else if request.kind == "benchmark"
            || (request.kind == "surface"
                && matches!(
                    mode,
                    "data_refresh" | "magnetic_refresh" | "bad_zone_isolate"
                ))
        {
            request.options["size_mib"].as_u64().unwrap_or(0) * 1024 * 1024
        } else {
            0
        };
        let root = validate_target(
            core,
            disk,
            &request.letter,
            needed,
            request.kind == "surface",
            cfg!(windows)
                && (request.kind == "smart_tier"
                    || (request.kind == "surface"
                        && matches!(
                            mode,
                            "targeted_repair" | "magnetic_refresh" | "bad_zone_isolate"
                        ))),
        )?;
        match request.kind.as_str() {
            "benchmark" => benchmark(core, request, disk, &root, &mut area),
            "defrag" => defrag(core, request, disk),
            "smart_tier" => crate::tiering::run_smart_tier_job(core, request, disk, &root),
            "autopilot" => run_autopilot(core, request, disk, &root),
            "recovery" => crate::recovery::run(core, request, disk, &root),
            _ => surface(core, request, disk, &root, &mut area),
        }
    })();
    let cleanup = area.map(OwnedArea::cleanup).transpose();
    let status = match &result {
        Ok(()) => "completed",
        Err(e) if e == process::CANCELLED => "cancelled",
        _ => "failed",
    };
    let saved = {
        let mut job = lock(&core.job);
        job["status"] = json!(if cleanup.is_err() { "failed" } else { status });
        let en = core.is_en();
        job["phase"] = json!(match (job["status"].as_str(), en) {
            (Some("completed"), false) => "Tamamlandı",
            (Some("completed"), true) => "Completed",
            (Some("cancelled"), false) => "İptal edildi",
            (Some("cancelled"), true) => "Cancelled",
            (_, false) => "Tamamlanamadı",
            (_, true) => "Failed",
        });
        job["finished_at"] = json!(Utc::now().to_rfc3339());
        if let Err(error) = result {
            job["error"] = json!(error);
        }
        if let Err(error) = cleanup {
            job["cleanup_error"] = json!(error);
        }
        job.clone()
    };
    if let Err(error) = lock(&core.store).save_job(&request.kind, &saved) {
        lock(&core.job)["error"] = json!(if core.is_en() {
            format!("Result could not be saved: {error}")
        } else {
            format!("Sonuç kaydedilemedi: {error}")
        });
    }
}

fn benchmark(
    core: &Core,
    request: &JobRequest,
    disk: &Disk,
    root: &Path,
    area: &mut Option<OwnedArea>,
) -> Result<(), String> {
    let options = &request.options;
    let owned = area.insert(OwnedArea::create(root)?);
    let mut file = owned.open()?;
    let mut buffer = vec![0u8; 1024 * 1024];
    if options["data"] != "zero" {
        getrandom::fill(&mut buffer).map_err(|e| e.to_string())?;
    }
    phase_bi(
        core,
        "Geçici test dosyası hazırlanıyor · bu aşama yazma yapar",
        "Preparing temporary test file · this stage writes data",
    );
    for _ in 0..options["size_mib"].as_u64().unwrap_or(0) {
        cancelled(core)?;
        owned.check()?;
        file.write_all(&buffer).map_err(|e| e.to_string())?;
        increment(&mut lock(&core.job), "prepared_bytes", buffer.len() as u64);
    }
    file.sync_all().map_err(|e| e.to_string())?;
    drop(file);
    let profiles = profiles();
    let profile_key = options["profile"].as_str().unwrap_or("");
    let profile_rows = profiles
        .get(profile_key)
        .ok_or_else(|| "Invalid benchmark profile.".to_owned())?;
    let rows: Vec<_> = profile_rows
        .iter()
        .filter(|r| options["row"] == "all" || options["row"] == r.id)
        .collect();
    let directions = if options["mode"] == "both" {
        vec!["read", "write"]
    } else {
        vec![options["mode"].as_str().unwrap_or("read")]
    };
    let repeats = options["repeats"].as_u64().unwrap_or(1);
    let total = (rows.len() as u64)
        .saturating_mul(directions.len() as u64)
        .saturating_mul(repeats.saturating_add(1))
        .max(1);
    lock(&core.job)["total"] = json!(total);
    for direction in directions {
        for row in &rows {
            let mut samples = Vec::new();
            for repeat in 0..=repeats {
                cancelled(core)?;
                validate_target(core, disk, &request.letter, 1, false, false)?;
                owned.check()?;
                let pass = if repeat == 0 {
                    None
                } else {
                    Some(format!("{repeat}/{repeats}"))
                };
                phase_bi(
                    core,
                    &format!(
                        "{} · {direction} · {}",
                        row.name,
                        pass.as_deref().unwrap_or("ısınma")
                    ),
                    &format!(
                        "{} · {direction} · {}",
                        row.name,
                        pass.as_deref().unwrap_or("warm-up")
                    ),
                );
                check_engine()?;
                let file_size = options["size_mib"].as_u64().unwrap_or(256) * 1024 * 1024;
                let measured = run_native_io_step(
                    &owned.path,
                    file_size,
                    row,
                    direction,
                    options["seconds"].as_u64().unwrap_or(5),
                    options["data"] == "zero",
                    &core.job_cancel,
                )?;
                cancelled(core)?;
                let mut job = lock(&core.job);
                increment(
                    &mut job,
                    "read_bytes",
                    measured["read_bytes"]
                        .as_str()
                        .and_then(|s| s.parse().ok())
                        .ok_or("Ölçülen byte sayısı sınırı aşıyor.")?,
                );
                increment(
                    &mut job,
                    "write_bytes",
                    measured["write_bytes"]
                        .as_str()
                        .and_then(|s| s.parse().ok())
                        .ok_or("Ölçülen byte sayısı sınırı aşıyor.")?,
                );
                increment(&mut job, "completed", 1);
                job["progress"] =
                    json!(
                        (job["completed"].as_u64().unwrap_or(0).saturating_mul(100) / total)
                            .min(100)
                    );
                if repeat > 0 {
                    samples.push(measured);
                    if let Some(best) = samples
                        .iter()
                        .max_by(|a, b| {
                            a["mb_s"]
                                .as_f64()
                                .unwrap_or(0.0)
                                .total_cmp(&b["mb_s"].as_f64().unwrap_or(0.0))
                        })
                        .cloned()
                    {
                        if !job["results"].is_array() {
                            job["results"] = json!([]);
                        }
                        if let Some(results) = job["results"].as_array_mut() {
                            results.retain(|r| {
                                !(r["row"]["id"] == row.id && r["direction"] == direction)
                            });
                            results.push(json!({
                                "row": row,
                                "direction": direction,
                                "samples": samples,
                                "best": best
                            }));
                        }
                    }
                }
            }
            for _ in 0..options["interval"].as_u64().unwrap_or(0) * 10 {
                cancelled(core)?;
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }
    Ok(())
}

fn throughput_mb_s(bytes: u64, elapsed_ms: f64) -> f64 {
    let safe_ms = if elapsed_ms.is_finite() && elapsed_ms > 0.0 {
        elapsed_ms.max(0.001)
    } else {
        0.001
    };
    bytes as f64 / safe_ms / 1000.0
}

fn surface(
    core: &Core,
    request: &JobRequest,
    disk: &Disk,
    root: &Path,
    area: &mut Option<OwnedArea>,
) -> Result<(), String> {
    let mode = request.options["mode"].as_str().unwrap_or("read_scan");
    if matches!(
        mode,
        "physical_scan" | "magnetic_refresh" | "bad_zone_isolate"
    ) {
        return crate::surface_heal::run(core, request, disk, root, area);
    }
    let budget = request.options["size_mib"].as_u64().unwrap_or(64) * 1024 * 1024;
    let findings: Vec<_> = disk
        .smart
        .iter()
        .filter(|r| {
            matches!(r.id.as_str(), "5" | "196" | "197" | "198" | "media_errors")
                && crate::store::decimal_greater(&r.raw, "0")
        })
        .collect();
    lock(&core.job)["repair_summary"] = json!({"smart_findings":findings,"filesystem_check":null,"scope":core.t("Dosya tabanlı örnekleme; fiziksel LBA / tüm yüzey kapsamı yok. İşletim sistemi önbelleği gecikmeyi etkiler.","File-based sampling; no physical LBA / full-surface coverage. The operating system cache affects latency.")});
    if mode == "targeted_repair" {
        if !platform::is_admin() {
            return Err("Çevrimiçi dosya sistemi kontrolü yönetici erişimi gerektirir.".into());
        }
        #[cfg(target_os = "linux")]
        {
            let vol = disk
                .volumes
                .iter()
                .find(|v| v["letter"] == request.letter)
                .ok_or("Hedef Linux bölümü bulunamadı.")?;
            let dev = vol["device"].as_str().unwrap_or("");
            let fs = vol["filesystem"].as_str().unwrap_or("");
            phase_bi(
                core,
                "Linux salt-okunur dosya sistemi denetimi",
                "Linux read-only file system check",
            );
            let res = crate::linux_priv::call(crate::linux_priv::HelperOp::FsCheckReadOnly {
                device: dev.into(),
                fstype: fs.into(),
            })?;
            let ok = res["status"] == "ok";
            let code = res["exit_code"].as_u64().unwrap_or(0);
            lock(&core.job)["repair_summary"]["filesystem_check"] = json!({
                "ok": ok,
                "code": code,
                "output": res["output"].as_str().unwrap_or("")
            });
            if !ok {
                return Err(format!(
                    "Dosya sistemi kontrolü uyarı/hata döndürdü (kod {code}). Günlüğü inceleyin."
                ));
            }
        }
        #[cfg(windows)]
        {
            if !disk
                .volumes
                .iter()
                .any(|v| v["letter"] == request.letter && v["filesystem"] == "NTFS")
            {
                return Err("chkdsk /scan yalnız NTFS bölümlerinde sunulur.".into());
            }
            phase_bi(
                core,
                "Windows çevrimiçi NTFS kontrolü · chkdsk /scan",
                "Windows online NTFS check · chkdsk /scan",
            );
            let result = process::run(
                &platform::system_executable("chkdsk.exe"),
                &[format!("{}:", request.letter), "/scan".into()],
                Duration::from_secs(600),
                &core.job_cancel,
            )?;
            lock(&core.job)["repair_summary"]["filesystem_check"] = json!({"ok":result.code==0,"code":result.code,"output":result.stdout.chars().take(8000).collect::<String>()});
            if result.code != 0 {
                return Err(format!(
                    "Dosya sistemi kontrolü uyarı/hata kodu döndürdü: {}. Günlüğü inceleyin.",
                    result.code
                ));
            }
        }
    }
    if mode == "data_refresh" {
        let owned = area.insert(OwnedArea::create(root)?);
        let mut file = owned.open()?;
        let bytes = budget / BLOCKS as u64;
        let mut buffer = vec![0u8; bytes as usize];
        let mut read = vec![0u8; bytes as usize];
        for i in 0..BLOCKS {
            cancelled(core)?;
            owned.check()?;
            if i % 20 == 0 {
                validate_target(core, disk, &request.letter, 1, true, false)?;
            }
            getrandom::fill(&mut buffer).map_err(|e| e.to_string())?;
            phase_bi(
                core,
                &format!("Geçici dosya doğrulaması · {}/{BLOCKS}", i + 1),
                &format!("Temporary file verification · {}/{BLOCKS}", i + 1),
            );
            let start = Instant::now();
            file.seek(SeekFrom::Start(i as u64 * bytes))
                .map_err(|e| e.to_string())?;
            file.write_all(&buffer).map_err(|e| e.to_string())?;
            file.sync_all().map_err(|e| e.to_string())?;
            file.seek(SeekFrom::Start(i as u64 * bytes))
                .map_err(|e| e.to_string())?;
            file.read_exact(&mut read).map_err(|e| e.to_string())?;
            if read != buffer {
                return Err("Yazılan ve geri okunan blok eşleşmedi.".into());
            }
            let elapsed = start.elapsed().as_secs_f64() * 1000.0;
            add_block(
                core,
                json!({"index":i,"status":classify(elapsed),"latency_ms":elapsed,"mb_s":throughput_mb_s(bytes, elapsed),"offset_bytes":i as u64*bytes,"bytes":bytes,"file":core.t("Geçici doğrulama dosyası","Temporary verification file"),"error":null}),
                bytes,
                bytes,
            );
        }
        return Ok(());
    }
    phase_bi(
        core,
        "Erişilebilir dosyalar örnekleniyor · fiziksel sektör taraması değil",
        "Sampling accessible files · not a physical sector scan",
    );
    let samples = candidate_samples_with_cancel(root, budget, &core.job_cancel)?;
    if samples.is_empty() {
        return Err("Okunabilir dosya örneği bulunamadı. Hiçbir blok ölçülmedi.".into());
    }
    lock(&core.job)["total"] = json!(samples.len());
    let canonical_root = root.canonicalize().map_err(|e| e.to_string())?;
    for (index, sample) in samples.iter().enumerate() {
        cancelled(core)?;
        let rel = sample
            .path
            .strip_prefix(root)
            .unwrap_or(&sample.path)
            .to_string_lossy()
            .into_owned();
        let start = Instant::now();
        let result = (|| -> Result<(), SampleFailure> {
            if platform::reparse(&sample.path) {
                return Err(SampleFailure::Skipped(
                    "Dosya reparse point oldu; okunmadı.".into(),
                ));
            }
            let canonical = sample.path.canonicalize()?;
            if !canonical.starts_with(&canonical_root) {
                return Err(SampleFailure::Skipped(
                    "Dosya bölüm dışına yönlendi.".into(),
                ));
            }
            let identity = same_file::Handle::from_path(&sample.path)?;
            let mut file = File::open(&sample.path)?;
            platform::file_within(&file, root).map_err(SampleFailure::Skipped)?;
            if same_file::Handle::from_file(file.try_clone()?)? != identity {
                return Err(SampleFailure::Skipped("Dosya kimliği değişti.".into()));
            }
            let mut buffer = vec![0u8; sample.bytes];
            file.seek(SeekFrom::Start(sample.offset))?;
            file.read_exact(&mut buffer)?;
            Ok(())
        })();
        let ms = start.elapsed().as_secs_f64() * 1000.0;
        phase_bi(
            core,
            &format!("Dosya örneği {}/{} · {rel}", index + 1, samples.len()),
            &format!("File sample {}/{} · {rel}", index + 1, samples.len()),
        );
        if let Err(SampleFailure::Skipped(reason)) = &result {
            // Not a media fault: leave the zone unmeasured instead of painting it red.
            skip_sample(core, &rel, index, reason);
        } else if let Err(SampleFailure::Media(error)) = result {
            {
                let mut job = lock(&core.job);
                if !job["damaged_files"].is_array() {
                    job["damaged_files"] = json!([]);
                }
                if let Some(damaged) = job["damaged_files"].as_array_mut() {
                    damaged.push(json!({"path":rel,"block":index,"error":error}));
                }
            }
            add_block(
                core,
                json!({"index":index,"status":"bad","latency_ms":null,"mb_s":null,"offset_bytes":sample.offset,"bytes":0,"file":rel,"error":error}),
                0,
                0,
            );
        } else {
            add_block(
                core,
                json!({"index":index,"status":classify(ms),"latency_ms":ms,"mb_s":throughput_mb_s(sample.bytes as u64, ms),"offset_bytes":sample.offset,"bytes":sample.bytes,"file":rel,"error":null}),
                sample.bytes as u64,
                0,
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[cfg(windows)]
    fn running_job_pins_file_and_directory_against_path_replacement() {
        let root = tempfile::tempdir().unwrap();
        let mut area = OwnedArea::create(root.path()).unwrap();
        let file = area.open().unwrap();
        drop(file);
        let rename = std::fs::rename(&area.path, area.path.with_extension("stolen"));
        assert!(
            rename.is_err(),
            "An active benchmark file must not be replaceable"
        );
        assert!(std::fs::rename(&area.directory, root.path().join("stolen-dir")).is_err());
        area.cleanup().unwrap();
    }
    #[test]
    fn cleanup_refuses_replaced_file_and_preserves_foreign_content() {
        let root = tempfile::tempdir().unwrap();
        let mut area = OwnedArea::create(root.path()).unwrap();
        let mut file = area.open().unwrap();
        file.write_all(b"owned").unwrap();
        drop(file);
        // Model a replacement at the handover to delete-capable handles.
        area.file_pin.take();
        std::fs::rename(&area.path, area.path.with_extension("old")).unwrap();
        std::fs::write(&area.path, b"foreign").unwrap();
        let path = area.path.clone();
        assert!(area.cleanup().is_err());
        assert_eq!(std::fs::read(path).unwrap(), b"foreign");
    }
    #[test]
    #[cfg(windows)]
    fn native_direct_io_reads_writes_and_cancels_cleanly_on_temp_file() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("io-test.bin");
        let size_bytes = 4 * 1024 * 1024u64;
        {
            let mut f = File::create(&path).unwrap();
            let chunk = vec![0x5Au8; 1024 * 1024];
            for _ in 0..4 {
                f.write_all(&chunk).unwrap();
            }
            f.sync_all().unwrap();
        }
        let row = Row {
            id: "RND4KiB-Q4T1".into(),
            name: "RND4KiB Q4T1".into(),
            block_kib: 4,
            queue: 4,
            threads: 1,
            random: true,
        };
        let cancel = AtomicBool::new(false);
        let read_res =
            run_native_io_step(&path, size_bytes, &row, "read", 1, false, &cancel).unwrap();
        assert!(read_res["mb_s"].as_f64().unwrap() > 0.0);
        assert!(read_res["iops"].as_f64().unwrap() > 0.0);
        assert!(read_res["latency_us"].as_f64().unwrap() >= 0.0);
        assert_eq!(read_res["write_bytes"], "0");

        let mix_res = run_native_io_step(&path, size_bytes, &row, "mix", 1, true, &cancel).unwrap();
        assert!(
            mix_res["read_bytes"]
                .as_str()
                .unwrap()
                .parse::<u128>()
                .unwrap()
                > 0
        );
        assert!(
            mix_res["write_bytes"]
                .as_str()
                .unwrap()
                .parse::<u128>()
                .unwrap()
                > 0
        );

        let cancel_flag = std::sync::Arc::new(AtomicBool::new(false));
        let trigger = cancel_flag.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(120));
            trigger.store(true, Ordering::SeqCst);
        });
        let aborted = run_native_io_step(&path, size_bytes, &row, "read", 10, false, &cancel_flag);
        assert_eq!(aborted.unwrap_err(), process::CANCELLED);
        // Verify all handles were drained and closed so file can be deleted cleanly.
        std::fs::remove_file(&path).unwrap();
    }

    fn test_disk(
        kind: &str,
        status: &str,
        smart_rows: &[(&str, &str)],
        op_pct: Option<f64>,
    ) -> Disk {
        Disk {
            id: "test-disk-id".into(),
            stable_identity: true,
            device: "/dev/sda".into(),
            device_type: "ata".into(),
            model: "Test Disk".into(),
            serial: Some("SER123".into()),
            firmware: None,
            kind: kind.into(),
            protocol: Some(if kind == "NVMe SSD" { "NVMe" } else { "ATA" }.into()),
            metrics: json!({}),
            health: crate::model::Health {
                percent: Some(90),
                status: status.into(),
                method: None,
                explanation: String::new(),
            },
            smart: smart_rows
                .iter()
                .map(|(id, raw)| crate::model::SmartRow {
                    id: (*id).into(),
                    name: (*id).into(),
                    original: (*id).into(),
                    raw: (*raw).into(),
                    value: None,
                    worst: None,
                    threshold: None,
                    description: String::new(),
                    level: "ok".into(),
                })
                .collect(),
            alerts: Vec::new(),
            capabilities: json!({}),
            interface: None,
            logical_block_size: Some(512),
            physical_block_size: Some(4096),
            rotation_rate: (kind == "HDD").then_some(7200),
            nvme_eui64: Vec::new(),
            nvme_nguid: Vec::new(),
            wwn: None,
            source_time: None,
            os_disk_number: Some(0),
            os_serial: Some("SER123".into()),
            os_model: Some("Test Disk".into()),
            volumes: Vec::new(),
            bus_link: Value::Null,
            optimization: json!({ "over_provisioning_percent": op_pct }),
            read_incomplete: false,
            read_warning: None,
        }
    }

    #[test]
    fn surface_validate_options_accepts_optional_resume_boolean_only() {
        assert!(validate_options(
            "surface",
            &json!({"mode":"physical_scan","size_mib":"auto"})
        )
        .is_ok());
        assert!(validate_options(
            "surface",
            &json!({"mode":"physical_scan","size_mib":"auto","resume":true})
        )
        .is_ok());
        assert!(validate_options(
            "surface",
            &json!({"mode":"physical_scan","size_mib":256,"resume":false})
        )
        .is_ok());
        assert!(validate_options(
            "surface",
            &json!({"mode":"physical_scan","size_mib":"auto","resume":"yes"})
        )
        .is_err());
        assert!(validate_options(
            "surface",
            &json!({"mode":"physical_scan","size_mib":"auto","resume":1})
        )
        .is_err());
        assert!(validate_options(
            "surface",
            &json!({"mode":"physical_scan","size_mib":"auto","resume":null})
        )
        .is_err());
        assert!(validate_options(
            "surface",
            &json!({"mode":"physical_scan","size_mib":"auto","extra":true})
        )
        .is_err());
        assert!(validate_options(
            "surface",
            &json!({"mode":"physical_scan","size_mib":"auto","start_lba":1000,"end_lba":5000})
        )
        .is_ok());
        assert!(validate_options(
            "surface",
            &json!({"mode":"physical_scan","size_mib":"auto","start_lba":5000,"end_lba":1000})
        )
        .is_err());
        assert!(validate_options(
            "surface",
            &json!({"mode":"magnetic_refresh","size_mib":"auto","allow_raw_remap":true})
        )
        .is_ok());
        assert!(validate_options(
            "surface",
            &json!({"mode":"magnetic_refresh","size_mib":"auto","allow_raw_remap":"yes"})
        )
        .is_err());
        assert!(validate_options("defrag", &json!({"mode":"analyze","resume":true})).is_err());
    }

    #[test]
    fn autopilot_hdd_defrag_guard_skips_unhealthy_and_allows_healthy_drives() {
        let healthy = test_disk(
            "HDD",
            "ok",
            &[("5", "49"), ("197", "0"), ("198", "0")],
            None,
        );
        assert!(autopilot_hdd_defrag_guard(&healthy).is_none());

        let crit = test_disk(
            "HDD",
            "critical",
            &[("5", "0"), ("197", "0"), ("198", "0")],
            None,
        );
        let msg = autopilot_hdd_defrag_guard(&crit).unwrap();
        assert!(msg.contains("defrag /O"));
        assert!(msg.contains("Tam Yüzey Taraması"));

        let pending = test_disk(
            "HDD",
            "warning",
            &[("5", "0"), ("197", "1"), ("198", "0")],
            None,
        );
        assert!(autopilot_hdd_defrag_guard(&pending)
            .unwrap()
            .contains("#197"));

        let uncorr = test_disk(
            "HDD",
            "warning",
            &[("5", "0"), ("197", "0"), ("198", "2")],
            None,
        );
        assert!(autopilot_hdd_defrag_guard(&uncorr)
            .unwrap()
            .contains("#198"));

        let reallocated = test_disk(
            "HDD",
            "warning",
            &[("5", "50"), ("197", "0"), ("198", "0")],
            None,
        );
        assert!(autopilot_hdd_defrag_guard(&reallocated)
            .unwrap()
            .contains("#5"));
    }

    #[test]
    fn autopilot_ssd_advisories_warn_for_large_hiberfil_and_low_over_provisioning() {
        let gib = 1024 * 1024 * 1024u64;
        let ssd_low_op = test_disk("NVMe SSD", "ok", &[], Some(2.4));
        let win_big_hiber = json!({
            "system_tuning": { "hiberfil_bytes": 6 * gib }
        });
        let notes = autopilot_ssd_advisories(&ssd_low_op, &win_big_hiber);
        assert_eq!(notes.len(), 2);
        assert!(notes[0].contains("hiberfil.sys"));
        assert!(notes[1].contains("Over-Provisioning"));

        let ssd_good = test_disk("NVMe SSD", "ok", &[], Some(7.5));
        let win_small_hiber = json!({
            "system_tuning": { "hiberfil_bytes": 4 * gib }
        });
        assert!(autopilot_ssd_advisories(&ssd_good, &win_small_hiber).is_empty());
        assert!(autopilot_ssd_advisories(&ssd_good, &json!({})).is_empty());
    }

    #[test]
    fn autopilot_advisories_and_guard_render_clean_english() {
        let has_tr = |s: &str| s.chars().any(|c| "çğıöşüÇĞİÖŞÜ".contains(c));
        let crit = test_disk(
            "HDD",
            "critical",
            &[("5", "0"), ("197", "3"), ("198", "2")],
            None,
        );
        let guard = autopilot_hdd_defrag_guard_for_lang(&crit, true).unwrap();
        assert!(!has_tr(&guard), "Turkish leaked into EN guard: {guard}");
        assert!(guard.contains("defrag /O"));
        let guard_tr = autopilot_hdd_defrag_guard_for_lang(&crit, false).unwrap();
        assert!(has_tr(&guard_tr));

        let gib = 1024 * 1024 * 1024u64;
        let ssd = test_disk("NVMe SSD", "ok", &[], Some(2.4));
        let win =
            json!({ "system_tuning": { "hiberfil_bytes": 6 * gib, "sysmain_running": true } });
        let notes = autopilot_ssd_advisories_for_lang(&ssd, &win, true);
        assert!(!notes.is_empty());
        for note in &notes {
            assert!(!has_tr(note), "Turkish leaked into EN advisory: {note}");
        }
        assert!(notes.iter().any(|n| n.contains("hiberfil.sys")));
    }

    #[test]
    fn smart_tier_validate_options_accepts_only_known_modes() {
        assert!(validate_options("smart_tier", &json!({"mode": "ssd_extent_optimize"})).is_ok());
        assert!(validate_options("smart_tier", &json!({"mode": "hdd_outer_optimize"})).is_ok());
        assert!(validate_options("smart_tier", &json!({"mode": "full_defrag"})).is_err());
        assert!(validate_options("smart_tier", &json!({})).is_err());
        assert!(validate_options(
            "smart_tier",
            &json!({"mode": "ssd_extent_optimize", "extra": 1})
        )
        .is_err());
        // Existing defrag validation remains intact.
        assert!(validate_options("defrag", &json!({"mode": "analyze"})).is_ok());
        assert!(validate_options("defrag", &json!({"mode": "defrag"})).is_ok());
        assert!(validate_options("defrag", &json!({"mode": "consolidate"})).is_ok());
    }

    #[test]
    fn validate_options_covers_benchmark_recovery_autopilot_and_builders() {
        assert!(validate_options("surface", &json!("not-an-object")).is_err());
        assert!(validate_options("unknown_kind", &json!({})).is_err());

        assert!(validate_options("autopilot", &json!({"profile": "auto"})).is_ok());
        assert!(validate_options("autopilot", &json!({"profile": "aggressive"})).is_err());

        assert!(
            validate_options("recovery", &json!({"mode": "quick", "size_mib": "auto"})).is_ok()
        );
        assert!(validate_options("recovery", &json!({"mode": "dev", "size_mib": 1024})).is_ok());
        assert!(
            validate_options("recovery", &json!({"mode": "invalid", "size_mib": 1024})).is_err()
        );

        let surf = surface_options("read_scan", Some(true));
        assert!(validate_options("surface", &surf).is_ok());
        assert!(validate_options("surface", &surface_options("data_refresh", None)).is_ok());

        let mut bench = benchmark_options("nvme", "read", 256, 1);
        assert!(validate_options("benchmark", &bench).is_ok());
        bench["row"] = json!("NON_EXISTENT_ROW");
        assert!(validate_options("benchmark", &bench).is_err());
    }

    #[test]
    fn throughput_mb_s_avoids_infinity_on_zero_or_non_finite_elapsed() {
        let zero = throughput_mb_s(1_048_576, 0.0);
        assert!(zero.is_finite() && zero > 0.0);
        assert!(!throughput_mb_s(1_048_576, f64::NAN).is_nan());
        assert_eq!(throughput_mb_s(1_000_000, 10.0), 100.0);
    }
}
