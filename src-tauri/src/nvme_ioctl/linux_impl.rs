//! Linux read-only NVMe (`NVME_IOCTL_ADMIN_CMD`) and ATA (`SG_IO`) kernel ioctl session backend.

use super::*;
use std::fs::{File, OpenOptions};
use std::os::unix::io::AsRawFd;

// `_IO('N', 0x40)` from <linux/nvme_ioctl.h>
const NVME_IOCTL_ID: libc::c_ulong = 0x0000_4E40;
// `_IOWR('N', 0x41, struct nvme_passthru_cmd)` (72 bytes) from <linux/nvme_ioctl.h>
pub(super) const NVME_IOCTL_ADMIN_CMD: libc::c_ulong = 0xC048_4E41;
// `SG_IO` (`0x2285`) from <scsi/sg.h>
const SG_IO_IOCTL: libc::c_ulong = 0x2285;
const SG_DXFER_FROM_DEV: libc::c_int = -3;
const SG_DXFER_NONE: libc::c_int = -1;

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(super) struct NvmePassthruCmd {
    pub opcode: u8,
    pub flags: u8,
    pub rsvd1: u16,
    pub nsid: u32,
    pub cdw2: u32,
    pub cdw3: u32,
    pub metadata: u64,
    pub addr: u64,
    pub metadata_len: u32,
    pub data_len: u32,
    pub cdw10: u32,
    pub cdw11: u32,
    pub cdw12: u32,
    pub cdw13: u32,
    pub cdw14: u32,
    pub cdw15: u32,
    pub timeout_ms: u32,
    pub result: u32,
}

#[repr(C)]
pub(super) struct SgIoHdr {
    interface_id: libc::c_int,
    dxfer_direction: libc::c_int,
    cmd_len: libc::c_uchar,
    mx_sb_len: libc::c_uchar,
    iovec_count: libc::c_ushort,
    dxfer_len: libc::c_uint,
    dxferp: *mut libc::c_void,
    cmdp: *mut libc::c_uchar,
    sbp: *mut libc::c_uchar,
    timeout: libc::c_uint,
    flags: libc::c_uint,
    pack_id: libc::c_int,
    usr_ptr: *mut libc::c_void,
    status: libc::c_uchar,
    masked_status: libc::c_uchar,
    msg_status: libc::c_uchar,
    sb_len_wr: libc::c_uchar,
    host_status: libc::c_ushort,
    driver_status: libc::c_ushort,
    resid: libc::c_int,
    duration: libc::c_uint,
    info: libc::c_uint,
}

fn classify_os_error(err: &std::io::Error, ctx: &str) -> NativeFailure {
    let code = err.raw_os_error().unwrap_or(0);
    let reason = match code {
        libc::EACCES | libc::EPERM => NativeFallbackReason::PermissionDenied,
        _ => NativeFallbackReason::UnsupportedIoctl,
    };
    NativeFailure::new(reason, format!("{ctx}: {err}"))
}

struct LinuxDeviceSession {
    file: File,
}

impl LinuxDeviceSession {
    fn nvme_admin_cmd_read(
        &self,
        opcode: u8,
        nsid: u32,
        cdw10: u32,
        len: usize,
    ) -> Result<Vec<u8>, NativeFailure> {
        let mut buf = vec![0u8; len];
        let mut cmd = NvmePassthruCmd {
            opcode,
            nsid,
            addr: buf.as_mut_ptr() as usize as u64,
            data_len: len as u32,
            cdw10,
            timeout_ms: 5_000,
            ..Default::default()
        };
        let rc = loop {
            let r =
                unsafe { libc::ioctl(self.file.as_raw_fd(), NVME_IOCTL_ADMIN_CMD as _, &mut cmd) };
            if r == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            break r;
        };
        if rc < 0 {
            return Err(classify_os_error(
                &std::io::Error::last_os_error(),
                "NVME_IOCTL_ADMIN_CMD failed",
            ));
        }
        if rc > 0 {
            return Err(NativeFailure::new(
                NativeFallbackReason::UnsupportedIoctl,
                format!("NVME_IOCTL_ADMIN_CMD returned NVMe status 0x{rc:x}."),
            ));
        }
        Ok(buf)
    }

