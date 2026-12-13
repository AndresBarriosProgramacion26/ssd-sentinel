//! Native Linux read-only NVMe (`NVME_IOCTL_ADMIN_CMD`) & ATA (`SG_IO`) SMART telemetry.
//!
//! Safety guarantees:
//! - Strictly read-only (`OpenOptions::read(true)` / `O_RDONLY`, Read Data / Get Log Page / Identify only).
//! - Rejects non-`/dev/` paths, traversal, special device nodes (`/dev/mem`, `/dev/kmem`,
//!   `/dev/port`, `/dev/tty*`, `/dev/null`, ...), char devices (`/dev/nvme0`), and partitions
//!   before issuing any system call, and enforces post-open `fstat` `S_IFBLK` on the opened fd.
//! - Retains automatic fallback to `smartctl` (and `usb_bridge`) for USB bridges, RAID HBAs,
//!   unprivileged sessions (`EACCES`/`EPERM`), unsupported ioctls (`ENOTTY`/`EINVAL`), or
//!   malformed/checksum-invalid SMART payloads.

mod ata;
mod nvme;
mod types;

pub use ata::{
    ata_attribute_name, build_ata_smart_snapshot, parse_ata_identify,
    parse_ata_return_status_sense, parse_ata_smart_data, validate_ata_block_device_path,
    verify_ata_smart_checksum,
};
pub use nvme::{
    build_nvme_smart_snapshot_from_log, kelvin_u16_to_celsius, nvme_controller_stem,
    parse_nvme_smart_log, validate_nvme_block_device_path,
};
use serde_json::{json, Value};
pub use types::*;

/// Classifies a Linux whole-disk block device allowed for native read-only SMART ioctls.
pub fn validate_smart_block_device_path(dev: &str) -> Option<SmartBlockKind> {
    if validate_nvme_block_device_path(dev) {
        Some(SmartBlockKind::Nvme)
    } else if validate_ata_block_device_path(dev) {
        Some(SmartBlockKind::Ata)
    } else {
        None
    }
}

