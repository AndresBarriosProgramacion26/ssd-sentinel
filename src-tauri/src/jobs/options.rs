use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

pub const BLOCKS: usize = 200;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Row {
    pub id: String,
    pub name: String,
    pub block_kib: u64,
    pub queue: u64,
    pub threads: u64,
    pub random: bool,
}

#[derive(Clone, Debug)]
pub struct Sample {
    pub path: PathBuf,
    pub offset: u64,
    pub bytes: usize,
}

pub fn engine_info() -> Value {
    if cfg!(windows) {
        json!({"available":true,"name":"SSD Sentinel Direct-I/O (Win32 IOCP)","native":true})
    } else if cfg!(target_os = "linux") {
        #[cfg(target_os = "linux")]
        let name = if crate::io_linux::io_uring_supported() {
            "SSD Sentinel Direct-I/O (Linux io_uring + O_DIRECT)"
        } else {
            "SSD Sentinel Direct-I/O (Linux O_DIRECT)"
        };
        #[cfg(not(target_os = "linux"))]
        let name = "SSD Sentinel Direct-I/O";
        json!({"available":true,"name":name,"native":true})
    } else {
        json!({"available":false,"name":"Desteklenmiyor","native":false})
    }
}

pub fn check_engine() -> Result<(), String> {
    if cfg!(any(windows, target_os = "linux")) {
        Ok(())
    } else {
        Err("Native Direct-I/O hız testi bu platformda desteklenmiyor.".into())
    }
}

fn row(block: u64, queue: u64, threads: u64, random: bool) -> Row {
    let name = format!(
        "{}{}{} Q{queue}T{threads}",
        if random { "RND" } else { "SEQ" },
        if block >= 1024 { block / 1024 } else { block },
        if block >= 1024 { "MiB" } else { "KiB" }
    );
    Row {
        id: name.replace(' ', "-"),
        name,
        block_kib: block,
        queue,
        threads,
        random,
    }
}

pub fn profiles() -> std::collections::BTreeMap<String, Vec<Row>> {
    [
        (
            "standard",
            vec![
                row(1024, 8, 1, false),
                row(1024, 1, 1, false),
                row(4, 32, 1, true),
                row(4, 1, 1, true),
            ],
        ),
        (
            "nvme",
            vec![
                row(1024, 8, 1, false),
                row(128, 32, 1, false),
                row(4, 32, 16, true),
                row(4, 1, 1, true),
            ],
        ),
        ("real", vec![row(1024, 1, 1, false), row(4, 1, 1, true)]),
        ("peak", vec![row(1024, 8, 1, false), row(4, 32, 16, true)]),
        (
            "sustained",
            vec![row(1024, 8, 1, false), row(128, 32, 1, false)],
        ),
    ]
    .into_iter()
    .map(|(k, v)| (k.into(), v))
    .collect()
}

/// Picks the most thorough safe budget (MiB) for a job so users never have to.
///
/// * Recovery deep carving: every free cluster (`0` = full volume, capped in the engine).
/// * Physical scan reads the whole disk regardless; magnetic / isolation: 256 MiB already
///   saturates the per-zone sample clamp.
/// * File read checks: 1 GiB of samples.
/// * Write-verify on SSD: 256 MiB to spare NAND; HDD: 1 GiB.
///
/// Write-based modes are additionally capped to 1/10 of free space (min 64 MiB).
pub fn auto_budget_mib(kind: &str, mode: &str, is_hdd: bool, free_bytes: Option<u64>) -> u64 {
    if kind == "recovery" {
        return 0;
    }
    let wanted: u64 = match mode {
        "physical_scan" | "magnetic_refresh" | "bad_zone_isolate" => 256,
        "data_refresh" if !is_hdd => 256,
        _ => 1024,
    };
    let writes = matches!(
        mode,
        "data_refresh" | "magnetic_refresh" | "bad_zone_isolate"
    );
    match (writes, free_bytes) {
        (true, Some(free)) => wanted.min((free / 10) / (1024 * 1024)).max(64),
        _ => wanted,
    }
}