    fn sg_io_ata16_pio_in(
        &self,
        feature: u8,
        lba_mid: u8,
        lba_high: u8,
        command: u8,
    ) -> Result<Vec<u8>, NativeFailure> {
        let mut buf = vec![0u8; 512];
        let mut sense = [0u8; 32];
        // SAT ATA PASS-THROUGH(16): PIO Data-In (protocol=4), T_DIR=1 | BYT_BLOK=1 | T_LENGTH=2
        let mut cdb: [u8; 16] = [
            0x85,
            4 << 1,
            0x0E,
            0,
            feature,
            0,
            1,
            0,
            0,
            0,
            lba_mid,
            0,
            lba_high,
            0,
            command,
            0,
        ];
        let mut hdr = SgIoHdr {
            interface_id: i32::from(b'S'),
            dxfer_direction: SG_DXFER_FROM_DEV,
            cmd_len: 16,
            mx_sb_len: sense.len() as u8,
            iovec_count: 0,
            dxfer_len: buf.len() as u32,
            dxferp: buf.as_mut_ptr().cast(),
            cmdp: cdb.as_mut_ptr(),
            sbp: sense.as_mut_ptr(),
            timeout: 5_000,
            flags: 0,
            pack_id: 0,
            usr_ptr: std::ptr::null_mut(),
            status: 0,
            masked_status: 0,
            msg_status: 0,
            sb_len_wr: 0,
            host_status: 0,
            driver_status: 0,
            resid: 0,
            duration: 0,
            info: 0,
        };
        let rc = loop {
            let r = unsafe { libc::ioctl(self.file.as_raw_fd(), SG_IO_IOCTL as _, &mut hdr) };
            if r == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            break r;
        };
        if rc != 0 {
            return Err(classify_os_error(
                &std::io::Error::last_os_error(),
                "SG_IO ATA PASS-THROUGH failed",
            ));
        }
        if hdr.status != 0 || hdr.host_status != 0 || hdr.driver_status != 0 || hdr.resid > 0 {
            return Err(NativeFailure::new(
                NativeFallbackReason::UnsupportedIoctl,
                format!(
                    "SG_IO ATA PASS-THROUGH completion error (status={}, host={}, driver={}, resid={}).",
                    hdr.status, hdr.host_status, hdr.driver_status, hdr.resid
                ),
            ));
        }
        Ok(buf)
    }
}

impl NativeSmartSession for LinuxDeviceSession {
    fn read_nvme_identify_ctrl(&mut self) -> Result<Vec<u8>, NativeFailure> {
        self.nvme_admin_cmd_read(0x06, 0, 1, 4096)
    }

    fn read_nvme_namespace_id(&mut self) -> u32 {
        let rc = unsafe { libc::ioctl(self.file.as_raw_fd(), NVME_IOCTL_ID as _) };
        if rc > 0 {
            rc as u32
        } else {
            1
        }
    }

    fn read_nvme_identify_ns(&mut self, nsid: u32) -> Option<Vec<u8>> {
        self.nvme_admin_cmd_read(0x06, nsid.max(1), 0, 4096).ok()
    }

    fn read_nvme_log_page(
        &mut self,
        log_id: u8,
        nsid: u32,
        len: usize,
    ) -> Result<Vec<u8>, NativeFailure> {
        let numdl = ((len / 4).saturating_sub(1) as u32) << 16;
        let cdw10 = numdl | u32::from(log_id);
        self.nvme_admin_cmd_read(0x02, nsid, cdw10, len)
    }

    fn read_ata_identify(&mut self) -> Option<Vec<u8>> {
        self.sg_io_ata16_pio_in(0, 0, 0, 0xEC).ok()
    }

    fn read_ata_smart_data(&mut self) -> Result<Vec<u8>, NativeFailure> {
        self.sg_io_ata16_pio_in(0xD0, 0x4F, 0xC2, 0xB0)
    }

    fn read_ata_smart_thresholds(&mut self) -> Result<Option<Vec<u8>>, NativeFailure> {
        self.sg_io_ata16_pio_in(0xD1, 0x4F, 0xC2, 0xB0).map(Some)
    }

    fn read_ata_smart_return_status(&mut self) -> Option<bool> {
        let mut sense = [0u8; 32];
        // Non-Data SMART RETURN STATUS (protocol=3 << 1 = 0x06, CK_COND=1 = 0x20)
        let mut cdb: [u8; 16] = [
            0x85,
            3 << 1,
            0x20,
            0,
            0xDA,
            0,
            0,
            0,
            0,
            0,
            0x4F,
            0,
            0xC2,
            0,
            0xB0,
            0,
        ];
        let mut hdr = SgIoHdr {
            interface_id: i32::from(b'S'),
            dxfer_direction: SG_DXFER_NONE,
            cmd_len: 16,
            mx_sb_len: sense.len() as u8,
            iovec_count: 0,
            dxfer_len: 0,
            dxferp: std::ptr::null_mut(),
            cmdp: cdb.as_mut_ptr(),
            sbp: sense.as_mut_ptr(),
            timeout: 5_000,
            flags: 0,
            pack_id: 0,
            usr_ptr: std::ptr::null_mut(),
            status: 0,
            masked_status: 0,
            msg_status: 0,
            sb_len_wr: 0,
            host_status: 0,
            driver_status: 0,
            resid: 0,
            duration: 0,
            info: 0,
        };
        let rc = unsafe { libc::ioctl(self.file.as_raw_fd(), SG_IO_IOCTL as _, &mut hdr) };
        if rc != 0 || hdr.host_status != 0 {
            return None;
        }
        let sb_len = usize::from(hdr.sb_len_wr).min(sense.len());
        parse_ata_return_status_sense(&sense[..sb_len])
    }
}

pub struct LinuxKernelIoctlOpener;