pub fn probe_native_smart_with_opener(
    device: &str,
    explicit_kind: Option<&str>,
    meta: &LinuxDiskMeta,
    include_nvme_logs: bool,
    opener: &dyn NativeIoctlOpener,
) -> NativeSmartProbe {
    if meta.bus_type == Some(7) || meta.bus_type == Some(8) {
        return NativeSmartProbe::Fallback(NativeFailure::new(
            NativeFallbackReason::BridgeRequiresSmartctl,
            "USB/RAID bridge requires smartctl.",
        ));
    }
    if let Some(k) = explicit_kind {
        let lower = k.trim().to_ascii_lowercase();
        if !matches!(lower.as_str(), "auto" | "nvme" | "sat" | "ata" | "scsi") {
            return NativeSmartProbe::Fallback(NativeFailure::new(
                NativeFallbackReason::BridgeRequiresSmartctl,
                format!("Explicit bridge/RAID device type '{k}' uses smartctl."),
            ));
        }
    }

    let Some(block_kind) = validate_smart_block_device_path(device) else {
        return NativeSmartProbe::Fallback(NativeFailure::new(
            NativeFallbackReason::InvalidDevice,
            format!("Device '{device}' is not a direct /dev/nvme*n* or /dev/sd* whole-disk node."),
        ));
    };

    let mut session = match opener.open_session(device, block_kind) {
        Ok(sess) => sess,
        Err(fail) => return NativeSmartProbe::Fallback(fail),
    };

    let now = chrono::Utc::now().timestamp();
    match block_kind {
        SmartBlockKind::Nvme => {
            let nsid = session.read_nvme_namespace_id();
            let mut smart_log = Err(NativeFailure::new(
                NativeFallbackReason::UnsupportedIoctl,
                "NVMe Log Page 0x02 not queried.",
            ));
            for try_nsid in [0xFFFF_FFFFu32, nsid, 0u32] {
                let res = session.read_nvme_log_page(0x02, try_nsid, 512);
                let retry_on_invalid = matches!(
                    &res,
                    Err(NativeFailure {
                        reason: NativeFallbackReason::UnsupportedIoctl,
                        ..
                    })
                );
                smart_log = res;
                if smart_log.is_ok() || !retry_on_invalid {
                    break;
                }
            }
            let log_buf = match smart_log {
                Ok(buf) => buf,
                Err(fail) => return NativeSmartProbe::Fallback(fail),
            };
            let parsed_log = match parse_nvme_smart_log(&log_buf) {
                Ok(parsed) => parsed,
                Err(detail) => {
                    return NativeSmartProbe::Fallback(NativeFailure::new(
                        NativeFallbackReason::InvalidPayload,
                        detail,
                    ));
                }
            };

            let ctrl = session.read_nvme_identify_ctrl().ok();
            let ns = session.read_nvme_identify_ns(nsid);
            let mut snap = if let Some(ctrl_buf) = ctrl.as_deref() {
                crate::platform::build_nvme_smart_snapshot(
                    device,
                    ctrl_buf,
                    ns.as_deref(),
                    &log_buf,
                    meta.disk_bytes,
                    now,
                )
                .unwrap_or_else(|| {
                    build_nvme_smart_snapshot_from_log(device, &parsed_log, meta, now)
                })
            } else {
                build_nvme_smart_snapshot_from_log(device, &parsed_log, meta, now)
            };

            snap["smartctl"]["native_fallback"] = json!(false);
            snap["smartctl"]["native_ioctl"] = json!(true);
            snap["smartctl"]["provider"] = json!("linux_nvme_ioctl");
            if snap["serial_number"]
                .as_str()
                .is_none_or(|s| s.trim().is_empty())
            {
                if let Some(sn) = meta
                    .serial
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    snap["serial_number"] = json!(sn);
                }
            }

            if include_nvme_logs {
                let error_log = session.read_nvme_log_page(0x01, 0xFFFF_FFFF, 1024).ok();
                let self_test_log = session.read_nvme_log_page(0x06, 0xFFFF_FFFF, 564).ok();
                if let Some(logs_val) = crate::platform::build_nvme_logs_snapshot(
                    error_log.as_deref(),
                    self_test_log.as_deref(),
                ) {
                    if let Some(el) = logs_val.get("nvme_error_information_log") {
                        snap["nvme_error_information_log"] = el.clone();
                    }
                    if let Some(st) = logs_val.get("nvme_self_test_log") {
                        snap["nvme_self_test_log"] = st.clone();
                    }
                }
            }

            NativeSmartProbe::Snapshot(snap)
        }
        SmartBlockKind::Ata => {
            let data_buf = match session.read_ata_smart_data() {
                Ok(buf) => buf,
                Err(fail) => return NativeSmartProbe::Fallback(fail),
            };
            let thresholds_buf = match session.read_ata_smart_thresholds() {
                Ok(th) => th,
                Err(NativeFailure {
                    reason: NativeFallbackReason::PermissionDenied,
                    detail,
                }) => {
                    return NativeSmartProbe::Fallback(NativeFailure::new(
                        NativeFallbackReason::PermissionDenied,
                        detail,
                    ));
                }
                Err(_) => None,
            };
            let parsed_data = match parse_ata_smart_data(&data_buf, thresholds_buf.as_deref()) {
                Ok(parsed) => parsed,
                Err(detail) => {
                    return NativeSmartProbe::Fallback(NativeFailure::new(
                        NativeFallbackReason::InvalidPayload,
                        detail,
                    ));
                }
            };
            let identify = session
                .read_ata_identify()
                .and_then(|raw| parse_ata_identify(&raw));
            let return_status_passed = session.read_ata_smart_return_status();
            let snap = build_ata_smart_snapshot(
                device,
                &parsed_data,
                identify.as_ref(),
                return_status_passed,
                meta,
                now,
            );
            NativeSmartProbe::Snapshot(snap)
        }
    }
}

/// Attempts native ioctl telemetry first and cleanly invokes `fallback_smartctl` whenever the
/// native path declines (invalid/non-block path, `EPERM`/`EACCES`, `ENOTTY`, USB/RAID bridge, or
/// invalid checksum).
pub fn probe_or_fallback_smart<F>(
    device: &str,
    explicit_kind: Option<&str>,
    meta: &LinuxDiskMeta,
    opener: &dyn NativeIoctlOpener,
    fallback_smartctl: F,
) -> Result<Value, String>
where
    F: FnOnce(&NativeFailure) -> Result<Value, String>,
{
    match probe_native_smart_with_opener(device, explicit_kind, meta, false, opener) {
        NativeSmartProbe::Snapshot(snap) => Ok(snap),
        NativeSmartProbe::Fallback(reason) => fallback_smartctl(&reason),
    }
}

#[cfg(target_os = "linux")]
mod linux_impl;

#[cfg(target_os = "linux")]
pub use linux_impl::{
    query_native_nvme_logs, query_native_nvme_logs_direct, query_native_smart,
    query_native_smart_direct, LinuxKernelIoctlOpener,
};