pub fn validate_options(kind: &str, options: &Value) -> Result<(), String> {
    let Some(map) = options.as_object() else {
        return Err("İş ayarları nesne olmalı.".into());
    };
    let (keys, allowed): (&[&str], Vec<(&str, Vec<Value>)>) = match kind {
        "surface" => (
            &["mode", "size_mib"],
            vec![
                (
                    "mode",
                    vec![
                        json!("read_scan"),
                        json!("targeted_repair"),
                        json!("data_refresh"),
                        json!("physical_scan"),
                        json!("magnetic_refresh"),
                        json!("bad_zone_isolate"),
                    ],
                ),
                (
                    "size_mib",
                    vec![
                        json!("auto"),
                        json!(64),
                        json!(256),
                        json!(512),
                        json!(1024),
                    ],
                ),
            ],
        ),
        "defrag" => (
            &["mode"],
            vec![(
                "mode",
                vec![json!("analyze"), json!("defrag"), json!("consolidate")],
            )],
        ),
        "smart_tier" => (
            &["mode"],
            vec![(
                "mode",
                vec![json!("ssd_extent_optimize"), json!("hdd_outer_optimize")],
            )],
        ),
        "autopilot" => (&["profile"], vec![("profile", vec![json!("auto")])]),
        "recovery" => (
            &["mode", "size_mib"],
            vec![
                (
                    "mode",
                    vec![
                        json!("quick"),
                        json!("deep"),
                        json!("apps_only"),
                        json!("dev"),
                    ],
                ),
                (
                    "size_mib",
                    vec![
                        json!("auto"),
                        json!(256),
                        json!(1024),
                        json!(4096),
                        json!(16384),
                        json!(65536),
                        json!(0),
                    ],
                ),
            ],
        ),
        "benchmark" => (
            &[
                "profile", "mode", "size_mib", "repeats", "seconds", "interval", "data", "row",
            ],
            vec![
                (
                    "profile",
                    vec![
                        json!("standard"),
                        json!("nvme"),
                        json!("real"),
                        json!("peak"),
                        json!("sustained"),
                    ],
                ),
                (
                    "mode",
                    vec![json!("read"), json!("write"), json!("both"), json!("mix")],
                ),
                ("size_mib", vec![json!(256), json!(1024), json!(4096)]),
                ("repeats", vec![json!(1), json!(3), json!(5)]),
                ("seconds", vec![json!(5), json!(10), json!(30)]),
                ("interval", vec![json!(0), json!(5), json!(10)]),
                ("data", vec![json!("random"), json!("zero")]),
            ],
        ),
        _ => return Err("Geçersiz iş türü.".into()),
    };
    let optional_keys: &[&str] = if kind == "surface" {
        &["resume", "start_lba", "end_lba", "allow_raw_remap"]
    } else {
        &[]
    };
    if keys.iter().any(|k| !map.contains_key(*k))
        || map
            .keys()
            .any(|k| !keys.contains(&k.as_str()) && !optional_keys.contains(&k.as_str()))
    {
        return Err("Beklenmeyen / eksik iş ayarı.".into());
    }
    if kind == "surface" {
        if let Some(resume) = map.get("resume") {
            if !resume.is_boolean() {
                return Err("Geçersiz iş ayarı: resume".into());
            }
        }
        if let Some(allow_raw) = map.get("allow_raw_remap") {
            if !allow_raw.is_boolean() {
                return Err("Geçersiz iş ayarı: allow_raw_remap".into());
            }
        }
        let start_lba = match map.get("start_lba") {
            Some(v) => Some(
                v.as_u64()
                    .ok_or_else(|| "Geçersiz iş ayarı: start_lba".to_string())?,
            ),
            None => None,
        };
        let end_lba = match map.get("end_lba") {
            Some(v) => Some(
                v.as_u64()
                    .ok_or_else(|| "Geçersiz iş ayarı: end_lba".to_string())?,
            ),
            None => None,
        };
        if let (Some(s), Some(e)) = (start_lba, end_lba) {
            if e <= s {
                return Err("Geçersiz iş ayarı: end_lba > start_lba olmalıdır.".into());
            }
        }
    }
    for (key, values) in allowed {
        if !values.contains(&options[key]) {
            return Err(format!("Geçersiz iş ayarı: {key}"));
        }
    }
    if kind == "benchmark" {
        let p = profiles();
        let rows = &p[options["profile"].as_str().unwrap_or("")];
        if options["row"] != "all" && !rows.iter().any(|r| options["row"] == r.id) {
            return Err("Geçersiz test satırı.".into());
        }
    }
    Ok(())
}

/// Builds a canonical `benchmark` job options payload matching `validate_options`.
pub fn benchmark_options(profile: &str, mode: &str, size_mib: u64, repeats: u64) -> Value {
    json!({
        "profile": profile,
        "mode": mode,
        "size_mib": size_mib,
        "repeats": repeats,
        "seconds": 5,
        "interval": 0,
        "data": "random",
        "row": "all"
    })
}

