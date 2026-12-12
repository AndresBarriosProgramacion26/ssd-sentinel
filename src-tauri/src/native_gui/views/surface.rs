use crate::core::JobRequest;
use crate::i18n::pick;
use crate::native_gui::{
    modal::PendingManifest,
    theme::{self, Palette},
    views::{active_job, selected_volume, UiAppState, UiCommand},
};
use egui::{CornerRadius, Rect, RichText, Sense, Vec2};
use egui_plot::{Bar, BarChart, Plot};
use serde_json::Value;

pub(crate) fn benchmark_options_for_mode(bench_mode: &str) -> Value {
    match bench_mode {
        "sustained" => crate::jobs::benchmark_options("sustained", "both", 1024, 3),
        "peak" => crate::jobs::benchmark_options("peak", "read", 256, 3),
        _ => crate::jobs::benchmark_options("standard", "read", 256, 3),
    }
}

pub(crate) type BenchRow = (String, Option<f64>, Option<f64>, Option<f64>);

pub(crate) fn extract_benchmark_rows(job: &Value) -> Vec<BenchRow> {
    if let Some(results) = job["results"].as_array().filter(|a| !a.is_empty()) {
        return results
            .iter()
            .map(|r| {
                let name = r["row"]["name"]
                    .as_str()
                    .or_else(|| r["row"]["id"].as_str())
                    .unwrap_or("—");
                let dir = r["direction"].as_str().unwrap_or("");
                let label = if dir.is_empty() {
                    name.to_owned()
                } else {
                    format!("{name} ({dir})")
                };
                let mb_s = r["best"]["mb_s"].as_f64();
                let iops = r["best"]["iops"].as_f64();
                let latency_ms = r["best"]["latency_us"]
                    .as_f64()
                    .map(|us| us / 1000.0)
                    .or_else(|| r["best"]["latency_ms"].as_f64());
                (label, mb_s, iops, latency_ms)
            })
            .collect();
    }
    job["rows"]
        .as_array()
        .map(|rows| {
            rows.iter()
                .map(|r| {
                    let label = r["label"].as_str().unwrap_or("—").to_owned();
                    let mb_s = r["mb_s"].as_f64();
                    let iops = r["iops"].as_f64();
                    let latency_ms = r["latency_ms"].as_f64();
                    (label, mb_s, iops, latency_ms)
                })
                .collect()
        })
        .unwrap_or_default()
}

pub(crate) fn surface_cell_info<'a>(
    blk: Option<&'a Value>,
    p: &Palette,
) -> (&'a str, egui::Color32, Option<f64>) {
    let st = blk
        .and_then(|b| b["status"].as_str())
        .unwrap_or("unscanned");
    let fill = match st {
        "fast" | "normal" | "ok" | "repaired" | "healed" => p.ok,
        "slow" | "weak" | "warning" | "relocated" => p.warn,
        "bad" | "error" | "quarantined" | "dead" => p.crit,
        _ => p.card_alt,
    };
    let ms = blk.and_then(|b| b["latency_ms"].as_f64().or_else(|| b["ms"].as_f64()));
    (st, fill, ms)
}

