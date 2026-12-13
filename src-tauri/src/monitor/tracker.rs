//! Per-drive severity classification, transition tracking, and cooldown-deduplicated alert state machine.

use super::webhook::format_drive_line;
use serde_json::Value;
use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Severity {
    Ok = 0,
    Warning = 1,
    Critical = 2,
}

impl Severity {
    pub fn from_status_str(status: &str) -> Self {
        match status {
            "critical" | "failing" => Self::Critical,
            "warning" => Self::Warning,
            _ => Self::Ok,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Warning => "warning",
            Self::Critical => "critical",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct DriveAlertSummary {
    pub key: String,
    pub id: String,
    pub model: String,
    pub device: String,
    pub kind: String,
    pub severity: Severity,
    pub health_percent: Option<f64>,
    pub temperature_c: Option<f64>,
    pub reasons: Vec<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NotificationKind {
    Alert,
    Recovery,
}

impl NotificationKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Alert => "alert",
            Self::Recovery => "recovery",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct WatchNotification {
    pub kind: NotificationKind,
    pub severity: Severity,
    pub summary: String,
    pub drives: Vec<DriveAlertSummary>,
}

#[derive(Clone, Debug)]
struct DriveAlertRecord {
    active: Severity,
    last_alerted: Option<Severity>,
    last_alert_at: Option<Instant>,
}

impl Default for DriveAlertRecord {
    fn default() -> Self {
        Self {
            active: Severity::Ok,
            last_alerted: None,
            last_alert_at: None,
        }
    }
}

/// Stateful per-drive transition + cooldown deduplicator so steady unhealthy polls do not spam
/// webhooks while escalations notify immediately and recoveries emit cleanly when requested.
#[derive(Debug)]
pub struct AlertTracker {
    cooldown: Duration,
    notify_recovery: bool,
    records: HashMap<String, DriveAlertRecord>,
}

impl AlertTracker {
    pub fn new(cooldown: Duration, notify_recovery: bool) -> Self {
        Self {
            cooldown,
            notify_recovery,
            records: HashMap::new(),
        }
    }

    pub fn evaluate(&mut self, report: &Value, now: Instant) -> Vec<WatchNotification> {
        let stale = report["stale"].as_bool().unwrap_or(false);
        let drives = report["drives"].as_array().cloned().unwrap_or_default();

        let mut snapshots = Vec::new();
        if stale || drives.is_empty() {
            snapshots.push(DriveAlertSummary {
                key: "__sentinel__".into(),
                id: "__sentinel__".into(),
                model: "SSD Sentinel".into(),
                device: "all".into(),
                kind: "system".into(),
                severity: Severity::Critical,
                health_percent: None,
                temperature_c: None,
                reasons: vec![if stale {
                    "telemetry_stale".into()
                } else {
                    "no_drives_detected".into()
                }],
            });
            for (key, rec) in &mut self.records {
                if key != "__sentinel__" {
                    rec.active = Severity::Ok;
                }
            }
        } else {
            snapshots.push(DriveAlertSummary {
                key: "__sentinel__".into(),
                id: "__sentinel__".into(),
                model: "SSD Sentinel".into(),
                device: "all".into(),
                kind: "system".into(),
                severity: Severity::Ok,
                health_percent: None,
                temperature_c: None,
                reasons: Vec::new(),
            });
            for (idx, d) in drives.iter().enumerate() {
                let id = d["id"].as_str().unwrap_or("").to_owned();
                let device = d["device"].as_str().unwrap_or("").to_owned();
                let key = if !id.is_empty() {
                    id.clone()
                } else if !device.is_empty() {
                    device.clone()
                } else {
                    format!("drive-{idx}")
                };
                let severity = Severity::from_status_str(d["status"].as_str().unwrap_or("ok"));
                let reasons = d["reasons"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect();
                snapshots.push(DriveAlertSummary {
                    key,
                    id,
                    model: d["model"].as_str().unwrap_or("Unknown").to_owned(),
                    device,
                    kind: d["type"].as_str().unwrap_or("Unknown").to_owned(),
                    severity,
                    health_percent: d["health_percent"].as_f64(),
                    temperature_c: d["temperature_c"].as_f64(),
                    reasons,
                });
            }
        }

        let mut alerted = Vec::new();
        let mut recovered = Vec::new();

        for item in snapshots {
            let rec = self.records.entry(item.key.clone()).or_default();
            match item.severity {
                Severity::Warning | Severity::Critical => {
                    let is_escalation = item.severity > rec.active && rec.active != Severity::Ok;
                    let cooldown_elapsed = rec
                        .last_alert_at
                        .is_none_or(|t| now.duration_since(t) >= self.cooldown);
                    let higher_than_last_sent =
                        rec.last_alerted.is_some_and(|prev| item.severity > prev);

                    let should_send = if is_escalation {
                        true
                    } else if rec.active == Severity::Ok {
                        self.cooldown.is_zero() || cooldown_elapsed || higher_than_last_sent
                    } else {
                        !self.cooldown.is_zero() && cooldown_elapsed
                    };

                    rec.active = item.severity;
                    if should_send {
                        rec.last_alerted = Some(item.severity);
                        rec.last_alert_at = Some(now);
                        alerted.push(item);
                    }
                }
                Severity::Ok => {
                    if rec.active != Severity::Ok {
                        rec.active = Severity::Ok;
                        if self.notify_recovery {
                            recovered.push(item);
                        }
                    }
                }
            }
        }

        let mut out = Vec::new();
        if !alerted.is_empty() {
            let max_sev = alerted
                .iter()
                .map(|d| d.severity)
                .max()
                .unwrap_or(Severity::Warning);
            let details: Vec<String> = alerted.iter().map(format_drive_line).collect();
            out.push(WatchNotification {
                kind: NotificationKind::Alert,
                severity: max_sev,
                summary: format!(
                    "SSD Sentinel [{}]: {}",
                    max_sev.as_str().to_uppercase(),
                    details.join(" | ")
                ),
                drives: alerted,
            });
        }
        if !recovered.is_empty() {
            let details: Vec<String> = recovered.iter().map(format_drive_line).collect();
            out.push(WatchNotification {
                kind: NotificationKind::Recovery,
                severity: Severity::Ok,
                summary: format!("SSD Sentinel [RECOVERED]: {}", details.join(" | ")),
                drives: recovered,
            });
        }
        out
    }
}