/// Builds a canonical `surface` job options payload matching `validate_options`.
pub fn surface_options(mode: &str, resume: Option<bool>) -> Value {
    let mut obj = serde_json::Map::new();
    obj.insert("mode".into(), json!(mode));
    obj.insert("size_mib".into(), json!("auto"));
    if let Some(r) = resume {
        obj.insert("resume".into(), json!(r));
    }
    Value::Object(obj)
}

/// Builds a canonical `recovery` job options payload matching `validate_options`.
pub fn recovery_options(mode: &str) -> Value {
    json!({
        "mode": mode,
        "size_mib": "auto"
    })
}

pub fn command(path: &Path, row: &Row, direction: &str, options: &Value) -> Vec<String> {
    let write = match direction {
        "write" => 100,
        "mix" => 30,
        _ => 0,
    };
    let mut args = vec![
        format!("-b{}K", row.block_kib),
        format!("-o{}", row.queue),
        format!("-t{}", row.threads),
        "-W0".into(),
        "-Su".into(),
        format!("-w{write}"),
        format!("-d{}", options["seconds"]),
        "-L".into(),
        "-Rxml".into(),
    ];
    if row.random {
        args.push("-r".into());
    }
    if write > 0 {
        args.push(
            if options["data"] == "zero" {
                "-Z"
            } else {
                "-Z1M"
            }
            .into(),
        );
    }
    args.push(path.to_string_lossy().into_owned());
    args
}

pub fn parse_benchmark(
    xml: &str,
    path: &Path,
    direction: &str,
    row: &Row,
) -> Result<Value, String> {
    let error = || "DiskSpd XML ölçüm sözleşmesi geçersiz.".to_owned();
    if xml.len() > 8 * 1024 * 1024
        || xml.to_uppercase().contains("<!DOCTYPE")
        || xml.to_uppercase().contains("<!ENTITY")
        || !matches!(direction, "read" | "write" | "mix")
    {
        return Err(error());
    }
    let xml = strip_score(xml).0.trim();
    let doc = roxmltree::Document::parse(xml).map_err(|_| error())?;
    let root = doc.root_element();
    let spans: Vec<_> = root
        .children()
        .filter(|n| n.has_tag_name("TimeSpan"))
        .collect();
    if !root.has_tag_name("Results") || spans.len() != 1 {
        return Err(error());
    }
    let span = spans[0];
    let child_text = |node: roxmltree::Node<'_, '_>, tag: &str| -> Option<String> {
        node.children()
            .find(|n| n.has_tag_name(tag))
            .and_then(|n| n.text())
            .map(str::to_owned)
    };
    let seconds = child_text(span, "TestTimeSeconds")
        .and_then(|s| s.parse::<f64>().ok())
        .filter(|s| s.is_finite() && *s > 0.0)
        .ok_or_else(error)?;
    let targets: Vec<_> = span
        .children()
        .filter(|n| n.has_tag_name("Thread"))
        .flat_map(|t| t.children().filter(|n| n.has_tag_name("Target")))
        .collect();
    if targets.is_empty() || targets.len() > 256 {
        return Err(error());
    }
    let mut totals = [0u128; 4];
    for target in targets {
        let target_path = child_text(target, "Path").ok_or_else(error)?;
        if Path::new(&target_path) != path {
            return Err("Sonuç başka bir hedef dosyaya ait.".into());
        }
        for (i, key) in ["ReadBytes", "WriteBytes", "ReadCount", "WriteCount"]
            .iter()
            .enumerate()
        {
            let s = child_text(target, key).ok_or_else(error)?;
            if s.is_empty() || s.len() > 30 || !s.bytes().all(|b| b.is_ascii_digit()) {
                return Err(error());
            }
            let n = s.parse::<u128>().map_err(|_| error())?;
            totals[i] = totals[i].checked_add(n).ok_or_else(error)?;
        }
    }
    let [read_bytes, write_bytes, reads, writes] = totals;
    if (direction == "read" && (reads == 0 || writes > 0 || write_bytes > 0))
        || (direction == "write" && (writes == 0 || reads > 0 || read_bytes > 0))
        || (direction == "mix" && (reads == 0 || writes == 0))
    {
        return Err(error());
    }
    if reads.checked_mul(u128::from(row.block_kib) * 1024) != Some(read_bytes)
        || writes.checked_mul(u128::from(row.block_kib) * 1024) != Some(write_bytes)
    {
        return Err("Blok boyutu / I/O sayacı uyuşmuyor.".into());
    }
    let tag = format!(
        "Average{}Milliseconds",
        match direction {
            "read" => "Read",
            "write" => "Write",
            _ => "Total",
        }
    );
    let latency = span
        .children()
        .find(|n| n.has_tag_name("Latency"))
        .and_then(|n| child_text(n, &tag));
    let latency_us = if let Some(s) = latency {
        Some(
            s.parse::<f64>()
                .ok()
                .filter(|n| n.is_finite() && *n >= 0.0)
                .ok_or_else(error)?
                * 1000.0,
        )
    } else {
        None
    };
    let mb_s = (read_bytes + write_bytes) as f64 / seconds / 1_000_000.0;
    let iops = (reads + writes) as f64 / seconds;
    if !mb_s.is_finite() || !iops.is_finite() || latency_us.is_some_and(|x| !x.is_finite()) {
        return Err(error());
    }
    Ok(
        json!({"mb_s":mb_s,"iops":iops,"latency_us":latency_us,"seconds":seconds,"read_bytes":read_bytes.to_string(),"write_bytes":write_bytes.to_string()}),
    )
}

