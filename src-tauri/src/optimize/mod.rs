//! System and partition-level performance/endurance tuning with SQLite rollback records.
//!
//! Organized into focused submodules:
//! - `types`: validated [`OptimizeRequest`] payloads, target-string parsing, and live disk lookup.
//! - `helpers`: OS-specific Win32 IOCTL/registry/PowerShell and Linux XDG/sysfs/mount bounds helpers.
//! - `execute` / `execute_unlocked`: policy-guarded execution with prior-state rollback archival.

use crate::{
    core::{lock, Core},
    platform, process,
};
use serde_json::{json, Value};
use std::time::Duration;

mod helpers;
mod types;
#[cfg(all(windows, feature = "desktop"))]
pub(crate) use helpers::user_start_entry;
#[cfg(target_os = "linux")]
use helpers::{linux_block_name, query_linux_bounds, set_autostart_xdg};
#[cfg(windows)]
use helpers::{
    query_partition_bounds, run_ps, set_autostart_registry, set_long_paths_registry,
    set_write_cache_ioctl,
};
#[cfg(test)]
use types::validate_letter;
pub use types::OptimizeRequest;
use types::{split_target, verify_disk};

pub fn execute(core: &Core, req: &OptimizeRequest) -> Result<Value, String> {
    let _permit = core.reserve()?;
    execute_unlocked(core, req)
}