impl NativeIoctlOpener for LinuxKernelIoctlOpener {
    fn open_session(
        &self,
        device: &str,
        _kind: SmartBlockKind,
    ) -> Result<Box<dyn NativeSmartSession>, NativeFailure> {
        if !crate::linux_priv::is_valid_block_dev_path(device)
            || validate_smart_block_device_path(device).is_none()
        {
            return Err(NativeFailure::new(
                NativeFallbackReason::InvalidDevice,
                format!("Rejected unsafe or non-SMART block path: {device}"),
            ));
        }
        let file = OpenOptions::new()
            .read(true)
            .open(device)
            .map_err(|e| classify_os_error(&e, &format!("Failed read-only open of {device}")))?;
        crate::linux_priv::ensure_fd_is_block_device(&file, device)
            .map_err(|detail| NativeFailure::new(NativeFallbackReason::NotBlockDevice, detail))?;
        Ok(Box::new(LinuxDeviceSession { file }))
    }
}

/// Executes native Linux SMART `ioctl` telemetry directly in-process (requires root or
/// user block device permissions; performs `S_IFBLK` and path safety checks).
pub fn query_native_smart_direct(
    device: &str,
    explicit_kind: Option<&str>,
    meta: &LinuxDiskMeta,
    include_nvme_logs: bool,
) -> NativeSmartProbe {
    probe_native_smart_with_opener(
        device,
        explicit_kind,
        meta,
        include_nvme_logs,
        &LinuxKernelIoctlOpener,
    )
}

/// Queries native Linux NVMe Log Pages `0x01` (Error Info) & `0x06` (Self-Test) directly.
pub fn query_native_nvme_logs_direct(device: &str) -> Result<Value, String> {
    if !validate_nvme_block_device_path(device) {
        return Err(format!("Invalid NVMe block device path: {device}"));
    }
    let opener = LinuxKernelIoctlOpener;
    let mut sess = opener
        .open_session(device, SmartBlockKind::Nvme)
        .map_err(|f| f.detail)?;
    let err_log = sess.read_nvme_log_page(0x01, 0xFFFF_FFFF, 1024).ok();
    let st_log = sess.read_nvme_log_page(0x06, 0xFFFF_FFFF, 564).ok();
    let mut snap = crate::platform::build_nvme_logs_snapshot(err_log.as_deref(), st_log.as_deref())
        .ok_or_else(|| "Native NVMe logs unavailable.".to_string())?;
    snap["smartctl"]["native_fallback"] = json!(false);
    snap["smartctl"]["native_ioctl"] = json!(true);
    snap["smartctl"]["provider"] = json!("linux_nvme_ioctl");
    Ok(snap)
}

/// Queries native Linux SMART telemetry using either direct block access or the already
/// authenticated Polkit `--privileged-helper`, cleanly returning `Fallback` if unavailable.
pub fn query_native_smart(
    device: &str,
    explicit_kind: Option<&str>,
    meta: &LinuxDiskMeta,
    include_nvme_logs: bool,
) -> NativeSmartProbe {
    if validate_smart_block_device_path(device).is_none() {
        return NativeSmartProbe::Fallback(NativeFailure::new(
            NativeFallbackReason::InvalidDevice,
            format!("Device '{device}' is outside /dev/nvme*n* / /dev/sd* allowlist."),
        ));
    }
    if crate::linux_priv::has_direct_device_access(device) {
        return query_native_smart_direct(device, explicit_kind, meta, include_nvme_logs);
    }
    if crate::linux_priv::is_helper_active() {
        match crate::linux_priv::call(crate::linux_priv::HelperOp::NativeSmartQuery {
            device: device.to_owned(),
            kind: explicit_kind.map(str::to_owned),
            meta: serde_json::to_value(meta).ok(),
            include_logs: include_nvme_logs,
        }) {
            Ok(val) => return NativeSmartProbe::Snapshot(val),
            Err(detail) => {
                return NativeSmartProbe::Fallback(NativeFailure::new(
                    NativeFallbackReason::UnsupportedIoctl,
                    detail,
                ));
            }
        }
    }
    NativeSmartProbe::Fallback(NativeFailure::new(
        NativeFallbackReason::PermissionDenied,
        format!("No direct read permission on {device} and Polkit helper is inactive."),
    ))
}

pub fn query_native_nvme_logs(device: &str) -> Result<Value, String> {
    if !validate_nvme_block_device_path(device) {
        return Err(format!("Invalid NVMe block device path: {device}"));
    }
    if crate::linux_priv::has_direct_device_access(device) {
        return query_native_nvme_logs_direct(device);
    }
    if crate::linux_priv::is_helper_active() {
        return crate::linux_priv::call(crate::linux_priv::HelperOp::NativeNvmeLogsQuery {
            device: device.to_owned(),
        });
    }
    Err(format!(
        "No direct read permission on {device} and Polkit helper is inactive."
    ))
}

#[cfg(test)]
pub(super) fn linux_abi_layout_check() {
    assert_eq!(std::mem::size_of::<NvmePassthruCmd>(), 72);
    #[cfg(target_pointer_width = "64")]
    assert_eq!(std::mem::size_of::<SgIoHdr>(), 88);
}
