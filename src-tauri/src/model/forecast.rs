use chrono::{DateTime, Duration, Utc};
use serde_json::{json, Value};

use super::{unsigned, Disk};

pub(super) fn parse_u128_value(value: &Value) -> Option<u128> {
    value
        .as_str()
        .and_then(|s| s.trim().parse::<u128>().ok())
        .or_else(|| unsigned(value).and_then(|s| s.parse::<u128>().ok()))
}

pub(super) fn parse_counter(sample: &Value, key: &str, low16: bool) -> Option<u64> {
    let raw = sample.get("counters")?.get(key)?;
    let n = parse_u128_value(raw)?;
    if low16 {
        Some((n & 0xffff) as u64)
    } else {
        Some(n.min(u128::from(u64::MAX)) as u64)
    }
}

pub(super) fn parse_counter_delta(
    first: &Value,
    last: &Value,
    key: &str,
    low16: bool,
) -> Option<i64> {
    let a = parse_counter(first, key, low16)?;
    let b = parse_counter(last, key, low16)?;
    let diff = i128::from(b) - i128::from(a);
    Some(diff.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64)
}

fn insufficient_forecast(sample_count: usize, span_hours: f64, base_risk: &str) -> Value {
    json!({
        "ready": false,
        "sample_count": sample_count,
        "span_hours": span_hours,
        "daily_written_gb": Value::Null,
        "estimated_remaining_years": Value::Null,
        "pending_delta_7d": Value::Null,
        "reallocated_delta_7d": Value::Null,
        "uncorrectable_delta_7d": Value::Null,
        "temp_avg_7d": Value::Null,
        "risk_level": base_risk,
        "summary_tr": "Öngörü için en az 1 saat aralıklı 2 ölçüm geçmişi gerekiyor.",
        "advice_tr": "Gerçek SMART ölçümleri geçmişte biriktikçe günlük yazma hızı, tahmini kalan SSD ömrü ve 7 günlük hata eğilimi burada hesaplanır."
    })
}