#[cfg(not(target_os = "linux"))]
pub fn query_native_smart_direct(
    _device: &str,
    _explicit_kind: Option<&str>,
    _meta: &LinuxDiskMeta,
    _include_nvme_logs: bool,
) -> NativeSmartProbe {
    NativeSmartProbe::Fallback(NativeFailure::new(
        NativeFallbackReason::UnsupportedIoctl,
        "Native Linux SMART ioctls are only supported on Linux.",
    ))
}

#[cfg(not(target_os = "linux"))]
pub fn query_native_smart(
    _device: &str,
    _explicit_kind: Option<&str>,
    _meta: &LinuxDiskMeta,
    _include_nvme_logs: bool,
) -> NativeSmartProbe {
    NativeSmartProbe::Fallback(NativeFailure::new(
        NativeFallbackReason::UnsupportedIoctl,
        "Native Linux SMART ioctls are only supported on Linux.",
    ))
}

#[cfg(not(target_os = "linux"))]
pub fn query_native_nvme_logs(_device: &str) -> Result<Value, String> {
    Err("Native Linux NVMe logs ioctl is only supported on Linux.".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model;
    use std::cell::RefCell;

    fn make_ata_512_sector(revision: u16, entries: &[(u8, u16, u8, u8, u64)]) -> [u8; 512] {
        let mut buf = [0u8; 512];
        buf[0..2].copy_from_slice(&revision.to_le_bytes());
        for (idx, &(id, flags, val, worst, raw48)) in entries.iter().enumerate() {
            let off = 2 + idx * 12;
            buf[off] = id;
            buf[off + 1..off + 3].copy_from_slice(&flags.to_le_bytes());
            buf[off + 3] = val;
            buf[off + 4] = worst;
            let raw_le = raw48.to_le_bytes();
            buf[off + 5..off + 11].copy_from_slice(&raw_le[..6]);
        }
        let sum = buf[..511].iter().fold(0u8, |acc, &b| acc.wrapping_add(b));
        buf[511] = 0u8.wrapping_sub(sum);
        buf
    }

    fn make_ata_thresholds_512(entries: &[(u8, u8)]) -> [u8; 512] {
        let mut buf = [0u8; 512];
        buf[0] = 1;
        for (idx, &(id, thresh)) in entries.iter().enumerate() {
            let off = 2 + idx * 12;
            buf[off] = id;
            buf[off + 1] = thresh;
        }
        let sum = buf[..511].iter().fold(0u8, |acc, &b| acc.wrapping_add(b));
        buf[511] = 0u8.wrapping_sub(sum);
        buf
    }

    fn encode_ata_swapped_field(dst: &mut [u8], text: &str) {
        dst.fill(b' ');
        let bytes = text.as_bytes();
        for (i, chunk) in dst.as_chunks_mut::<2>().0.iter_mut().enumerate() {
            let c0 = *bytes.get(i * 2).unwrap_or(&b' ');
            let c1 = *bytes.get(i * 2 + 1).unwrap_or(&b' ');
            chunk[0] = c1;
            chunk[1] = c0;
        }
    }

    fn make_ata_identify_512(
        model: &str,
        serial: &str,
        fw: &str,
        rotation_word: u16,
        sectors_48: u64,
    ) -> [u8; 512] {
        let mut buf = [0u8; 512];
        encode_ata_swapped_field(&mut buf[20..40], serial);
        encode_ata_swapped_field(&mut buf[46..54], fw);
        encode_ata_swapped_field(&mut buf[54..94], model);
        buf[164..166].copy_from_slice(&1u16.to_le_bytes()); // w82: SMART supported
        buf[166..168].copy_from_slice(&(1u16 << 10).to_le_bytes()); // w83: LBA48 supported
        buf[170..172].copy_from_slice(&1u16.to_le_bytes()); // w85: SMART enabled
        buf[200..208].copy_from_slice(&sectors_48.to_le_bytes()); // w100..103: max LBA48
        buf[338..340].copy_from_slice(&1u16.to_le_bytes()); // w169: TRIM supported
        buf[434..436].copy_from_slice(&rotation_word.to_le_bytes());
        buf
    }

    fn make_nvme_smart_512(
        critical: u8,
        temp_k: u16,
        spare: u8,
        spare_thresh: u8,
        used: u8,
        sensors_k: [u16; 8],
    ) -> [u8; 512] {
        let mut buf = [0u8; 512];
        buf[0] = critical;
        buf[1..3].copy_from_slice(&temp_k.to_le_bytes());
        buf[3] = spare;
        buf[4] = spare_thresh;
        buf[5] = used;
        let units_r: u128 = 1_234_567;
        let units_w: u128 = 98_765_432;
        let h_reads: u128 = 44_000_111;
        let h_writes: u128 = 88_222_333;
        let busy: u128 = 4_200;
        let cycles: u128 = 185;
        let poh: u128 = 1_540;
        let unsafe_sd: u128 = 12;
        let media_err: u128 = 2;
        let err_entries: u128 = 5;
        buf[32..48].copy_from_slice(&units_r.to_le_bytes());
        buf[48..64].copy_from_slice(&units_w.to_le_bytes());
        buf[64..80].copy_from_slice(&h_reads.to_le_bytes());
        buf[80..96].copy_from_slice(&h_writes.to_le_bytes());
        buf[96..112].copy_from_slice(&busy.to_le_bytes());
        buf[112..128].copy_from_slice(&cycles.to_le_bytes());
        buf[128..144].copy_from_slice(&poh.to_le_bytes());
        buf[144..160].copy_from_slice(&unsafe_sd.to_le_bytes());
        buf[160..176].copy_from_slice(&media_err.to_le_bytes());
        buf[176..192].copy_from_slice(&err_entries.to_le_bytes());
        buf[192..196].copy_from_slice(&17u32.to_le_bytes()); // warning_temp_time
        buf[196..200].copy_from_slice(&3u32.to_le_bytes()); // critical_temp_time
        for (i, &sk) in sensors_k.iter().enumerate() {
            buf[200 + i * 2..202 + i * 2].copy_from_slice(&sk.to_le_bytes());
        }
        buf
    }

    #[test]
    fn nvme_smart_log_parser_extracts_all_fields_sensors_and_multi_tb_counters() {
        let huge_units_w: u128 = 4_000_000_000; // > 2 PB written (> 32-bit byte count)
        let mut buf = make_nvme_smart_512(
            0x0B, // spare + temp + read_only
            316,  // 43 °C
            88,
            10,
            14,
            [314, 320, 0, 298, 0, 0, 0, 0],
        );
        buf[48..64].copy_from_slice(&huge_units_w.to_le_bytes());

        let parsed = parse_nvme_smart_log(&buf).expect("valid 512B NVMe SMART log");
        let flags = parsed.critical_warning_flags();
        assert_eq!(parsed.critical_warning, 0x0B);
        assert!(flags.available_spare_below_threshold);
        assert!(flags.temperature_exceeded);
        assert!(!flags.reliability_degraded);
        assert!(flags.read_only_mode);
        assert!(!flags.volatile_memory_backup_failed);
        assert_eq!(parsed.composite_temp_c, Some(43));
        assert_eq!(parsed.available_spare, 88);
        assert_eq!(parsed.available_spare_threshold, 10);
        assert_eq!(parsed.percentage_used, 14);
        assert_eq!(parsed.data_units_read, 1_234_567);
        assert_eq!(parsed.data_units_read_bytes(), Some(1_234_567 * 512_000));
        assert_eq!(parsed.data_units_written, huge_units_w);
        assert_eq!(
            parsed.data_units_written_bytes(),
            huge_units_w.checked_mul(512_000)
        );
        assert_eq!(parsed.host_reads, 44_000_111);
        assert_eq!(parsed.host_writes, 88_222_333);
        assert_eq!(parsed.controller_busy_time, 4_200);
        assert_eq!(parsed.power_cycles, 185);
        assert_eq!(parsed.power_on_hours, 1_540);
        assert_eq!(parsed.unsafe_shutdowns, 12);
        assert_eq!(parsed.media_errors, 2);
        assert_eq!(parsed.num_err_log_entries, 5);
        assert_eq!(parsed.warning_temp_time, 17);
        assert_eq!(parsed.critical_temp_time, 3);
        assert_eq!(
            parsed.temp_sensors_1_to_4_c(),
            [Some(41), Some(47), None, Some(25)]
        );
        assert_eq!(parsed.active_temp_sensors_c(), vec![41, 47, 25]);
    }

    #[test]
    fn nvme_smart_log_kelvin_bounds_and_normalise_health_scoring() {
        assert_eq!(kelvin_u16_to_celsius(0), None);
        assert_eq!(kelvin_u16_to_celsius(199), None);
        assert_eq!(kelvin_u16_to_celsius(273), Some(0));
        assert_eq!(kelvin_u16_to_celsius(312), Some(39));
        assert_eq!(kelvin_u16_to_celsius(500), Some(227));
        assert_eq!(kelvin_u16_to_celsius(501), None);

        assert!(parse_nvme_smart_log(&[0u8; 511]).is_err());
        assert!(parse_nvme_smart_log(&[0u8; 512]).is_err());

        let mut healthy_buf = make_nvme_smart_512(0, 311, 100, 10, 7, [311, 0, 0, 0, 0, 0, 0, 0]);
        // Zero media errors / error entries for clean "ok" status
        healthy_buf[160..176].copy_from_slice(&0u128.to_le_bytes());
        healthy_buf[176..192].copy_from_slice(&0u128.to_le_bytes());
        let parsed = parse_nvme_smart_log(&healthy_buf).unwrap();
        let meta = LinuxDiskMeta {
            device_path: "/dev/nvme0n1".into(),
            model: Some("Samsung SSD 990 PRO 2TB".into()),
            serial: Some("S69ENX0T123456".into()),
            firmware: Some("4B2QJXD7".into()),
            disk_bytes: Some(2_000_398_934_016),
            rotational: Some(0),
            bus_type: Some(17),
        };
        let snap =
            build_nvme_smart_snapshot_from_log("/dev/nvme0n1", &parsed, &meta, 1_700_000_000);
        let disk = model::normalise_with_mode(&snap, false);
        assert_eq!(disk.kind, "NVMe SSD");
        assert!(!disk.read_incomplete);
        assert_eq!(disk.health.percent, Some(93));
        assert_eq!(disk.health.status, "ok");
        assert_eq!(disk.metrics["temperature_c"], 38);
        assert_eq!(disk.metrics["power_on_hours"], 1_540);
    }

    #[test]
    fn ata_smart_checksum_parser_and_identify_decode_cleanly() {
        let mut data = make_ata_512_sector(
            16,
            &[
                (5, 0x0033, 100, 100, 0),
                (9, 0x0032, 99, 99, 1_250),
                (12, 0x0032, 99, 99, 88),
                (177, 0x0013, 94, 94, 6),
                (187, 0x0032, 100, 100, 0),
                (194, 0x0022, 63, 55, 0x002D_0015_0025), // 37 C low byte + min/max
                (197, 0x0012, 100, 100, 0),
                (198, 0x0010, 100, 100, 0),
                (241, 0x0032, 99, 99, 2_000_000),
                (242, 0x0032, 99, 99, 1_000_000),
            ],
        );
        let thresholds = make_ata_thresholds_512(&[(5, 10), (177, 10), (194, 0)]);

        assert!(verify_ata_smart_checksum(&data));
        assert!(verify_ata_smart_checksum(&thresholds));

        let parsed = parse_ata_smart_data(&data, Some(&thresholds)).expect("valid ATA SMART");
        assert_eq!(parsed.revision, 16);
        assert_eq!(parsed.attributes.len(), 10);
        assert_eq!(parsed.attributes[3].id, 177);
        assert_eq!(parsed.attributes[3].thresh, 10);
        assert_eq!(parsed.attributes[3].when_failed, "");

        let id_raw = make_ata_identify_512(
            "Samsung SSD 870 EVO 1TB",
            "S625NJ0R00001",
            "SVT02B6Q",
            1, // SSD
            1_953_525_168,
        );
        let identify = parse_ata_identify(&id_raw).expect("valid IDENTIFY");
        assert_eq!(identify.model.as_deref(), Some("Samsung SSD 870 EVO 1TB"));
        assert_eq!(identify.serial.as_deref(), Some("S625NJ0R00001"));
        assert_eq!(identify.rotation_rate, Some(0));
        assert!(identify.trim_supported);

        let snap = build_ata_smart_snapshot(
            "/dev/sda",
            &parsed,
            Some(&identify),
            Some(true),
            &LinuxDiskMeta::default(),
            1_700_000_000,
        );
        let disk = model::normalise_with_mode(&snap, false);
        assert_eq!(disk.kind, "SATA SSD");
        assert_eq!(disk.health.percent, Some(94));
        assert_eq!(disk.health.status, "ok");
        assert_eq!(disk.metrics["temperature_c"], 37);
        assert_eq!(disk.metrics["power_on_hours"], 1_250);
        assert_eq!(
            disk.metrics["written_bytes"],
            (2_000_000u64 * 512).to_string()
        );

        // Single-bit checksum corruption must reject the sector cleanly
        data[10] ^= 0x01;
        assert!(!verify_ata_smart_checksum(&data));
        assert!(parse_ata_smart_data(&data, Some(&thresholds)).is_err());

        // Corrupted threshold checksum also rejects cleanly
        let mut bad_th = thresholds;
        bad_th[5] ^= 0x80;
        let good_data = make_ata_512_sector(16, &[(5, 0x0033, 100, 100, 0)]);
        assert!(parse_ata_smart_data(&good_data, Some(&bad_th)).is_err());
    }

    #[test]
    fn ata_return_status_sense_parser_decodes_good_and_exceeded_descriptors() {
        let mut good_sense = [0u8; 24];
        good_sense[0] = 0x72;
        good_sense[7] = 14;
        good_sense[8] = 0x09;
        good_sense[9] = 0x0C;
        good_sense[17] = 0x4F;
        good_sense[19] = 0xC2;
        assert_eq!(parse_ata_return_status_sense(&good_sense), Some(true));

        let mut fail_sense = good_sense;
        fail_sense[17] = 0xF4;
        fail_sense[19] = 0x2C;
        assert_eq!(parse_ata_return_status_sense(&fail_sense), Some(false));

        assert_eq!(parse_ata_return_status_sense(&[0x70, 0, 0]), None);
    }

    struct MockSession {
        fail_nvme: Option<NativeFailure>,
        fail_ata: Option<NativeFailure>,
        nvme_log: Option<Vec<u8>>,
        ata_data: Option<Vec<u8>>,
        ata_th: Option<Vec<u8>>,
        ata_id: Option<Vec<u8>>,
    }

    impl NativeSmartSession for MockSession {
        fn read_nvme_identify_ctrl(&mut self) -> Result<Vec<u8>, NativeFailure> {
            Err(NativeFailure::new(
                NativeFallbackReason::UnsupportedIoctl,
                "omit ctrl",
            ))
        }
        fn read_nvme_namespace_id(&mut self) -> u32 {
            1
        }
        fn read_nvme_identify_ns(&mut self, _nsid: u32) -> Option<Vec<u8>> {
            None
        }
        fn read_nvme_log_page(
            &mut self,
            _log_id: u8,
            _nsid: u32,
            _len: usize,
        ) -> Result<Vec<u8>, NativeFailure> {
            if let Some(err) = &self.fail_nvme {
                return Err(err.clone());
            }
            self.nvme_log.clone().ok_or_else(|| {
                NativeFailure::new(NativeFallbackReason::UnsupportedIoctl, "no mock log")
            })
        }
        fn read_ata_identify(&mut self) -> Option<Vec<u8>> {
            self.ata_id.clone()
        }
        fn read_ata_smart_data(&mut self) -> Result<Vec<u8>, NativeFailure> {
            if let Some(err) = &self.fail_ata {
                return Err(err.clone());
            }
            self.ata_data.clone().ok_or_else(|| {
                NativeFailure::new(NativeFallbackReason::UnsupportedIoctl, "no ata data")
            })
        }
        fn read_ata_smart_thresholds(&mut self) -> Result<Option<Vec<u8>>, NativeFailure> {
            Ok(self.ata_th.clone())
        }
        fn read_ata_smart_return_status(&mut self) -> Option<bool> {
            Some(true)
        }
    }

    struct MockOpener {
        open_result: RefCell<Option<Result<MockSession, NativeFailure>>>,
    }

    impl NativeIoctlOpener for MockOpener {
        fn open_session(
            &self,
            _device: &str,
            _kind: SmartBlockKind,
        ) -> Result<Box<dyn NativeSmartSession>, NativeFailure> {
            match self.open_result.borrow_mut().take().expect("mock opener") {
                Ok(sess) => Ok(Box::new(sess)),
                Err(fail) => Err(fail),
            }
        }
    }

    #[test]
    fn safe_device_path_validation_blocks_dangerous_nodes_and_falls_back_cleanly() {
        for bad in [
            "/dev/mem",
            "/dev/kmem",
            "/dev/port",
            "/dev/tty0",
            "/dev/ttyS0",
            "/dev/null",
            "/dev/nvme0",
            "/dev/nvme0n1p1",
            "/dev/sda1",
            "/dev/../etc/passwd",
            "/tmp/fake_disk",
            "",
        ] {
            assert_eq!(
                validate_smart_block_device_path(bad),
                None,
                "expected '{bad}' to be rejected"
            );
        }
        assert_eq!(
            validate_smart_block_device_path("/dev/nvme0n1"),
            Some(SmartBlockKind::Nvme)
        );
        assert_eq!(
            validate_smart_block_device_path("/dev/sda"),
            Some(SmartBlockKind::Ata)
        );
        assert_eq!(nvme_controller_stem("/dev/nvme0n1"), Some("/dev/nvme0"));

        // Mock ENOTTY / EPERM cleanly falls back to smartctl without error
        for reason in [
            NativeFallbackReason::PermissionDenied,
            NativeFallbackReason::UnsupportedIoctl,
        ] {
            let opener = MockOpener {
                open_result: RefCell::new(Some(Err(NativeFailure::new(reason, "mock errno")))),
            };
            let mut fell_back = false;
            let res = probe_or_fallback_smart(
                "/dev/nvme0n1",
                None,
                &LinuxDiskMeta::default(),
                &opener,
                |_why| {
                    fell_back = true;
                    Ok(json!({ "smartctl": { "exit_status": 0 }, "source": "smartctl_fallback" }))
                },
            )
            .expect("fallback succeeds");
            assert!(fell_back);
            assert_eq!(res["source"], "smartctl_fallback");
        }

        // Native NVMe ioctl succeeds with zero smartctl fallback calls
        let smart_buf = make_nvme_smart_512(0, 305, 100, 10, 2, [0; 8]);
        let opener = MockOpener {
            open_result: RefCell::new(Some(Ok(MockSession {
                fail_nvme: None,
                fail_ata: None,
                nvme_log: Some(smart_buf.to_vec()),
                ata_data: None,
                ata_th: None,
                ata_id: None,
            }))),
        };
        let mut called_fallback = false;
        let meta = LinuxDiskMeta {
            device_path: "/dev/nvme0n1".into(),
            model: Some("Mock NVMe 1TB".into()),
            ..Default::default()
        };
        let snap = probe_or_fallback_smart("/dev/nvme0n1", None, &meta, &opener, |_| {
            called_fallback = true;
            Err("unexpected fallback".into())
        })
        .expect("native path succeeds");
        assert!(!called_fallback);
        assert_eq!(snap["smartctl"]["provider"], "linux_nvme_ioctl");
        assert_eq!(snap["smartctl"]["native_ioctl"], true);
    }

    #[test]
    fn nvme_critical_warning_and_spare_threshold_trigger_critical_health() {
        let mut crit_buf = make_nvme_smart_512(0x04, 320, 100, 10, 15, [0; 8]);
        crit_buf[160..176].copy_from_slice(&0u128.to_le_bytes());
        crit_buf[176..192].copy_from_slice(&0u128.to_le_bytes());
        let parsed_crit = parse_nvme_smart_log(&crit_buf).unwrap();
        assert!(parsed_crit.critical_warning_flags().reliability_degraded);
        let snap_crit = build_nvme_smart_snapshot_from_log(
            "/dev/nvme0n1",
            &parsed_crit,
            &LinuxDiskMeta::default(),
            1_700_000_000,
        );
        assert_eq!(model::normalise(&snap_crit).health.status, "critical");

        let mut spare_buf = make_nvme_smart_512(0x00, 310, 8, 10, 20, [0; 8]);
        spare_buf[160..176].copy_from_slice(&0u128.to_le_bytes());
        spare_buf[176..192].copy_from_slice(&0u128.to_le_bytes());
        let parsed_spare = parse_nvme_smart_log(&spare_buf).unwrap();
        let snap_spare = build_nvme_smart_snapshot_from_log(
            "/dev/nvme0n1",
            &parsed_spare,
            &LinuxDiskMeta::default(),
            1_700_000_000,
        );
        assert_eq!(model::normalise(&snap_spare).health.status, "critical");
    }

    #[test]
    fn hdd_ata_smart_attributes_score_with_normalise() {
        let data = make_ata_512_sector(
            16,
            &[
                (5, 0x0033, 100, 100, 0),
                (7, 0x000f, 95, 90, 0),
                (9, 0x0032, 92, 92, 8_400),
                (10, 0x0013, 100, 100, 0),
                (12, 0x0032, 99, 99, 312),
                (194, 0x0022, 66, 55, 34),
                (196, 0x0032, 100, 100, 0),
                (197, 0x0012, 100, 100, 0),
                (198, 0x0010, 100, 100, 0),
            ],
        );
        let th = make_ata_thresholds_512(&[(5, 36), (10, 97), (197, 0), (198, 0)]);
        let parsed = parse_ata_smart_data(&data, Some(&th)).unwrap();
        let identify = parse_ata_identify(&make_ata_identify_512(
            "WDC WD20EZBX-00AYRA0",
            "WD-WMC1234567",
            "01.01A01",
            7200,
            3_907_029_168,
        ))
        .unwrap();
        assert_eq!(identify.rotation_rate, Some(7200));

        let snap = build_ata_smart_snapshot(
            "/dev/sdb",
            &parsed,
            Some(&identify),
            Some(true),
            &LinuxDiskMeta::default(),
            1_700_000_000,
        );
        let disk = model::normalise(&snap);
        assert_eq!(disk.kind, "HDD");
        assert_eq!(disk.health.percent, Some(100));
        assert_eq!(disk.health.status, "ok");
        assert_eq!(disk.metrics["temperature_c"], 34);
    }

    #[test]
    fn usb_and_raid_bridges_and_corrupt_ata_checksum_fall_back_cleanly() {
        // USB (bus_type=7) & RAID (bus_type=8) bypass native ioctls immediately without opening
        for bus in [7u64, 8u64] {
            let meta = LinuxDiskMeta {
                device_path: "/dev/sdb".into(),
                bus_type: Some(bus),
                ..Default::default()
            };
            let opener = MockOpener {
                open_result: RefCell::new(None),
            };
            let mut fell_back = false;
            let res = probe_or_fallback_smart("/dev/sdb", None, &meta, &opener, |why| {
                fell_back = true;
                assert_eq!(why.reason, NativeFallbackReason::BridgeRequiresSmartctl);
                Ok(json!({ "source": "smartctl_bridge" }))
            })
            .unwrap();
            assert!(fell_back);
            assert_eq!(res["source"], "smartctl_bridge");
        }

        // Explicit `-d sntjmicron` / `-d megaraid,0` declines native ioctl in favor of smartctl
        let opener = MockOpener {
            open_result: RefCell::new(None),
        };
        let mut fell_back = false;
        let _ = probe_or_fallback_smart(
            "/dev/sdb",
            Some("sntjmicron"),
            &LinuxDiskMeta::default(),
            &opener,
            |why| {
                fell_back = true;
                assert_eq!(why.reason, NativeFallbackReason::BridgeRequiresSmartctl);
                Ok(json!({ "ok": true }))
            },
        )
        .unwrap();
        assert!(fell_back);

        // Corrupted ATA SMART checksum mid-session cleanly triggers smartctl fallback
        let mut bad_ata = make_ata_512_sector(16, &[(5, 0x0033, 100, 100, 0)]);
        bad_ata[511] ^= 0xff;
        let opener = MockOpener {
            open_result: RefCell::new(Some(Ok(MockSession {
                fail_nvme: None,
                fail_ata: None,
                nvme_log: None,
                ata_data: Some(bad_ata.to_vec()),
                ata_th: None,
                ata_id: None,
            }))),
        };
        let mut fell_back_corrupt = false;
        let out = probe_or_fallback_smart(
            "/dev/sda",
            None,
            &LinuxDiskMeta::default(),
            &opener,
            |why| {
                fell_back_corrupt = true;
                assert_eq!(why.reason, NativeFallbackReason::InvalidPayload);
                Ok(json!({ "source": "smartctl_checksum_fallback" }))
            },
        )
        .unwrap();
        assert!(fell_back_corrupt);
        assert_eq!(out["source"], "smartctl_checksum_fallback");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_opener_enforces_s_ifblk_and_kernel_struct_layout() {
        linux_impl::linux_abi_layout_check();
        let opener = LinuxKernelIoctlOpener;
        // Regular file in tempdir must fail validate_smart_block_device_path immediately
        let tmp = tempfile::NamedTempFile::new().unwrap();
        let err = opener
            .open_session(&tmp.path().to_string_lossy(), SmartBlockKind::Nvme)
            .err()
            .expect("regular file rejected");
        assert_eq!(err.reason, NativeFallbackReason::InvalidDevice);

        // Existing non-block /dev/null must also fail before or at S_IFBLK
        let devnull_err = opener
            .open_session("/dev/null", SmartBlockKind::Ata)
            .err()
            .expect("/dev/null rejected");
        assert_eq!(devnull_err.reason, NativeFallbackReason::InvalidDevice);

        // Even ensure_fd_is_block_device alone rejects non-block fds (char dev & regular file)
        assert!(
            crate::linux_priv::ensure_fd_is_block_device(tmp.as_file(), "/dev/nvme0n1").is_err()
        );
        if let Ok(null_f) = std::fs::File::open("/dev/null") {
            assert!(crate::linux_priv::ensure_fd_is_block_device(&null_f, "/dev/null").is_err());
        }
    }
}