pub fn show(
    ui: &mut egui::Ui,
    state: &Value,
    disk: Option<&Value>,
    ui_state: &mut UiAppState,
    p: &Palette,
    en: bool,
    tx: &mut Vec<UiCommand>,
) {
    let Some(disk) = disk else {
        ui.label(pick(en, "Disk seçilmedi.", "No drive selected."));
        return;
    };
    let disk_id = disk["id"].as_str().unwrap_or("").to_owned();
    let busy = active_job(state);
    let vol = selected_volume(disk, ui_state);

    // 1. Benchmark Runner & Results
    theme::card_frame(p).show(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.heading(
                RichText::new(pick(
                    en,
                    "Hız Testi (io_uring / O_DIRECT)",
                    "Storage Benchmark (io_uring / O_DIRECT)",
                ))
                .strong(),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add_enabled(
                        !busy && vol.is_some(),
                        egui::Button::new(pick(en, "Hız Testini Başlat", "Run Benchmark")),
                    )
                    .clicked()
                {
                    if let Some(ref letter) = vol {
                        let opts = benchmark_options_for_mode(&ui_state.bench_mode);
                        ui_state.modal = Some(PendingManifest::job(
                            disk,
                            JobRequest {
                                kind: "benchmark".into(),
                                disk_id: disk_id.clone(),
                                letter: letter.clone(),
                                options: opts,
                                confirmation: String::new(),
                            },
                            en,
                        ));
                    }
                }
                for (id, lbl) in [
                    ("sustained", pick(en, "Sürekli / SLC", "Sustained / SLC")),
                    ("peak", pick(en, "Tepe Okuma", "Peak NVMe")),
                    ("standard", pick(en, "Standart", "Standard")),
                ] {
                    if ui
                        .selectable_label(ui_state.bench_mode == id, lbl)
                        .clicked()
                    {
                        ui_state.bench_mode = id.to_owned();
                    }
                }
            });
        });

        let cur_job = &state["job"];
        let active_bench = if cur_job["kind"] == "benchmark" {
            Some(cur_job)
        } else {
            ui_state.bench_jobs.as_array().and_then(|a| a.first())
        };
        if let Some(bj) = active_bench {
            let rows = extract_benchmark_rows(bj);
            if !rows.is_empty() {
                ui.add_space(8.0);
                ui.columns(2, |cols| {
                    egui::Grid::new("bench_rows")
                        .striped(true)
                        .num_columns(4)
                        .spacing([14.0, 4.0])
                        .show(&mut cols[0], |ui| {
                            ui.label(
                                RichText::new(pick(en, "Profil", "Profile"))
                                    .strong()
                                    .size(12.0),
                            );
                            ui.label(RichText::new("MB/s").strong().size(12.0));
                            ui.label(RichText::new("IOPS").strong().size(12.0));
                            ui.label(RichText::new("Lat (ms)").strong().size(12.0));
                            ui.end_row();
                            for (label, mb_s, iops, latency_ms) in &rows {
                                ui.label(label.as_str());
                                ui.label(mb_s.map_or("—".into(), |v| format!("{v:.1}")));
                                ui.label(iops.map_or("—".into(), |v| format!("{v:.0}")));
                                ui.label(latency_ms.map_or("—".into(), |v| format!("{v:.2}")));
                                ui.end_row();
                            }
                        });
                    let bars: Vec<Bar> = rows
                        .iter()
                        .enumerate()
                        .filter_map(|(i, (label, mb_s, _, _))| {
                            let mb = (*mb_s)?;
                            Some(Bar::new(i as f64, mb).name(label.clone()))
                        })
                        .collect();
                    Plot::new("bench_bar_plot")
                        .height(150.0)
                        .allow_drag(false)
                        .allow_zoom(false)
                        .show(&mut cols[1], |plot_ui| {
                            plot_ui.bar_chart(BarChart::new(bars).color(p.accent).width(0.6));
                        });
                });
            }
        }
    });

    ui.add_space(10.0);

    // 2. Surface Verification, LBA Map (200 zones), Checkpoint & Targeted Repair
    theme::card_frame(p).show(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.heading(
                RichText::new(pick(
                    en,
                    "Yüzey Doğrulama ve Nokta Atışı Onarım",
                    "Surface Scan & Targeted Repair",
                ))
                .strong(),
            );
            let is_hdd = disk["type"].as_str() == Some("HDD");
            let raw_mode = matches!(
                ui_state.surface_mode.as_str(),
                "physical_scan" | "magnetic_refresh" | "bad_zone_isolate"
            );
            let surface_target = vol.clone().or_else(|| {
                if raw_mode {
                    disk["device"]
                        .as_str()
                        .filter(|d| d.starts_with("/dev/"))
                        .map(str::to_owned)
                } else {
                    None
                }
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add_enabled(
                        !busy && surface_target.is_some(),
                        egui::Button::new(pick(en, "Taramayı Başlat", "Start Surface Job")),
                    )
                    .clicked()
                {
                    if let Some(ref letter) = surface_target {
                        ui_state.modal = Some(PendingManifest::job(
                            disk,
                            JobRequest {
                                kind: "surface".into(),
                                disk_id: disk_id.clone(),
                                letter: letter.clone(),
                                options: crate::jobs::surface_options(&ui_state.surface_mode, None),
                                confirmation: String::new(),
                            },
                            en,
                        ));
                    }
                }
                let mut modes: Vec<(&str, &str)> = vec![
                    ("magnetic_refresh", pick(en, "Sektör Onar", "Sector Repair")),
                    ("targeted_repair", pick(en, "FS Kontrol", "FS Check")),
                    ("data_refresh", pick(en, "Veri Yenile", "Data Refresh")),
                    (
                        "physical_scan",
                        pick(en, "Tam Sektör (R/O)", "Physical Scan"),
                    ),
                    ("read_scan", pick(en, "Hızlı Doğrulama", "Read Scan")),
                ];
                if is_hdd {
                    modes.insert(
                        0,
                        (
                            "bad_zone_isolate",
                            pick(en, "Ölü Bölge Kapat", "Isolate Dead Zones"),
                        ),
                    );
                }
                for (id, lbl) in modes {
                    if ui
                        .selectable_label(ui_state.surface_mode == id, lbl)
                        .clicked()
                    {
                        ui_state.surface_mode = id.to_owned();
                    }
                }
            });
        });

        if ui_state.checkpoint.is_object() {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                theme::badge(
                    ui,
                    pick(
                        en,
                        "Kayıtlı Duraklatma Noktası Var",
                        "Saved Checkpoint Available",
                    ),
                    p.warn,
                );
                if ui
                    .small_button(pick(en, "Noktayı Temizle", "Clear Checkpoint"))
                    .clicked()
                {
                    tx.push(UiCommand::ClearCheckpoint(disk_id.clone()));
                }
            });
        }

        let cur_job = &state["job"];
        let active_surface = if cur_job["kind"] == "surface" {
            Some(cur_job)
        } else {
            ui_state.surface_jobs.as_array().and_then(|a| a.first())
        };
        if let Some(sj) = active_surface {
            let blocks = sj["blocks"].as_array().cloned().unwrap_or_default();
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(pick(
                        en,
                        "200-Zon LBA Yüzey Haritası",
                        "200-Zone LBA Surface Heatmap",
                    ))
                    .size(12.5)
                    .strong(),
                );
                theme::badge(ui, pick(en, "Sağlam", "OK"), p.ok);
                theme::badge(ui, pick(en, "Yavaş / Zayıf", "Slow / Weak"), p.warn);
                theme::badge(ui, pick(en, "Bozuk", "Bad"), p.crit);
            });
            ui.add_space(4.0);
            let cols_n = 25usize;
            let rows_n = 8usize;
            let cell = 18.0f32;
            let gap = 3.0f32;
            let total_w = cols_n as f32 * (cell + gap);
            let total_h = rows_n as f32 * (cell + gap);
            let (rect, resp) = ui.allocate_exact_size(Vec2::new(total_w, total_h), Sense::hover());
            let painter = ui.painter();
            let mut hovered_tip: Option<String> = None;
            let pointer = resp.hover_pos();

            for idx in 0..200usize {
                let r = idx / cols_n;
                let c = idx % cols_n;
                let x = rect.left() + c as f32 * (cell + gap);
                let y = rect.top() + r as f32 * (cell + gap);
                let crect = Rect::from_min_size(egui::pos2(x, y), Vec2::splat(cell));
                let blk = blocks.get(idx);
                let (st, fill, lat_ms) = surface_cell_info(blk, p);
                painter.rect_filled(crect, CornerRadius::same(3), fill);
                if let Some(pos) = pointer {
                    if crect.contains(pos) {
                        let ms = lat_ms.map_or("—".into(), |m| format!("{m:.2} ms"));
                        hovered_tip = Some(format!("Zone #{idx}: {st} · {ms}"));
                    }
                }
            }
            if let Some(tip) = hovered_tip {
                resp.on_hover_text(tip);
            }
            let rs = &sj["repair_summary"];
            if let Some(scope) = rs["scope"].as_str().filter(|s| !s.is_empty()) {
                ui.add_space(6.0);
                ui.label(RichText::new(scope).size(12.0));
            }
            if let Some(diag_title) = rs["diagnosis"]["title"].as_str().filter(|s| !s.is_empty()) {
                ui.label(RichText::new(diag_title).strong().size(12.5));
                if let Some(diag_adv) = rs["diagnosis"]["advice"].as_str() {
                    ui.label(RichText::new(diag_adv).size(12.0));
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn native_gui_benchmark_and_surface_options_pass_validation() {
        for mode in ["standard", "peak", "sustained"] {
            let opts = benchmark_options_for_mode(mode);
            crate::jobs::validate_options("benchmark", &opts)
                .unwrap_or_else(|e| panic!("benchmark mode {mode} invalid: {e}"));
        }
        for mode in [
            "read_scan",
            "physical_scan",
            "data_refresh",
            "targeted_repair",
            "magnetic_refresh",
            "bad_zone_isolate",
        ] {
            let opts = crate::jobs::surface_options(mode, None);
            crate::jobs::validate_options("surface", &opts)
                .unwrap_or_else(|e| panic!("surface mode {mode} invalid: {e}"));
        }
    }

    #[test]
    fn extract_benchmark_rows_reads_results_and_legacy_rows() {
        let job = json!({
            "results": [{
                "row": { "id": "SEQ1MiB-Q8T1", "name": "SEQ1MiB Q8T1" },
                "direction": "read",
                "best": { "mb_s": 3500.0, "iops": 3500.0, "latency_us": 285.0 }
            }]
        });
        let rows = extract_benchmark_rows(&job);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].0, "SEQ1MiB Q8T1 (read)");
        assert_eq!(rows[0].1, Some(3500.0));
        assert_eq!(rows[0].2, Some(3500.0));
        assert!((rows[0].3.unwrap() - 0.285).abs() < 1e-9);

        let legacy = json!({
            "rows": [{ "label": "Legacy", "mb_s": 500.0, "iops": 12000.0, "latency_ms": 1.25 }]
        });
        let legacy_rows = extract_benchmark_rows(&legacy);
        assert_eq!(legacy_rows.len(), 1);
        assert_eq!(legacy_rows[0].0, "Legacy");
        assert_eq!(legacy_rows[0].3, Some(1.25));
    }

    #[test]
    fn surface_cell_info_maps_statuses_and_latency_ms() {
        let p = Palette::dark();
        for status in ["fast", "normal", "ok", "repaired", "healed"] {
            let blk = json!({ "status": status, "latency_ms": 2.4 });
            let (st, fill, ms) = surface_cell_info(Some(&blk), &p);
            assert_eq!(st, status);
            assert_eq!(fill, p.ok);
            assert_eq!(ms, Some(2.4));
        }
        for status in ["slow", "weak", "warning", "relocated"] {
            let blk = json!({ "status": status, "latency_ms": 42.0 });
            let (_, fill, _) = surface_cell_info(Some(&blk), &p);
            assert_eq!(fill, p.warn);
        }
        for status in ["bad", "error", "quarantined", "dead"] {
            let blk = json!({ "status": status, "ms": 120.5 });
            let (_, fill, ms) = surface_cell_info(Some(&blk), &p);
            assert_eq!(fill, p.crit);
            assert_eq!(ms, Some(120.5));
        }
        let (st, fill, ms) = surface_cell_info(None, &p);
        assert_eq!(st, "unscanned");
        assert_eq!(fill, p.card_alt);
        assert_eq!(ms, None);
    }
}