/// Pure, deterministic predictive health and SSD lifespan forecast derived solely from real
/// SQLite SMART history. Requires at least 2 distinct timestamps at least 1 hour apart; never
/// fabricates projections from insufficient samples.
pub fn compute_health_forecast(disk: &Disk, history: &[Value]) -> Value {
    let mut samples: Vec<(DateTime<Utc>, &Value)> = history
        .iter()
        .filter_map(|v| {
            let ts = v
                .get("time")
                .and_then(Value::as_str)
                .and_then(|s| DateTime::parse_from_rfc3339(s).ok())?
                .with_timezone(&Utc);
            Some((ts, v))
        })
        .collect();
    samples.sort_by_key(|(ts, _)| *ts);

    let mut distinct_ts: Vec<i64> = samples.iter().map(|(ts, _)| ts.timestamp()).collect();
    distinct_ts.dedup();
    let sample_count = samples.len();
    let span_secs = match (samples.first(), samples.last()) {
        (Some((first, _)), Some((last, _))) => {
            last.signed_duration_since(*first).num_seconds().max(0)
        }
        _ => 0,
    };
    let span_hours = ((span_secs as f64 / 3600.0) * 10.0).round() / 10.0;
    let base_risk =
        if disk.health.status == "critical" || disk.health.percent.is_some_and(|p| p <= 20) {
            "critical"
        } else if disk.health.status == "warning" {
            "warning"
        } else {
            "ok"
        };

    if distinct_ts.len() < 2 || span_secs < 3600 {
        return insufficient_forecast(sample_count, span_hours, base_risk);
    }

    let (Some(&(latest_ts, last_7d)), Some(&(_, first_sample))) = (samples.last(), samples.first())
    else {
        return insufficient_forecast(sample_count, span_hours, base_risk);
    };
    let cutoff_7d = latest_ts - Duration::days(7);
    let window_7d: Vec<&(DateTime<Utc>, &Value)> =
        samples.iter().filter(|(ts, _)| *ts >= cutoff_7d).collect();
    let first_7d = if window_7d.len() >= 2 {
        window_7d[0].1
    } else {
        samples
            .iter()
            .rev()
            .find(|(ts, _)| *ts < cutoff_7d)
            .map(|(_, v)| *v)
            .unwrap_or(first_sample)
    };

    let pending_delta_7d = parse_counter_delta(first_7d, last_7d, "197", true).unwrap_or(0);
    let reallocated_delta_7d = parse_counter_delta(first_7d, last_7d, "5", true).unwrap_or(0);
    let uncorrectable_delta_7d = parse_counter_delta(first_7d, last_7d, "198", true)
        .or_else(|| parse_counter_delta(first_7d, last_7d, "media_errors", false))
        .unwrap_or(0);

    let temps: Vec<f64> = window_7d
        .iter()
        .filter_map(|(_, v)| v["temperature_c"].as_f64())
        .filter(|t| t.is_finite() && *t > -50.0 && *t < 150.0)
        .collect();
    let temp_avg_7d = if temps.is_empty() {
        None
    } else {
        let avg = temps.iter().sum::<f64>() / temps.len() as f64;
        Some((avg * 10.0).round() / 10.0)
    };

    let mut written_points = samples
        .iter()
        .rev()
        .filter_map(|(ts, v)| parse_u128_value(&v["written_bytes"]).map(|w| (*ts, w)));
    let latest_written = written_points.next();
    let raw_daily_written_gb = latest_written.and_then(|(end, total)| {
        let (mut start, mut baseline) = (end, total);
        for (ts, bytes) in written_points {
            // A larger earlier reading belongs to the run before the counter reset.
            if bytes > baseline {
                break;
            }
            (start, baseline) = (ts, bytes);
        }
        let seconds = end.signed_duration_since(start).num_seconds();
        if seconds < 3600 {
            return None;
        }
        let days = seconds as f64 / 86_400.0;
        let gb = (total - baseline) as f64 / 1_000_000_000.0;
        let rate = gb / days;
        rate.is_finite().then_some(rate)
    });
    let daily_written_gb = raw_daily_written_gb.map(|g| (g * 100.0).round() / 100.0);

    let is_hdd = disk.kind == "HDD";
    let estimated_remaining_years = if !is_hdd {
        match (disk.health.percent, raw_daily_written_gb) {
            (Some(rem_pct), Some(daily_gb)) if rem_pct > 0 && daily_gb > 0.0 => {
                let used_pct = disk.metrics["percentage_used"]
                    .as_f64()
                    .filter(|v| v.is_finite() && *v > 0.0)
                    .unwrap_or_else(|| f64::from(100u32.saturating_sub(rem_pct)));
                let current_written = parse_u128_value(&disk.metrics["written_bytes"])
                    .or_else(|| latest_written.map(|(_, w)| w));
                if used_pct >= 1.0 {
                    current_written.filter(|w| *w > 0).and_then(|total_w| {
                        let total_gb = total_w as f64 / 1_000_000_000.0;
                        let gb_per_pct = total_gb / used_pct;
                        let remaining_gb = gb_per_pct * f64::from(rem_pct);
                        let years = remaining_gb / daily_gb / 365.25;
                        years
                            .is_finite()
                            .then(|| (years.clamp(0.0, 99.9) * 10.0).round() / 10.0)
                    })
                } else {
                    let hp_points: Vec<(DateTime<Utc>, u64)> = samples
                        .iter()
                        .filter_map(|(ts, v)| v["health_percent"].as_u64().map(|p| (*ts, p)))
                        .collect();
                    match (hp_points.first(), hp_points.last()) {
                        (Some((t0, h0)), Some((t1, h1)))
                            if h0 > h1 && t1.signed_duration_since(*t0).num_seconds() >= 3600 =>
                        {
                            let days =
                                t1.signed_duration_since(*t0).num_seconds() as f64 / 86_400.0;
                            let pct_per_day = (h0 - h1) as f64 / days;
                            let years = f64::from(rem_pct) / pct_per_day / 365.25;
                            years
                                .is_finite()
                                .then(|| (years.clamp(0.0, 99.9) * 10.0).round() / 10.0)
                        }
                        _ => None,
                    }
                }
            }
            _ => None,
        }
    } else {
        None
    };

    let hot_threshold = if is_hdd { 50.0 } else { 55.0 };
    let risk_level = if base_risk == "critical"
        || pending_delta_7d > 0
        || uncorrectable_delta_7d > 0
        || reallocated_delta_7d >= 5
        || estimated_remaining_years.is_some_and(|y| y < 0.5)
    {
        "critical"
    } else if base_risk == "warning"
        || disk.health.percent.is_some_and(|p| p <= 40)
        || reallocated_delta_7d > 0
        || temp_avg_7d.is_some_and(|t| t >= hot_threshold)
        || estimated_remaining_years.is_some_and(|y| y < 2.0)
    {
        "warning"
    } else {
        "ok"
    };

    let (summary_tr, advice_tr): (String, String) = if risk_level == "critical" {
        let mut reasons = Vec::new();
        if pending_delta_7d > 0 {
            reasons.push(format!("son 7 günde +{pending_delta_7d} bekleyen sektör"));
        }
        if uncorrectable_delta_7d > 0 {
            reasons.push(format!(
                "son 7 günde +{uncorrectable_delta_7d} düzeltilemeyen / medya hatası"
            ));
        }
        if reallocated_delta_7d >= 5 {
            reasons.push(format!(
                "son 7 günde +{reallocated_delta_7d} yeniden eşlenen sektör"
            ));
        }
        if let Some(y) = estimated_remaining_years.filter(|y| *y < 0.5) {
            reasons.push(format!("kalan tahmini SSD dayanımı ~{y:.1} yıl"));
        }
        if reasons.is_empty() {
            reasons.push("kritik sağlık eşiği aşıldı".into());
        }
        (
            format!("Yüksek risk tespit edildi: {}.", reasons.join(", ")),
            if is_hdd {
                "Önemli verilerinizi hemen başka bir diske yedekleyin, Tam Yüzey Taraması yapın ve disk değişimini planlayın.".into()
            } else {
                "Önemli verilerinizi hemen başka bir diske yedekleyin ve SSD değişimini planlayın."
                    .into()
            },
        )
    } else if risk_level == "warning" {
        let mut notes = Vec::new();
        if reallocated_delta_7d > 0 {
            notes.push(format!(
                "son 7 günde +{reallocated_delta_7d} yeniden eşlenen sektör"
            ));
        }
        if let Some(y) = estimated_remaining_years.filter(|y| *y < 2.0) {
            notes.push(format!("tahmini kalan dayanım ~{y:.1} yıl"));
        }
        if let Some(t) = temp_avg_7d.filter(|t| *t >= hot_threshold) {
            notes.push(format!("7 günlük ortalama sıcaklık {t:.1} °C"));
        }
        if let Some(gb) = daily_written_gb {
            notes.push(format!("günlük ortalama {gb:.1} GB yazma"));
        }
        let summary = if notes.is_empty() {
            "Diskte yakından izlenmesi gereken uyarı sinyali var.".into()
        } else {
            format!("Dikkat gerektiren eğilim: {}.", notes.join(" · "))
        };
        let advice: String = if temp_avg_7d.is_some_and(|t| t >= hot_threshold) {
            "Kasa içi hava akışını veya M.2 soğutucuyu kontrol edin ve güncel yedeğinizi doğrulayın.".into()
        } else if is_hdd {
            "Güncel yedeğinizi doğrulayın; hata artışı sürerse Tam Yüzey Taraması ve Nokta Atışı Onarım uygulayın.".into()
        } else {
            "Güncel yedeğinizi doğrulayın; gereksiz ağır yazma yüklerini azaltmak SSD ömrünü uzatır.".into()
        };
        (summary, advice)
    } else {
        let summary = match (daily_written_gb, estimated_remaining_years) {
            (Some(gb), Some(years)) => format!(
                "Günlük ortalama {gb:.1} GB yazma hızıyla tahmini kalan dayanım ~{years:.1} yıl; son 7 günde yeni hata yok."
            ),
            (Some(gb), None) => format!(
                "Günlük ortalama {gb:.1} GB yazma ölçüldü; son 7 günde yeni sektör veya medya hatası yok."
            ),
            _ => match temp_avg_7d {
                Some(t) => format!(
                    "Son 7 günde yeni hata artışı gözlenmedi; ortalama çalışma sıcaklığı {t:.1} °C."
                ),
                None => "Son 7 günde yeni hata artışı gözlenmedi; disk eğilimi kararlı.".into(),
            },
        };
        (
            summary,
            "Belirgin bir aşınma veya yüzey riski görünmüyor; düzenli yedekleme alışkanlığını sürdürün.".into(),
        )
    };

    json!({
        "ready": true,
        "sample_count": sample_count,
        "span_hours": span_hours,
        "daily_written_gb": daily_written_gb,
        "estimated_remaining_years": estimated_remaining_years,
        "pending_delta_7d": pending_delta_7d,
        "reallocated_delta_7d": reallocated_delta_7d,
        "uncorrectable_delta_7d": uncorrectable_delta_7d,
        "temp_avg_7d": temp_avg_7d,
        "risk_level": risk_level,
        "summary_tr": summary_tr,
        "advice_tr": advice_tr
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::normalise;

    #[test]
    fn parse_u128_and_counter_deltas_handle_strings_low16_and_resets() {
        assert_eq!(parse_u128_value(&json!(" 12345 ")), Some(12345));
        assert_eq!(parse_u128_value(&json!(67890)), Some(67890));
        assert_eq!(parse_u128_value(&json!(-5)), None);

        let s1 = json!({ "counters": { "5": 0x0002_0003u64, "big": u64::MAX } });
        let s2 = json!({ "counters": { "5": 0x0001_0008u64, "big": u64::MAX - 4 } });
        assert_eq!(parse_counter(&s1, "5", true), Some(3));
        assert_eq!(parse_counter(&s2, "5", true), Some(8));
        assert_eq!(parse_counter_delta(&s1, &s2, "5", true), Some(5));
        assert_eq!(parse_counter_delta(&s1, &s2, "big", false), Some(-4));
    }

    fn forecast_writes(points: &[(i64, Option<&str>)]) -> Value {
        let ssd = normalise(&json!({
            "device": { "protocol": "NVMe", "type": "nvme" },
            "smart_status": { "passed": true },
            "nvme_smart_health_information_log": {
                "percentage_used": 10, "critical_warning": 0, "media_errors": 0,
                "available_spare": 100, "available_spare_threshold": 10
            }
        }));
        let history: Vec<_> = points
            .iter()
            .map(|&(minute, bytes)| {
                let time = DateTime::from_timestamp(minute * 60, 0).unwrap();
                let mut sample = json!({ "time": time.to_rfc3339() });
                if let Some(bytes) = bytes {
                    sample["written_bytes"] = json!(bytes);
                }
                sample
            })
            .collect();
        compute_health_forecast(&ssd, &history)
    }

    #[test]
    fn write_forecast_restarts_at_the_last_decrease() {
        let forecast = forecast_writes(&[
            (0, Some("100000000000")),
            (1440, Some("5000000000")),
            (2880, Some("120000000000")),
        ]);
        assert_eq!(forecast["daily_written_gb"], 115.0);
    }

    #[test]
    fn write_forecast_requires_an_hour_since_the_last_reset() {
        let forecast = forecast_writes(&[
            (0, Some("100000000000")),
            (1440, Some("5000000000")),
            (2880, Some("140000000000")),
            (4320, Some("2000000000")),
            (4379, Some("120000000000")),
        ]);
        assert_eq!(forecast["ready"], true);
        assert_eq!(forecast["daily_written_gb"], Value::Null);
        assert_eq!(forecast["estimated_remaining_years"], Value::Null);
    }

    #[test]
    fn write_forecast_ignores_missing_readings_without_resetting() {
        let first = (0, Some("100000000000"));
        let middle = (1440, Some("105000000000"));
        let last = (2880, Some("120000000000"));
        for points in [[first, middle, last], [first, (1440, None), last]] {
            let forecast = forecast_writes(&points);
            assert_eq!(forecast["daily_written_gb"], 10.0);
            assert!(forecast["estimated_remaining_years"].is_number());
        }
    }

    #[test]
    fn compute_health_forecast_distinguishes_flat_ok_and_degrading_disk() {
        let ssd = normalise(&json!({
            "device": { "name": "/dev/nvme0n1", "type": "nvme", "protocol": "NVMe" },
            "model_name": "Forecast SSD",
            "smart_status": { "passed": true },
            "nvme_smart_health_information_log": {
                "critical_warning": 0,
                "available_spare": 100,
                "available_spare_threshold": 10,
                "percentage_used": 0,
                "media_errors": 0,
                "temperature": 38,
                "data_units_written": 200_000
            }
        }));
        let flat_history = vec![
            json!({
                "time": "2026-12-01T00:00:00Z",
                "health_percent": 100,
                "temperature_c": 37.0,
                "written_bytes": "10000000000",
                "counters": { "media_errors": 0 }
            }),
            json!({
                "time": "2026-12-02T00:00:00Z",
                "health_percent": 100,
                "temperature_c": 39.0,
                "written_bytes": "10000000000",
                "counters": { "media_errors": 0 }
            }),
        ];
        let flat = compute_health_forecast(&ssd, &flat_history);
        assert_eq!(flat["ready"], true);
        assert_eq!(flat["risk_level"], "ok");
        assert_eq!(flat["temp_avg_7d"], 38.0);

        let degrading_history = vec![
            json!({
                "time": "2026-12-01T00:00:00Z",
                "health_percent": 95,
                "temperature_c": 45.0,
                "written_bytes": "10000000000",
                "counters": { "media_errors": 0, "197": 0 }
            }),
            json!({
                "time": "2026-12-02T00:00:00Z",
                "health_percent": 94,
                "temperature_c": 47.0,
                "written_bytes": "20000000000",
                "counters": { "media_errors": 2, "197": 1 }
            }),
        ];
        let degrading = compute_health_forecast(&ssd, &degrading_history);
        assert_eq!(degrading["risk_level"], "critical");
        assert_eq!(degrading["uncorrectable_delta_7d"], 2);
        assert_eq!(degrading["pending_delta_7d"], 1);

        let unsorted_and_outliers = vec![
            json!({
                "time": "2026-12-03T00:00:00Z",
                "temperature_c": 42.0,
                "counters": {}
            }),
            json!({
                "time": "2026-12-01T00:00:00Z",
                "temperature_c": -120.0,
                "counters": {}
            }),
            json!({
                "time": "2026-12-02T00:00:00Z",
                "temperature_c": 220.0,
                "counters": {}
            }),
        ];
        let edge = compute_health_forecast(&ssd, &unsorted_and_outliers);
        assert_eq!(edge["ready"], true);
        assert_eq!(edge["temp_avg_7d"], 42.0);
        assert_eq!(edge["span_hours"], 48.0);
    }
}