pub(crate) fn execute_unlocked(core: &Core, req: &OptimizeRequest) -> Result<Value, String> {
    let en = core.is_en();
    if !matches!(
        req.action.as_str(),
        "write_cache"
            | "ntfs_trim"
            | "pcie_aspm"
            | "hibernation"
            | "hdd_apm"
            | "io_scheduler"
            | "query_op_bounds"
            | "apply_op"
            | "reclaim_op"
            | "guard_tail"
            | "expand_tail"
            | "release_quarantine"
            | "autostart"
            | "long_paths"
            | "ntfs_8dot3"
            | "compact_wsl_vhdx"
    ) {
        return Err(core
            .t(
                "Desteklenmeyen optimizasyon işlemi.",
                "Unsupported optimization action.",
            )
            .into());
    }
    if req.confirmation != format!("optimize:{}:{}", req.action, req.target) {
        return Err(core
            .t(
                "Optimizasyon işlemi için açık onay anahtarı eksik veya hatalı.",
                "The confirmation key for this optimization is missing or invalid.",
            )
            .into());
    }
    {
        let data = lock(&core.data);
        if core.config.snapshot_dir.is_some() || data["source"] == "replay" {
            return Err(core
                .t(
                    "Kayıt modunda sistem ve disk optimizasyonları kapalıdır.",
                    "System and drive optimizations are disabled in replay mode.",
                )
                .into());
        }
        if data["stale"] != false {
            return Err(core
                .t(
                    "Disk verileri güncel değil; önce SMART verilerini yenileyin.",
                    "Drive data is stale; refresh SMART data first.",
                )
                .into());
        }
    }
    if !matches!(req.action.as_str(), "query_op_bounds" | "autostart") {
        core.require_write_unlocked(&req.action)?;
    }
    if req.action != "autostart"
        && !(cfg!(target_os = "linux")
            && matches!(
                req.action.as_str(),
                "query_op_bounds" | "long_paths" | "ntfs_8dot3"
            ))
        && !platform::is_admin()
    {
        return Err(core
            .t(
                "Bu işlem için Yönetici / Polkit yetkisi gereklidir.",
                "Administrator / Polkit authorization is required for this operation.",
            )
            .into());
    }

    match req.action.as_str() {
        "autostart" => {
            if !matches!(req.value.as_str(), "enable" | "disable") {
                return Err(core
                    .t("Geçersiz başlangıç tercihi.", "Invalid startup preference.")
                    .into());
            }
            let enable = req.value == "enable";
            #[cfg(windows)]
            {
                set_autostart_registry(enable, en)?;
                Ok(json!({
                    "status": "completed",
                    "action": "autostart",
                    "enabled": enable,
                    "message": if enable {
                        core.t("SSD Sentinel Windows açılışında sistem tepsisinde başlatılacak.", "SSD Sentinel will start in the system tray when Windows starts.")
                    } else {
                        core.t("Windows açılışında otomatik başlatma kapatıldı.", "Automatic startup with Windows was turned off.")
                    }
                }))
            }
            #[cfg(target_os = "linux")]
            {
                set_autostart_xdg(enable, en)?;
                Ok(json!({
                    "status": "completed",
                    "action": "autostart",
                    "enabled": enable,
                    "message": if enable {
                        core.t("SSD Sentinel oturum açılışında (~/.config/autostart) başlatılacak.", "SSD Sentinel will start on desktop login (~/.config/autostart).")
                    } else {
                        core.t("Oturum açılışında otomatik başlatma kapatıldı.", "Desktop login autostart was turned off.")
                    }
                }))
            }
            #[cfg(not(any(windows, target_os = "linux")))]
            {
                let _ = enable;
                Err("Desteklenmeyen işletim sistemi.".into())
            }
        }
        "write_cache" => {
            if !matches!(req.value.as_str(), "enable" | "disable" | "rollback") {
                return Err(core
                    .t(
                        "Geçersiz yazma önbelleği değeri.",
                        "Invalid write cache value.",
                    )
                    .into());
            }
            let mapped = verify_disk(core, &req.target)?;
            let num = mapped.os_disk_number.ok_or(core.t(
                "Fiziksel disk numarası doğrulanamadı.",
                "The physical drive number could not be verified.",
            ))?;
            let key = format!("write_cache:{}", req.target);
            let target_enable = if req.value == "rollback" {
                let saved = lock(&core.store).get_optimization(&key)?.ok_or(core.t(
                    "Geri alınacak yazma önbelleği kaydı bulunamadı.",
                    "No write cache record to roll back was found.",
                ))?;
                saved["previous_value"].as_str() == Some("enable")
            } else {
                req.value == "enable"
            };
            #[cfg(windows)]
            let prev = {
                let was_enabled = set_write_cache_ioctl(num, target_enable, en)?;
                if was_enabled {
                    "enable"
                } else {
                    "disable"
                }
            };
            #[cfg(target_os = "linux")]
            let prev = {
                let _ = num;
                let dev_name = linux_block_name(&mapped.device)?;
                let sysfs_path = format!("/sys/block/{dev_name}/queue/write_cache");
                let cur = std::fs::read_to_string(&sysfs_path)
                    .unwrap_or_default()
                    .trim()
                    .to_ascii_lowercase();
                let was = if cur == "write back" {
                    "enable"
                } else {
                    "disable"
                };
                let target_str = if target_enable {
                    "write back"
                } else {
                    "write through"
                };
                if crate::linux_priv::call(crate::linux_priv::HelperOp::WriteSysfs {
                    path: sysfs_path,
                    value: target_str.to_owned(),
                })
                .is_err()
                {
                    crate::linux_priv::call(crate::linux_priv::HelperOp::HdparmWriteCache {
                        device: mapped.device.clone(),
                        enable: target_enable,
                    })?;
                }
                was
            };
            #[cfg(not(any(windows, target_os = "linux")))]
            let prev = {
                let _ = (num, target_enable);
                return Err("Desteklenmeyen platform.".into());
            };
            if req.value == "rollback" {
                lock(&core.store).remove_optimization(&key)?;
            } else {
                lock(&core.store).record_optimization(
                    &key,
                    &req.target,
                    &format!("Yazma önbelleği · {}", mapped.model),
                    prev,
                    &req.value,
                )?;
            }
            Ok(json!({
                           "status": "completed",
                           "action": "write_cache",
                           "enabled": target_enable,
                           "message": if en {
            format!("Hardware write cache for {} was {}.", mapped.model, if target_enable { "enabled" } else { "disabled" })
            } else {
            format!("{} için donanım yazma önbelleği {}.", mapped.model, if target_enable { "etkinleştirildi" } else { "kapatıldı" })
            }
                       }))
        }
        "ntfs_trim" => {
            if !matches!(req.value.as_str(), "enable" | "rollback") {
                return Err(core
                    .t("Geçersiz TRIM ayarı.", "Invalid TRIM setting.")
                    .into());
            }
            let key = "ntfs_trim:system";
            let current = lock(&core.data)["windows"]["trim_enabled"].as_bool();
            let prev = match current {
                Some(true) => "enable",
                Some(false) => "disable",
                None => "enable",
            };
            let target_enable = if req.value == "rollback" {
                let saved = lock(&core.store).get_optimization(key)?.ok_or(core.t(
                    "Geri alınacak TRIM kaydı bulunamadı.",
                    "No TRIM record to roll back was found.",
                ))?;
                saved["previous_value"].as_str() != Some("disable")
            } else {
                true
            };
            #[cfg(windows)]
            {
                let target_flag = if target_enable { "0" } else { "1" };
                let out = process::run(
                    &platform::system_executable("fsutil.exe"),
                    &[
                        "behavior".into(),
                        "set".into(),
                        "DisableDeleteNotify".into(),
                        target_flag.into(),
                    ],
                    Duration::from_secs(20),
                    &core.stop,
                )?;
                if out.code != 0 {
                    return Err(if en {
                        format!("fsutil failed (code {}): {}", out.code, out.stderr)
                    } else {
                        format!("fsutil başarısız (kod {}): {}", out.code, out.stderr)
                    });
                }
            }
            #[cfg(target_os = "linux")]
            {
                if target_enable {
                    crate::platform_linux::fstrim_volume("/")?;
                }
                crate::linux_priv::call(crate::linux_priv::HelperOp::SystemctlFstrimTimer {
                    enable: target_enable,
                })?;
            }
            if req.value == "rollback" {
                lock(&core.store).remove_optimization(key)?;
            } else {
                lock(&core.store).record_optimization(
                    key,
                    "system",
                    if cfg!(target_os = "linux") {
                        "Linux TRIM / fstrim.timer"
                    } else {
                        "Windows NTFS/ReFS TRIM (DisableDeleteNotify)"
                    },
                    prev,
                    "enable",
                )?;
            }
            Ok(json!({
                "status": "completed",
                "action": "ntfs_trim",
                "message": if target_enable {
                    core.t("Sistem TRIM (fstrim / TRIM) etkinleştirildi.", "System TRIM was enabled.")
                } else {
                    core.t("TRIM ayarı önceki değerine döndürüldü.", "The TRIM setting was reverted to its previous value.")
                }
            }))
        }
        "pcie_aspm" => {
            if !matches!(req.value.as_str(), "off" | "moderate" | "rollback") {
                return Err(core
                    .t("Geçersiz PCIe ASPM modu.", "Invalid PCIe ASPM mode.")
                    .into());
            }
            let key = "pcie_aspm:system";
            #[cfg(windows)]
            {
                let prev_idx = lock(&core.data)["windows"]["system_tuning"]["pcie_aspm"]
                    .as_u64()
                    .unwrap_or(1)
                    .to_string();
                let target_idx = if req.value == "rollback" {
                    let saved = lock(&core.store).get_optimization(key)?.ok_or(core.t(
                        "Geri alınacak PCIe ASPM kaydı bulunamadı.",
                        "No PCIe ASPM record to roll back was found.",
                    ))?;
                    let val = saved["previous_value"].as_str().unwrap_or("1").to_owned();
                    if !matches!(val.as_str(), "0" | "1" | "2") {
                        return Err(core
                            .t(
                                "Kayıtlı ASPM değeri geçersiz.",
                                "The saved ASPM value is invalid.",
                            )
                            .into());
                    }
                    val
                } else if req.value == "off" {
                    "0".into()
                } else {
                    "1".into()
                };
                let powercfg = platform::system_executable("powercfg.exe");
                let out = process::run(
                    &powercfg,
                    &[
                        "/setacvalueindex".into(),
                        "SCHEME_CURRENT".into(),
                        "501a4d13-42af-4429-9fd1-a8218c268e20".into(),
                        "ee12f906-d277-404b-b6da-e5fa1a576df5".into(),
                        target_idx.clone(),
                    ],
                    Duration::from_secs(15),
                    &core.stop,
                )?;
                if out.code != 0 {
                    return Err(if en {
                        format!("powercfg failed: {}", out.stderr)
                    } else {
                        format!("powercfg başarısız: {}", out.stderr)
                    });
                }
                let act = process::run(
                    &powercfg,
                    &["/setactive".into(), "SCHEME_CURRENT".into()],
                    Duration::from_secs(15),
                    &core.stop,
                )?;
                if act.code != 0 {
                    return Err(if en {
                        format!("Could not activate the power plan: {}", act.stderr)
                    } else {
                        format!("Güç planı etkinleştirilemedi: {}", act.stderr)
                    });
                }
                if req.value == "rollback" {
                    lock(&core.store).remove_optimization(key)?;
                } else {
                    lock(&core.store).record_optimization(
                        key,
                        "system",
                        "PCIe ASPM Güç Yönetimi (NVMe gecikme profili)",
                        &prev_idx,
                        &target_idx,
                    )?;
                }
                Ok(json!({
                    "status": "completed",
                    "action": "pcie_aspm",
                    "value": target_idx,
                    "message": core.t("Aktif güç planında PCIe ASPM ayarı güncellendi.", "The PCIe ASPM setting was updated in the active power plan.")
                }))
            }
            #[cfg(target_os = "linux")]
            {
                let (_, cur_policy) = crate::platform_linux::read_pcie_aspm_policy();
                let prev_policy = cur_policy.unwrap_or_else(|| "default".into());
                let target_policy = if req.value == "rollback" {
                    let saved = lock(&core.store).get_optimization(key)?.ok_or(core.t(
                        "Geri alınacak PCIe ASPM kaydı bulunamadı.",
                        "No PCIe ASPM record to roll back was found.",
                    ))?;
                    saved["previous_value"]
                        .as_str()
                        .unwrap_or("default")
                        .to_owned()
                } else if req.value == "off" {
                    "performance".into()
                } else {
                    "default".into()
                };
                crate::linux_priv::call(crate::linux_priv::HelperOp::WriteSysfs {
                    path: "/sys/module/pcie_aspm/parameters/policy".into(),
                    value: target_policy.clone(),
                })
                .map_err(|e| {
                    if en {
                        format!("Kernel/BIOS locked PCIe ASPM policy ({e}). Boot with pcie_aspm=force if needed.")
                    } else {
                        format!("Çekirdek/BIOS PCIe ASPM politikasını kilitlemiş ({e}). Gerekirse pcie_aspm=force çekirdek parametresi kullanın.")
                    }
                })?;
                if req.value == "rollback" {
                    lock(&core.store).remove_optimization(key)?;
                } else {
                    lock(&core.store).record_optimization(
                        key,
                        "system",
                        "Linux PCIe ASPM Politikası",
                        &prev_policy,
                        &target_policy,
                    )?;
                }
                Ok(json!({
                    "status": "completed",
                    "action": "pcie_aspm",
                    "value": target_policy,
                    "message": core.t("Linux PCIe ASPM politikası güncellendi.", "Linux PCIe ASPM policy updated.")
                }))
            }
            #[cfg(not(any(windows, target_os = "linux")))]
            {
                let _ = key;
                Err("Desteklenmeyen platform.".into())
            }
        }
        "hibernation" => {
            if !matches!(req.value.as_str(), "off" | "on" | "rollback") {
                return Err(core
                    .t(
                        "Geçersiz hazırda bekletme / takas ayarı.",
                        "Invalid hibernation / swap tuning value.",
                    )
                    .into());
            }
            let key = "hibernation:system";
            #[cfg(windows)]
            {
                let current = lock(&core.data)["windows"]["system_tuning"]["hibernate_enabled"]
                    .as_bool()
                    .unwrap_or(true);
                let prev = if current { "on" } else { "off" };
                let target = if req.value == "rollback" {
                    let saved = lock(&core.store).get_optimization(key)?.ok_or(core.t(
                        "Geri alınacak hazırda bekletme kaydı bulunamadı.",
                        "No hibernation record to roll back was found.",
                    ))?;
                    match saved["previous_value"].as_str() {
                        Some("on") => "on",
                        _ => "off",
                    }
                } else {
                    req.value.as_str()
                };
                let out = process::run(
                    &platform::system_executable("powercfg.exe"),
                    &["/h".into(), target.into()],
                    Duration::from_secs(30),
                    &core.stop,
                )?;
                if out.code != 0 {
                    return Err(if en {
                        format!("powercfg /h failed: {}", out.stderr)
                    } else {
                        format!("powercfg /h başarısız: {}", out.stderr)
                    });
                }
                if req.value == "rollback" {
                    lock(&core.store).remove_optimization(key)?;
                } else {
                    lock(&core.store).record_optimization(
                        key,
                        "system",
                        "Hazırda Bekletme (hiberfil.sys)",
                        prev,
                        target,
                    )?;
                }
                Ok(json!({
                    "status": "completed",
                    "action": "hibernation",
                    "value": target,
                    "message": if target == "off" {
                        core.t("Hazırda bekletme kapatıldı ve hiberfil.sys alanı geri kazanıldı.", "Hibernation was turned off and hiberfil.sys space was reclaimed.")
                    } else {
                        core.t("Hazırda bekletme etkinleştirildi.", "Hibernation was enabled.")
                    }
                }))
            }
            #[cfg(target_os = "linux")]
            {
                let prev_swap = crate::platform_linux::read_swappiness()
                    .unwrap_or(60)
                    .to_string();
                let target_swap = if req.value == "rollback" {
                    let saved = lock(&core.store).get_optimization(key)?.ok_or(core.t(
                        "Geri alınacak swappiness kaydı bulunamadı.",
                        "No swappiness record to roll back was found.",
                    ))?;
                    saved["previous_value"].as_str().unwrap_or("60").to_owned()
                } else if req.value == "off" {
                    "10".into()
                } else {
                    "60".into()
                };
                crate::linux_priv::call(crate::linux_priv::HelperOp::WriteSysfs {
                    path: "/proc/sys/vm/swappiness".into(),
                    value: target_swap.clone(),
                })?;
                if req.value == "rollback" {
                    lock(&core.store).remove_optimization(key)?;
                } else {
                    lock(&core.store).record_optimization(
                        key,
                        "system",
                        "Linux vm.swappiness (SSD yazma azaltma)",
                        &prev_swap,
                        &target_swap,
                    )?;
                }
                Ok(json!({
                    "status": "completed",
                    "action": "hibernation",
                    "value": target_swap,
                    "message": if en {
                        format!("Linux vm.swappiness set to {target_swap} (previous {prev_swap}).")
                    } else {
                        format!("Linux vm.swappiness değeri {target_swap} olarak ayarlandı (önceki {prev_swap}).")
                    }
                }))
            }
            #[cfg(not(any(windows, target_os = "linux")))]
            {
                let _ = key;
                Err("Desteklenmeyen platform.".into())
            }
        }
        "hdd_apm" => {
            if !matches!(req.value.as_str(), "254" | "128" | "off" | "rollback") {
                return Err(core
                    .t("Geçersiz HDD APM seviyesi.", "Invalid HDD APM level.")
                    .into());
            }
            let mapped = verify_disk(core, &req.target)?;
            if mapped.kind != "HDD" {
                return Err(core
                    .t(
                        "APM kafa park kontrolü yalnız mekanik HDD'lerde sunulur.",
                        "APM head-park control is available on mechanical HDDs only.",
                    )
                    .into());
            }
            let key = format!("hdd_apm:{}", req.target);
            let level = if req.value == "rollback" {
                let saved = lock(&core.store).get_optimization(&key)?.ok_or(core.t(
                    "Geri alınacak HDD APM kaydı bulunamadı.",
                    "No HDD APM record to roll back was found.",
                ))?;
                saved["previous_value"].as_str().unwrap_or("128").to_owned()
            } else {
                req.value.clone()
            };
            let prev_apm = if req.value == "rollback" {
                String::new()
            } else {
                platform::smart(
                    &core.config.smartctl,
                    &[
                        "-g".into(),
                        "apm".into(),
                        "-d".into(),
                        mapped.device_type.clone(),
                        mapped.device.clone(),
                    ],
                    &core.stop,
                )
                .ok()
                .and_then(|v| {
                    v["ata_smart_data"]["apm_level"]
                        .as_u64()
                        .or_else(|| v["apm"]["level"].as_u64())
                        .filter(|n| (1..=254).contains(n))
                        .map(|n| n.to_string())
                })
                .unwrap_or_else(|| "128".into())
            };
            let res = platform::smart(
                &core.config.smartctl,
                &[
                    "-s".into(),
                    format!("apm,{level}"),
                    "-d".into(),
                    mapped.device_type.clone(),
                    mapped.device.clone(),
                ],
                &core.stop,
            );
            let accepted = res
                .as_ref()
                .is_ok_and(|v| v["smartctl"]["exit_status"].as_u64().unwrap_or(7) & 7 == 0);
            if !accepted {
                #[cfg(target_os = "linux")]
                {
                    let lvl_num = if level == "off" {
                        255u8
                    } else {
                        level.parse::<u8>().unwrap_or(254)
                    };
                    crate::linux_priv::call(crate::linux_priv::HelperOp::HdparmApm {
                        device: mapped.device.clone(),
                        level: lvl_num,
                    })?;
                }
                #[cfg(not(target_os = "linux"))]
                return Err(core
                    .t(
                        "Aygıt APM komutunu kabul etmedi.",
                        "The device did not accept the APM command.",
                    )
                    .into());
            }
            if req.value == "rollback" {
                lock(&core.store).remove_optimization(&key)?;
            } else {
                lock(&core.store).record_optimization(
                    &key,
                    &req.target,
                    &format!("HDD APM Seviyesi · {}", mapped.model),
                    &prev_apm,
                    &level,
                )?;
            }
            Ok(json!({
                "status": "completed",
                "action": "hdd_apm",
                "value": level,
                "message": if en {
                    format!("APM level for {} set to '{level}'.", mapped.model)
                } else {
                    format!("{} için APM seviyesi '{level}' olarak ayarlandı.", mapped.model)
                }
            }))
        }
        "io_scheduler" => {
            #[cfg(target_os = "linux")]
            {
                if !matches!(
                    req.value.as_str(),
                    "none" | "mq-deadline" | "kyber" | "bfq" | "auto" | "rollback"
                ) {
                    return Err(core
                        .t(
                            "Geçersiz I/O zamanlayıcı değeri.",
                            "Invalid I/O scheduler value.",
                        )
                        .into());
                }
                let mapped = verify_disk(core, &req.target)?;
                let dev_name = linux_block_name(&mapped.device)?;
                let sysfs_path = format!("/sys/block/{dev_name}/queue/scheduler");
                let raw = std::fs::read_to_string(&sysfs_path)
                    .map_err(|e| format!("Zamanlayıcı okunamadı: {e}"))?;
                let (cur, avail) = crate::platform_linux::parse_scheduler_str(&raw);
                let prev = cur.unwrap_or_else(|| "none".into());
                let key = format!("io_scheduler:{}", req.target);
                let target_sched = if req.value == "rollback" {
                    let saved = lock(&core.store).get_optimization(&key)?.ok_or(core.t(
                        "Geri alınacak I/O zamanlayıcı kaydı bulunamadı.",
                        "No I/O scheduler record to roll back was found.",
                    ))?;
                    saved["previous_value"].as_str().unwrap_or(&prev).to_owned()
                } else if req.value == "auto" {
                    let candidate = if mapped.protocol.as_deref() == Some("NVMe") {
                        "none"
                    } else if mapped.kind == "HDD" {
                        "bfq"
                    } else {
                        "mq-deadline"
                    };
                    if avail.iter().any(|s| s == candidate) {
                        candidate.to_owned()
                    } else {
                        avail.first().cloned().unwrap_or_else(|| "none".into())
                    }
                } else {
                    if !avail.iter().any(|s| s == &req.value) {
                        return Err(format!(
                            "{} zamanlayıcısı bu disk tarafından sunulmuyor (mevcut: {}).",
                            req.value,
                            avail.join(", ")
                        ));
                    }
                    req.value.clone()
                };
                crate::linux_priv::call(crate::linux_priv::HelperOp::WriteSysfs {
                    path: sysfs_path,
                    value: target_sched.clone(),
                })?;
                if req.value == "rollback" {
                    lock(&core.store).remove_optimization(&key)?;
                } else {
                    lock(&core.store).record_optimization(
                        &key,
                        &req.target,
                        &format!("Linux I/O Zamanlayıcı · {}", mapped.model),
                        &prev,
                        &target_sched,
                    )?;
                }
                Ok(json!({
                    "status": "completed",
                    "action": "io_scheduler",
                    "value": target_sched,
                    "message": if en {
                        format!("I/O scheduler for {} set to '{target_sched}'.", mapped.model)
                    } else {
                        format!("{} için I/O zamanlayıcı '{target_sched}' olarak ayarlandı.", mapped.model)
                    }
                }))
            }
            #[cfg(not(target_os = "linux"))]
            {
                Err("I/O zamanlayıcı seçimi yalnız Linux'ta desteklenir.".into())
            }
        }
        "query_op_bounds" => {
            let (disk_id, letter) = split_target(&req.target, en)?;
            let mapped = verify_disk(core, disk_id)?;
            if mapped.kind == "HDD" {
                return Err(core
                    .t(
                        "Over-Provisioning yalnız SSD'lerde desteklenir.",
                        "Over-Provisioning is supported on SSDs only.",
                    )
                    .into());
            }
            let vol = mapped
                .volumes
                .iter()
                .find(|v| v["letter"] == letter)
                .ok_or(core.t(
                    "Seçilen bölüm diskte bulunamadı.",
                    "The selected volume was not found on the drive.",
                ))?;
            platform::check_filesystem(vol, false)?;
            #[cfg(windows)]
            let (size_min, size_max, size) = query_partition_bounds(core, letter)?;
            #[cfg(target_os = "linux")]
            let (size_min, size_max, size) = query_linux_bounds(letter)?;
            #[cfg(not(any(windows, target_os = "linux")))]
            let (size_min, size_max, size) = (0u64, 0u64, 0u64);
            Ok(json!({
                "status": "ok",
                "letter": letter,
                "size_min": size_min,
                "size_max": size_max,
                "current_size": size,
                "free_bytes": vol["free_bytes"]
            }))
        }
        "apply_op" | "guard_tail" => {
            let is_tail = req.action == "guard_tail";
            let pct: u64 = match (is_tail, req.value.as_str()) {
                (false, "5") | (true, "5") => 5,
                (false, "7") => 7,
                (false, "10") | (true, "10") => 10,
                (true, "15") => 15,
                _ => {
                    return Err(if is_tail {
                        core.t(
                            "Ölü kuyruk koruma oranı %5, %10 veya %15 olmalıdır.",
                            "The dead-tail guard ratio must be 5%, 10%, or 15%.",
                        )
                        .into()
                    } else {
                        core.t(
                            "Over-Provisioning oranı %5, %7 veya %10 olmalıdır.",
                            "The Over-Provisioning ratio must be 5%, 7%, or 10%.",
                        )
                        .into()
                    })
                }
            };
            let (disk_id, letter) = split_target(&req.target, en)?;
            let mapped = verify_disk(core, disk_id)?;
            if !is_tail && mapped.kind == "HDD" {
                return Err(core
                    .t(
                        "Over-Provisioning yalnız SSD'lerde desteklenir.",
                        "Over-Provisioning is supported on SSDs only.",
                    )
                    .into());
            }
            let vol = mapped
                .volumes
                .iter()
                .find(|v| v["letter"] == letter)
                .ok_or(core.t(
                    "Seçilen bölüm diskte bulunamadı.",
                    "The selected volume was not found on the drive.",
                ))?;
            platform::check_filesystem(vol, false)?;
            let disk_cap = mapped.metrics["capacity_bytes"]
                .as_u64()
                .or_else(|| {
                    mapped.metrics["capacity_bytes"]
                        .as_str()
                        .and_then(|s| s.parse().ok())
                })
                .ok_or(core.t(
                    "Disk toplam kapasitesi okunamadı.",
                    "Could not read the drive's total capacity.",
                ))?;
            let unallocated = mapped.optimization["unallocated_bytes"]
                .as_u64()
                .unwrap_or(0);
            let target_unalloc = disk_cap / 100 * pct;
            if unallocated >= target_unalloc {
                return Ok(json!({
                                   "status": "already_satisfied",
                                   "message": if en {
                format!("The drive already has {pct}% or more unallocated protection space at its end.")
                } else {
                format!("Disk sonunda zaten %{pct} veya daha fazla ayrılmamış koruma alanı mevcut.")
                }
                               }));
            }
            let delta = target_unalloc - unallocated;
            let vol_free = vol["free_bytes"].as_u64().unwrap_or(0);
            let min_keep_free = 10 * 1024 * 1024 * 1024u64;
            if vol_free.saturating_sub(delta) < min_keep_free {
                return Err(core
                    .t(
                        "Bölüm daraltıldıktan sonra en az 10 GiB boş alan kalmalıdır.",
                        "At least 10 GiB of free space must remain after shrinking the volume.",
                    )
                    .into());
            }
            #[cfg(windows)]
            let new_size = {
                let (size_min, _size_max, current_size) = query_partition_bounds(core, letter)?;
                let new_size =
                    ((current_size.saturating_sub(delta)) / (1024 * 1024)) * (1024 * 1024);
                let safety_min = size_min.saturating_add(64 * 1024 * 1024);
                if new_size < safety_min || new_size >= current_size {
                    return Err(
                        core.t("Taşınamayan sistem dosyaları nedeniyle bölüm istenen boyuta daraltılamıyor.", "The volume cannot be shrunk to the requested size because of unmovable system files.")
                            .into(),
                    );
                }
                let trim_step = if mapped.kind == "HDD" {
                    String::new()
                } else {
                    format!("Optimize-Volume -DriveLetter '{letter}' -ReTrim -ErrorAction Stop; ")
                };
                let script = format!(
                    "$ErrorActionPreference='Stop'; {trim_step}Resize-Partition -DriveLetter '{letter}' -Size {new_size} -ErrorAction Stop"
                );
                run_ps(core, &script, 300)?;
                let key = if is_tail {
                    format!("tail:{disk_id}:{letter}")
                } else {
                    format!("op:{disk_id}:{letter}")
                };
                let title = if is_tail {
                    format!("Ölü Kuyruk İzolasyonu (%{pct}) · {letter}:")
                } else {
                    format!("SSD Over-Provisioning (%{pct}) · {letter}:")
                };
                lock(&core.store).record_optimization(
                    &key,
                    &req.target,
                    &title,
                    &current_size.to_string(),
                    &new_size.to_string(),
                )?;
                new_size
            };
            #[cfg(target_os = "linux")]
            let new_size = {
                use std::os::unix::{fs::OpenOptionsExt, io::AsRawFd};
                let (_, _, current_size) = query_linux_bounds(letter)?;
                let root = platform::volume_root(letter)?;
                let reserve_name = if is_tail {
                    ".sentinel-tail-guard"
                } else {
                    ".sentinel-op-reserve"
                };
                let reserve_file = root.join(reserve_name);
                if let Ok(m) = std::fs::symlink_metadata(&reserve_file) {
                    if m.file_type().is_symlink() || !m.file_type().is_file() {
                        return Err(
                            "Reserve path is a symlink or non-regular file; aborted.".into()
                        );
                    }
                }
                let f = std::fs::OpenOptions::new()
                    .write(true)
                    .create(true)
                    .truncate(true)
                    .mode(0o600)
                    .custom_flags(libc::O_NOFOLLOW)
                    .open(&reserve_file)
                    .map_err(|e| {
                        format!(
                            "Koruma ayrılmış dosyası oluşturulamadı ({}): {e}",
                            reserve_file.display()
                        )
                    })?;
                // Reserve real filesystem blocks via fallocate(2) without burning NAND write cycles.
                let rc = unsafe { libc::fallocate(f.as_raw_fd(), 0, 0, delta as libc::off_t) };
                if rc != 0 {
                    let err = std::io::Error::last_os_error();
                    drop(f);
                    let _ = std::fs::remove_file(&reserve_file);
                    return Err(format!("Rezerv boyutu ayarlanamadı: {err}"));
                }
                let _ = f.sync_all();
                drop(f);
                if mapped.kind != "HDD" {
                    let _ = crate::platform_linux::fstrim_volume(letter);
                }
                let new_size = current_size.saturating_sub(delta);
                let key = if is_tail {
                    format!("tail:{disk_id}:{letter}")
                } else {
                    format!("op:{disk_id}:{letter}")
                };
                let title = if is_tail {
                    format!("Ölü Kuyruk Koruması (%{pct}) · {letter}")
                } else {
                    format!("SSD Over-Provisioning Rezervi (%{pct}) · {letter}")
                };
                lock(&core.store).record_optimization(
                    &key,
                    &req.target,
                    &title,
                    &current_size.to_string(),
                    &new_size.to_string(),
                )?;
                new_size
            };
            #[cfg(not(any(windows, target_os = "linux")))]
            let new_size = 0u64;
            Ok(json!({
                "status": "completed",
                "action": req.action,
                "letter": letter,
                "new_size": new_size,
                "message": if is_tail {
                    if en {
                        format!("Volume {letter} reserved {pct}% dead-tail protection space.")
                    } else {
                        format!("{letter} bölümünde %{pct} ölü kuyruk koruma alanı ayrıldı.")
                    }
                } else if en {
                    format!("Volume {letter} reserved {pct}% Over-Provisioning space and ran TRIM.")
                } else {
                    format!("{letter} bölümünde %{pct} Over-Provisioning koruma alanı ayrıldı ve TRIM çalıştırıldı.")
                }
            }))
        }
        "reclaim_op" | "expand_tail" => {
            let is_tail = req.action == "expand_tail";
            let (disk_id, letter) = split_target(&req.target, en)?;
            let mapped = verify_disk(core, disk_id)?;
            if !is_tail && mapped.kind == "HDD" {
                return Err(core
                    .t(
                        "Over-Provisioning yalnız SSD'lerde desteklenir.",
                        "Over-Provisioning is supported on SSDs only.",
                    )
                    .into());
            }
            let vol = mapped
                .volumes
                .iter()
                .find(|v| v["letter"] == letter)
                .ok_or(core.t(
                    "Seçilen bölüm diskte bulunamadı.",
                    "The selected volume was not found on the drive.",
                ))?;
            platform::check_filesystem(vol, false)?;
            #[cfg(windows)]
            let size_max = {
                let (_size_min, size_max, current_size) = query_partition_bounds(core, letter)?;
                let key = if is_tail {
                    format!("tail:{disk_id}:{letter}")
                } else {
                    format!("op:{disk_id}:{letter}")
                };
                let recorded_prev = lock(&core.store)
                    .get_optimization(&key)
                    .ok()
                    .flatten()
                    .and_then(|v| {
                        v["previous_value"]
                            .as_str()
                            .and_then(|s| s.parse::<u64>().ok())
                    });
                let target_size = match recorded_prev {
                    Some(prev) if prev > current_size && prev <= size_max => prev,
                    _ => size_max,
                };
                if target_size <= current_size {
                    return Ok(json!({
                        "status": "already_satisfied",
                        "message": core.t("Bölüm arkasında geri katılabilecek ayrılmamış alan bulunmuyor.", "There is no unallocated space behind the volume that can be merged back.")
                    }));
                }
                let script = format!(
                    "$ErrorActionPreference='Stop'; \
                     Resize-Partition -DriveLetter '{letter}' -Size {target_size} -ErrorAction Stop"
                );
                run_ps(core, &script, 180)?;
                target_size
            };
            #[cfg(target_os = "linux")]
            let size_max = {
                let root = platform::volume_root(letter)?;
                let reserve_name = if is_tail {
                    ".sentinel-tail-guard"
                } else {
                    ".sentinel-op-reserve"
                };
                let reserve_file = root.join(reserve_name);
                if reserve_file.exists() {
                    std::fs::remove_file(&reserve_file).map_err(|e| e.to_string())?;
                } else {
                    return Ok(json!({
                        "status": "already_satisfied",
                        "message": core.t("Geri alınacak koruma rezervi bulunamadı.", "No protection reserve to reclaim was found.")
                    }));
                }
                let (_, size_max, _) = query_linux_bounds(letter)?;
                size_max
            };
            #[cfg(not(any(windows, target_os = "linux")))]
            let size_max = 0u64;
            let key = if is_tail {
                format!("tail:{disk_id}:{letter}")
            } else {
                format!("op:{disk_id}:{letter}")
            };
            lock(&core.store).remove_optimization(&key)?;
            Ok(json!({
                "status": "completed",
                "action": req.action,
                "letter": letter,
                "new_size": size_max,
                "message": if en {
                    format!("Volume {letter} protection space was reclaimed ({size_max} bytes).")
                } else {
                    format!("{letter} bölümündeki koruma alanı geri kazanıldı ({size_max} bayt).")
                }
            }))
        }
        "release_quarantine" => {
            let (disk_id, letter) = split_target(&req.target, en)?;
            let mapped = verify_disk(core, disk_id)?;
            let vol = mapped
                .volumes
                .iter()
                .find(|v| v["letter"] == letter)
                .ok_or(core.t(
                    "Seçilen bölüm diskte bulunamadı.",
                    "The selected volume was not found on the drive.",
                ))?;
            platform::check_filesystem(vol, false)?;
            let root = platform::volume_root(letter)?;
            let removed = crate::surface_heal::release_quarantine_vault(&root)?;
            let key = format!("quarantine:{disk_id}:{letter}");
            lock(&core.store).remove_optimization(&key)?;
            Ok(json!({
                           "status": "completed",
                           "action": "release_quarantine",
                           "letter": letter,
                           "removed_files": removed,
                           "message": if en {
            format!("The quarantine shield on {letter}: was removed ({removed} zone files cleaned).")
            } else {
            format!("{letter}: üzerindeki karantina kalkanı kaldırıldı ({removed} bölge dosyası temizlendi).")
            }
                       }))
        }
        "long_paths" => {
            if req.target != "system" {
                return Err(core
                    .t("Geçersiz uzun yol hedefi.", "Invalid long path target.")
                    .into());
            }
            if !matches!(req.value.as_str(), "enable" | "disable" | "rollback") {
                return Err(core
                    .t("Geçersiz uzun yol değeri.", "Invalid long path value.")
                    .into());
            }
            #[cfg(target_os = "linux")]
            {
                Ok(json!({
                    "status": "completed",
                    "action": "long_paths",
                    "enabled": true,
                    "message": core.t(
                        "Linux çekirdeğinde uzun dosya yolları (PATH_MAX = 4096) doğal olarak etkindir.",
                        "Long file paths (PATH_MAX = 4096) are natively enabled on Linux."
                    )
                }))
            }
            #[cfg(windows)]
            {
                let key = "long_paths:system";
                let target_enable = if req.value == "rollback" {
                    let saved = lock(&core.store).get_optimization(key)?.ok_or(core.t(
                        "Geri alınacak uzun yol kaydı bulunamadı.",
                        "No long path record to roll back was found.",
                    ))?;
                    saved["previous_value"].as_str() == Some("enable")
                } else {
                    req.value == "enable"
                };
                let prev = if set_long_paths_registry(target_enable, en)? {
                    "enable"
                } else {
                    "disable"
                };
                if req.value == "rollback" {
                    lock(&core.store).remove_optimization(key)?;
                } else {
                    lock(&core.store).record_optimization(
                        key,
                        "system",
                        "Windows Uzun Yol Desteği (LongPathsEnabled > 260 karakter)",
                        prev,
                        &req.value,
                    )?;
                }
                Ok(json!({
                    "status": "completed",
                    "action": "long_paths",
                    "enabled": target_enable,
                    "message": if target_enable {
                        core.t("Windows uzun dosya yolu desteği (LongPathsEnabled) etkinleştirildi.", "Windows long path support (LongPathsEnabled) was enabled.")
                    } else {
                        core.t("Windows uzun dosya yolu desteği kapatıldı.", "Windows long path support was turned off.")
                    }
                }))
            }
            #[cfg(not(any(windows, target_os = "linux")))]
            Err("Desteklenmeyen platform.".into())
        }
        "ntfs_8dot3" => {
            if req.target != "system" {
                return Err(core
                    .t("Geçersiz NTFS 8.3 hedefi.", "Invalid NTFS 8.3 target.")
                    .into());
            }
            if !matches!(req.value.as_str(), "disable" | "default" | "rollback") {
                return Err(core
                    .t("Geçersiz NTFS 8.3 ayarı.", "Invalid NTFS 8.3 setting.")
                    .into());
            }
            #[cfg(target_os = "linux")]
            {
                Ok(json!({
                    "status": "completed",
                    "action": "ntfs_8dot3",
                    "value": "native",
                    "message": core.t(
                        "Linux dosya sistemlerinde (ext4/btrfs/xfs) 8.3 kısa ad yükü zaten yoktur; ekstra node_modules hızı için /etc/fstab içinde noatime/relatime kullanabilirsiniz.",
                        "Linux file systems (ext4/btrfs/xfs) have zero 8.3 short-name overhead; use noatime/relatime in /etc/fstab for extra node_modules performance."
                    )
                }))
            }
            #[cfg(windows)]
            {
                let key = "ntfs_8dot3:system";
                let prev_idx = lock(&core.data)["windows"]["system_tuning"]["ntfs_8dot3_creation"]
                    .as_u64()
                    .filter(|v| *v <= 3)
                    .unwrap_or(2)
                    .to_string();
                let target_idx = if req.value == "rollback" {
                    let saved = lock(&core.store).get_optimization(key)?.ok_or(core.t(
                        "Geri alınacak NTFS 8.3 kaydı bulunamadı.",
                        "No NTFS 8.3 record to roll back was found.",
                    ))?;
                    let val = saved["previous_value"].as_str().unwrap_or("2").to_owned();
                    if !matches!(val.as_str(), "0" | "1" | "2" | "3") {
                        return Err(core
                            .t(
                                "Kayıtlı NTFS 8.3 değeri geçersiz.",
                                "The saved NTFS 8.3 value is invalid.",
                            )
                            .into());
                    }
                    val
                } else if req.value == "disable" {
                    "1".into()
                } else {
                    "2".into()
                };
                let out = process::run(
                    &platform::system_executable("fsutil.exe"),
                    &[
                        "behavior".into(),
                        "set".into(),
                        "disable8dot3".into(),
                        target_idx.clone(),
                    ],
                    Duration::from_secs(20),
                    &core.stop,
                )?;
                if out.code != 0 {
                    return Err(if en {
                        format!(
                            "fsutil disable8dot3 failed (code {}): {}",
                            out.code, out.stderr
                        )
                    } else {
                        format!(
                            "fsutil disable8dot3 başarısız (kod {}): {}",
                            out.code, out.stderr
                        )
                    });
                }
                if req.value == "rollback" {
                    lock(&core.store).remove_optimization(key)?;
                } else {
                    lock(&core.store).record_optimization(
                        key,
                        "system",
                        "NTFS 8.3 Kısa Dosya Adı Oluşturma (disable8dot3)",
                        &prev_idx,
                        &target_idx,
                    )?;
                }
                Ok(json!({
                    "status": "completed",
                    "action": "ntfs_8dot3",
                    "value": target_idx,
                    "message": if target_idx == "1" {
                        core.t("NTFS 8.3 kısa dosya adı üretimi tüm birimlerde kapatıldı (node_modules / target hızlandırması).", "NTFS 8.3 short file name generation was turned off on all volumes (speeds up node_modules / target).")
                    } else {
                        core.t("NTFS 8.3 kısa dosya adı ayarı güncellendi.", "The NTFS 8.3 short file name setting was updated.")
                    }
                }))
            }
            #[cfg(not(any(windows, target_os = "linux")))]
            Err("Desteklenmeyen platform.".into())
        }
        "compact_wsl_vhdx" => {
            if req.value != "compact" {
                return Err(core
                    .t(
                        "Geçersiz VHDX sıkıştırma komutu.",
                        "Invalid VHDX compaction command.",
                    )
                    .into());
            }
            let valid_path = crate::dev_workspace::validate_wsl_vhdx_path(&req.target)?;
            #[cfg(target_os = "linux")]
            {
                use std::os::unix::{
                    fs::{MetadataExt, OpenOptionsExt},
                    io::AsRawFd,
                };
                let orig_meta =
                    std::fs::symlink_metadata(&valid_path).map_err(|e| e.to_string())?;
                if orig_meta.file_type().is_symlink() || !orig_meta.file_type().is_file() {
                    return Err("Target image is a symlink or non-regular file; aborted.".into());
                }
                let lock_file = std::fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .custom_flags(libc::O_NOFOLLOW)
                    .open(&valid_path)
                    .map_err(|e| format!("Could not open image for exclusive lock: {e}"))?;
                if unsafe { libc::flock(lock_file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0
                {
                    return Err(
                        "Virtual disk image is currently in use by another process; stop the VM before compacting."
                            .into(),
                    );
                }
                let is_qcow2 = valid_path
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("qcow2"));
                let size_before = if is_qcow2 {
                    orig_meta.len()
                } else {
                    orig_meta.blocks().saturating_mul(512)
                };
                if is_qcow2 {
                    let qimg =
                        crate::linux_priv::find_trusted_binary(&["qemu-img"]).ok_or_else(|| {
                            core.t(
                                "qcow2 sıkıştırması için qemu-img kurulu olmalıdır.",
                                "qemu-img must be installed to compact qcow2 images.",
                            )
                            .to_owned()
                        })?;
                    let info_out = process::run(
                        &qimg,
                        &[
                            "info".into(),
                            "--output=json".into(),
                            valid_path.to_string_lossy().into_owned(),
                        ],
                        Duration::from_secs(30),
                        &core.stop,
                    )?;
                    if info_out.code != 0 {
                        return Err(format!(
                            "qemu-img info failed (code {}): {}",
                            info_out.code, info_out.stderr
                        ));
                    }
                    let info_json: Value = serde_json::from_str(&info_out.stdout)
                        .map_err(|e| format!("Failed to parse qemu-img info JSON: {e}"))?;
                    if info_json["backing-filename"].as_str().is_some()
                        || info_json["snapshots"]
                            .as_array()
                            .is_some_and(|s| !s.is_empty())
                    {
                        return Err(
                            "Refusing to compact qcow2 image with internal snapshots or a backing file to prevent data loss."
                                .into(),
                        );
                    }
                    let parent = valid_path
                        .parent()
                        .ok_or("Could not determine image parent directory.")?;
                    let tmp = parent.join(format!(
                        ".sentinel-compact-{}.qcow2",
                        uuid::Uuid::new_v4().simple()
                    ));
                    // Reserve the temp path exclusively before qemu-img writes to it.
                    let tmp_f = std::fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .mode(0o600)
                        .open(&tmp)
                        .map_err(|e| format!("Could not create temp qcow2 file: {e}"))?;
                    drop(tmp_f);
                    let out = process::run(
                        &qimg,
                        &[
                            "convert".into(),
                            "-O".into(),
                            "qcow2".into(),
                            "-c".into(),
                            valid_path.to_string_lossy().into_owned(),
                            tmp.to_string_lossy().into_owned(),
                        ],
                        Duration::from_secs(600),
                        &core.stop,
                    )?;
                    if out.code != 0 {
                        let _ = std::fs::remove_file(&tmp);
                        return Err(format!(
                            "qemu-img başarısız (kod {}): {}",
                            out.code, out.stderr
                        ));
                    }
                    if unsafe { libc::geteuid() } == 0 {
                        if let Ok(tf) = std::fs::File::open(&tmp) {
                            let _ = unsafe {
                                libc::fchown(tf.as_raw_fd(), orig_meta.uid(), orig_meta.gid())
                            };
                        }
                    }
                    let _ = std::fs::set_permissions(&tmp, orig_meta.permissions());
                    std::fs::rename(&tmp, &valid_path).map_err(|e| {
                        let _ = std::fs::remove_file(&tmp);
                        e.to_string()
                    })?;
                } else {
                    let falloc = crate::linux_priv::find_trusted_binary(&["fallocate"])
                        .ok_or_else(|| {
                            "fallocate utility was not found; cannot dig holes in raw disk image."
                                .to_owned()
                        })?;
                    let out = process::run(
                        &falloc,
                        &[
                            "--dig-holes".into(),
                            valid_path.to_string_lossy().into_owned(),
                        ],
                        Duration::from_secs(300),
                        &core.stop,
                    )?;
                    if out.code != 0 {
                        return Err(format!("fallocate --dig-holes başarısız: {}", out.stderr));
                    }
                }
                drop(lock_file);
                let size_after = std::fs::symlink_metadata(&valid_path)
                    .map(|m| {
                        if is_qcow2 {
                            m.len()
                        } else {
                            m.blocks().saturating_mul(512)
                        }
                    })
                    .unwrap_or(size_before);
                let freed_bytes = size_before.saturating_sub(size_after);
                Ok(json!({
                    "status": "completed",
                    "action": "compact_wsl_vhdx",
                    "path": valid_path.to_string_lossy(),
                    "size_before": size_before,
                    "size_after": size_after,
                    "freed_bytes": freed_bytes,
                    "message": if en {
                        format!("{} compacted ({:.2} GiB → {:.2} GiB).", valid_path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(), size_before as f64 / (1024.0 * 1024.0 * 1024.0), size_after as f64 / (1024.0 * 1024.0 * 1024.0))
                    } else {
                        format!("{} sıkıştırıldı ({:.2} GiB → {:.2} GiB).", valid_path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(), size_before as f64 / (1024.0 * 1024.0 * 1024.0), size_after as f64 / (1024.0 * 1024.0 * 1024.0))
                    }
                }))
            }
            #[cfg(windows)]
            {
                use std::{io::Write, os::windows::fs::OpenOptionsExt, path::PathBuf};
                let size_before =
                    std::fs::metadata(&valid_path)
                        .map(|m| m.len())
                        .map_err(|_| {
                            core.t(
                                "VHDX dosyası boyutu okunamadı.",
                                "Could not read the VHDX file size.",
                            )
                        })?;
                let wsl_out = process::run(
                    &platform::system_executable("wsl.exe"),
                    &["--shutdown".into()],
                    Duration::from_secs(30),
                    &core.stop,
                )?;
                if wsl_out.code != 0 {
                    return Err(format!(
                        "wsl --shutdown failed (code {}): {}",
                        wsl_out.code,
                        wsl_out.stderr.trim()
                    ));
                }
                for _ in 0..15 {
                    if core.stop.load(std::sync::atomic::Ordering::SeqCst) {
                        return Err(process::CANCELLED.into());
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
                let script_dir = if platform::is_admin() {
                    let sys_root =
                        std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
                    let d = PathBuf::from(sys_root).join("Temp");
                    if d.is_dir() && !platform::reparse(&d) {
                        d
                    } else {
                        std::env::temp_dir()
                    }
                } else {
                    std::env::temp_dir()
                };
                let script_path = script_dir.join(format!(
                    "ssd-sentinel-dp-{}.txt",
                    uuid::Uuid::new_v4().simple()
                ));
                struct TempFileGuard(PathBuf);
                impl Drop for TempFileGuard {
                    fn drop(&mut self) {
                        let _ = std::fs::remove_file(&self.0);
                    }
                }
                let _guard = TempFileGuard(script_path.clone());
                let body = format!(
                    "select vdisk file=\"{}\"\r\nattach vdisk readonly\r\ncompact vdisk\r\ndetach vdisk\r\nexit\r\n",
                    valid_path.display()
                );
                // Keep a read-shared handle open so unprivileged processes cannot tamper with the script.
                let mut script_file = std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .share_mode(1) // FILE_SHARE_READ
                    .open(&script_path)
                    .map_err(|e| {
                        if en {
                            format!("Could not create the temporary diskpart script: {e}")
                        } else {
                            format!("diskpart geçici betiği oluşturulamadı: {e}")
                        }
                    })?;
                script_file
                    .write_all(body.as_bytes())
                    .and_then(|()| script_file.flush())
                    .map_err(|e| {
                        if en {
                            format!("Could not write the diskpart script: {e}")
                        } else {
                            format!("diskpart betiği yazılamadı: {e}")
                        }
                    })?;
                let run_res = process::run(
                    &platform::system_executable("diskpart.exe"),
                    &["/s".into(), script_path.to_string_lossy().into_owned()],
                    Duration::from_secs(600),
                    &core.stop,
                );
                drop(script_file);
                let needs_detach = match &run_res {
                    Ok(o) => o.code != 0,
                    Err(_) => true,
                };
                if needs_detach {
                    let detach_path = script_dir.join(format!(
                        "ssd-sentinel-dp-detach-{}.txt",
                        uuid::Uuid::new_v4().simple()
                    ));
                    let _dguard = TempFileGuard(detach_path.clone());
                    let detach_body = format!(
                        "select vdisk file=\"{}\"\r\ndetach vdisk\r\nexit\r\n",
                        valid_path.display()
                    );
                    if let Ok(mut df) = std::fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .share_mode(1)
                        .open(&detach_path)
                    {
                        if df.write_all(detach_body.as_bytes()).is_ok() && df.flush().is_ok() {
                            let no_stop = std::sync::atomic::AtomicBool::new(false);
                            let _ = process::run(
                                &platform::system_executable("diskpart.exe"),
                                &["/s".into(), detach_path.to_string_lossy().into_owned()],
                                Duration::from_secs(30),
                                &no_stop,
                            );
                        }
                    }
                }
                let out = run_res?;
                if out.code != 0 {
                    let detail = if out.stderr.trim().is_empty() {
                        &out.stdout
                    } else {
                        &out.stderr
                    };
                    return Err(if en {
                        format!(
                            "diskpart compact failed (code {}): {}",
                            out.code,
                            detail.chars().take(600).collect::<String>()
                        )
                    } else {
                        format!(
                            "diskpart compact başarısız (kod {}): {}",
                            out.code,
                            detail.chars().take(600).collect::<String>()
                        )
                    });
                }
                let size_after = std::fs::metadata(&valid_path)
                    .map(|m| m.len())
                    .unwrap_or(size_before);
                let freed_bytes = size_before.saturating_sub(size_after);
                Ok(json!({
                                   "status": "completed",
                                   "action": "compact_wsl_vhdx",
                                   "path": valid_path.to_string_lossy(),
                                   "size_before": size_before,
                                   "size_after": size_after,
                                   "freed_bytes": freed_bytes,
                                   "message": if en {
                format!("{} compacted ({:.2} GiB → {:.2} GiB · {:.2} GiB reclaimed).", valid_path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                                       size_before as f64 / (1024.0 * 1024.0 * 1024.0),
                                       size_after as f64 / (1024.0 * 1024.0 * 1024.0),
                                       freed_bytes as f64 / (1024.0 * 1024.0 * 1024.0))
                } else {
                format!("{} sıkıştırıldı ({:.2} GiB → {:.2} GiB · {:.2} GiB geri kazanıldı).", valid_path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                                       size_before as f64 / (1024.0 * 1024.0 * 1024.0),
                                       size_after as f64 / (1024.0 * 1024.0 * 1024.0),
                                       freed_bytes as f64 / (1024.0 * 1024.0 * 1024.0))
                }
                               }))
            }
            #[cfg(not(any(windows, target_os = "linux")))]
            {
                let _ = valid_path;
                Err(core
                    .t(
                        "Bu işlem bu platformda desteklenmiyor.",
                        "This operation is not supported on this platform.",
                    )
                    .into())
            }
        }
        _ => Err(core
            .t(
                "Desteklenmeyen optimizasyon işlemi.",
                "Unsupported optimization action.",
            )
            .into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::Config;
    use std::path::PathBuf;

    #[test]
    fn validate_letter_and_split_target_enforce_syntax() {
        assert!(validate_letter("C", true).is_ok());
        assert!(validate_letter("", true).is_err());
        assert!(validate_letter("C;calc", false).is_err());

        assert_eq!(split_target("disk-1:D", true).unwrap(), ("disk-1", "D"));
        assert!(split_target("disk-1", true).is_err());
        assert!(split_target(":C", true).is_err());
        assert!(split_target("disk-1:..", true).is_err());

        #[cfg(not(windows))]
        {
            assert!(validate_letter("/mnt/nvme", true).is_ok());
            assert_eq!(
                split_target("nvme0:/data", false).unwrap(),
                ("nvme0", "/data")
            );
        }
        #[cfg(windows)]
        {
            assert!(validate_letter("/mnt/nvme", true).is_err());
            assert!(split_target("nvme0:/data", false).is_err());
        }
    }

    #[test]
    fn optimize_request_denies_unknown_fields() {
        let valid: OptimizeRequest = serde_json::from_value(json!({
            "action": "ntfs_trim",
            "target": "system",
            "value": "enable",
            "confirmation": "optimize:ntfs_trim:system"
        }))
        .unwrap();
        assert_eq!(valid.action, "ntfs_trim");

        let unknown = serde_json::from_value::<OptimizeRequest>(json!({
            "action": "ntfs_trim",
            "target": "system",
            "value": "enable",
            "confirmation": "optimize:ntfs_trim:system",
            "extra": true
        }));
        assert!(unknown.is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_block_name_validates_device_leaf() {
        assert_eq!(linux_block_name("/dev/nvme0n1").unwrap(), "nvme0n1");
        assert_eq!(linux_block_name("/dev/dm-0").unwrap(), "dm-0");
        assert!(linux_block_name("/dev/sda;id").is_err());
        assert!(linux_block_name("").is_err());
    }

    #[test]
    fn execute_rejects_unsupported_action_bad_confirmation_and_replay() {
        let data_dir = tempfile::tempdir().unwrap();
        let fixtures = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        let core = Core::new(Config {
            smartctl: PathBuf::from("smartctl"),
            data_dir: data_dir.path().to_path_buf(),
            snapshot_dir: Some(fixtures),
        })
        .unwrap();

        let bad_action = OptimizeRequest {
            action: "drop_tables".into(),
            target: "system".into(),
            value: "1".into(),
            confirmation: "optimize:drop_tables:system".into(),
        };
        assert!(execute(&core, &bad_action).is_err());

        let bad_conf = OptimizeRequest {
            action: "ntfs_trim".into(),
            target: "system".into(),
            value: "enable".into(),
            confirmation: "wrong".into(),
        };
        assert!(execute(&core, &bad_conf).is_err());

        let replay_req = OptimizeRequest {
            action: "ntfs_trim".into(),
            target: "system".into(),
            value: "enable".into(),
            confirmation: "optimize:ntfs_trim:system".into(),
        };
        assert!(execute(&core, &replay_req).is_err());

        core.shutdown();
    }
}