pub(super) fn strip_score(xml: &str) -> (&str, Option<u32>) {
    if let Some((body, score)) = xml.trim_end().rsplit_once("Score: ") {
        if let Ok(score) = score.trim().parse::<u32>() {
            return (body, Some(score));
        }
    }
    (xml, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_budget_mib_respects_kind_mode_and_free_space_floor() {
        assert_eq!(auto_budget_mib("recovery", "deep", true, Some(u64::MAX)), 0);
        assert_eq!(auto_budget_mib("surface", "physical_scan", true, None), 256);
        assert_eq!(auto_budget_mib("surface", "data_refresh", false, None), 256);
        assert_eq!(auto_budget_mib("surface", "data_refresh", true, None), 1024);

        let gib = 1024 * 1024 * 1024;
        // 1/10 of 2 GiB is ~204 MiB -> clamps HDD data_refresh down from 1024.
        assert_eq!(
            auto_budget_mib("surface", "data_refresh", true, Some(2 * gib)),
            204
        );
        // Tiny free space enforces 64 MiB minimum.
        assert_eq!(
            auto_budget_mib("surface", "magnetic_refresh", true, Some(100 * 1024 * 1024)),
            64
        );
    }

    #[test]
    fn profiles_and_command_format_expected_arguments() {
        let map = profiles();
        for key in ["standard", "nvme", "real", "peak", "sustained"] {
            assert!(map.contains_key(key), "missing profile {key}");
        }
        let rnd_row = &map["standard"][2];
        assert_eq!(rnd_row.id, "RND4KiB-Q32T1");

        let opts = benchmark_options("standard", "write", 256, 1);
        let write_args = command(Path::new("/tmp/bench.bin"), rnd_row, "write", &opts);
        assert!(write_args.contains(&"-w100".to_string()));
        assert!(write_args.contains(&"-r".to_string()));
        assert!(write_args.contains(&"-Z1M".to_string()));

        let read_args = command(
            Path::new("/tmp/bench.bin"),
            &map["standard"][0],
            "read",
            &opts,
        );
        assert!(read_args.contains(&"-w0".to_string()));
        assert!(!read_args.contains(&"-r".to_string()));
        assert!(!read_args.contains(&"-Z1M".to_string()));
    }

    #[test]
    fn strip_score_and_parse_benchmark_validate_xml_contract() {
        assert_eq!(
            strip_score("<Results/>\nScore: 95 "),
            ("<Results/>\n", Some(95))
        );
        assert_eq!(strip_score("<Results/>"), ("<Results/>", None));

        let row = &profiles()["standard"][0];
        let target = Path::new("/tmp/ssd_bench.bin");
        let valid_xml = r#"<Results>
            <TimeSpan>
                <TestTimeSeconds>2.0</TestTimeSeconds>
                <Thread><Target>
                    <Path>/tmp/ssd_bench.bin</Path>
                    <ReadBytes>2097152</ReadBytes>
                    <WriteBytes>0</WriteBytes>
                    <ReadCount>2</ReadCount>
                    <WriteCount>0</WriteCount>
                </Target></Thread>
                <Latency><AverageReadMilliseconds>0.5</AverageReadMilliseconds></Latency>
            </TimeSpan>
        </Results>Score: 100"#;
        let parsed = parse_benchmark(valid_xml, target, "read", row).unwrap();
        assert_eq!(parsed["read_bytes"], "2097152");
        assert_eq!(parsed["latency_us"], 500.0);

        assert!(parse_benchmark(valid_xml, Path::new("/tmp/other.bin"), "read", row).is_err());
        assert!(parse_benchmark(
            &valid_xml.replace("2097152", "2097153"),
            target,
            "read",
            row
        )
        .is_err());
        assert!(
            parse_benchmark(&format!("<!DOCTYPE foo>{valid_xml}"), target, "read", row).is_err()
        );
    }
}
