//! Session-only Windows tray alerts. SMART measures drive writes. Process I/O is
//! system-wide (including non-disk I/O), so it can only suggest where to look.
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

const GIB: u128 = 1 << 30;
const LIMIT: u128 = 10 * GIB;
const WINDOW: Duration = Duration::from_secs(300);
const COOLDOWN: Duration = Duration::from_secs(900);

type ProcessKey = (u32, u64); // PID and creation time, to disambiguate PID reuse
type Writers = HashMap<ProcessKey, (u64, String)>;

struct Sample {
    at: Instant,
    totals: HashMap<String, u128>,
    writes: HashMap<ProcessKey, u64>,
}

#[derive(Default)]
pub(super) struct Monitor {
    stamp: String,
    samples: VecDeque<Sample>,
    notified: HashMap<String, Instant>,
}

pub(super) struct Alert {
    model: String,
    bytes: u128,
    seconds: u64,
    writer: Option<String>,
}

impl Alert {
    pub(super) fn body(&self, en: bool) -> String {
        let amount = self.bytes as f64 / GIB as f64;
        let mut text = if en {
            format!(
                "{}: {amount:.1} GiB written in {} s.",
                self.model, self.seconds
            )
        } else {
            format!(
                "{}: {} sn içinde {amount:.1} GiB yazıldı.",
                self.model, self.seconds
            )
        };
        if let Some(name) = &self.writer {
            text.push_str(if en {
                " Top system-wide I/O writer: "
            } else {
                " Sistem genelinde en çok G/Ç yazan: "
            });
            text.push_str(name);
        }
        text
    }
}

impl Monitor {
    pub(super) fn poll(&mut self, enabled: bool, state: &Value) -> Vec<Alert> {
        self.evaluate(enabled, state, Instant::now(), process_writes)
    }

    fn evaluate(
        &mut self,
        enabled: bool,
        state: &Value,
        now: Instant,
        snapshot: impl FnOnce() -> Writers,
    ) -> Vec<Alert> {
        if !enabled || state["source"] != "live" || state["stale"] != false {
            *self = Self::default();
            return vec![];
        }
        let Some(stamp) = state["updated_at"].as_str() else {
            return vec![];
        };
        if self.stamp == stamp
            || self
                .samples
                .back()
                .is_some_and(|s| now.duration_since(s.at) < Duration::from_secs(15))
        {
            return vec![];
        }
        stamp.clone_into(&mut self.stamp);
        self.samples.retain(|s| now.duration_since(s.at) <= WINDOW);
        self.notified
            .retain(|_, t| now.duration_since(*t) < COOLDOWN);
        let mut totals = HashMap::new();
        let mut models = HashMap::new();
        for disk in state["disks"].as_array().into_iter().flatten() {
            if disk["read_incomplete"] == true || disk["stable_identity"] != true {
                continue;
            }
            let Some(id) = disk["id"].as_str().filter(|id| !id.is_empty()) else {
                continue;
            };
            let raw = &disk["metrics"]["written_bytes"];
            let Some(bytes) = raw
                .as_str()
                .and_then(|v| v.parse().ok())
                .or_else(|| raw.as_u64().map(u128::from))
            else {
                continue;
            };
            totals.insert(id.to_owned(), bytes);
            models.insert(id, disk["model"].as_str().unwrap_or(id));
        }
        if totals.is_empty() {
            self.samples.clear();
            return vec![];
        }
        let current = snapshot();
        let mut alerts = Vec::new();
        for (id, &total) in &totals {
            if self.notified.contains_key(id) {
                continue;
            }
            // Never bridge a missing drive or a counter reset.
            let mut newer = total;
            for sample in self.samples.iter().rev() {
                let Some(&previous) = sample.totals.get(id) else {
                    break;
                };
                if previous > newer {
                    break;
                }
                newer = previous;
                let bytes = total - previous;
                if bytes < LIMIT {
                    continue;
                }
                let writer = current
                    .iter()
                    .filter_map(|(key, (value, name))| {
                        let delta = value.checked_sub(*sample.writes.get(key)?)?;
                        (delta > 0).then_some((delta, name))
                    })
                    .max_by_key(|(delta, _)| *delta)
                    .map(|(_, name)| name.clone());
                alerts.push(Alert {
                    model: models[id.as_str()].to_owned(),
                    bytes,
                    seconds: now.duration_since(sample.at).as_secs(),
                    writer,
                });
                self.notified.insert(id.clone(), now);
                break;
            }
        }
        self.samples.push_back(Sample {
            at: now,
            totals,
            writes: current.into_iter().map(|(k, (v, _))| (k, v)).collect(),
        });
        alerts
    }
}

fn process_writes() -> Writers {
    use windows_sys::Win32::{
        Foundation::{CloseHandle, FILETIME, INVALID_HANDLE_VALUE},
        System::{
            Diagnostics::ToolHelp::{
                CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
                TH32CS_SNAPPROCESS,
            },
            Threading::{
                GetProcessIoCounters, GetProcessTimes, OpenProcess, IO_COUNTERS,
                PROCESS_QUERY_LIMITED_INFORMATION,
            },
        },
    };

    let mut writers = Writers::new();
    // SAFETY: the buffers are initialized and sized for ToolHelp. Handles are
    // queried read-only, checked for failure and closed once after use.
    unsafe {
        let list = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if list == INVALID_HANDLE_VALUE {
            return writers;
        }
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut ok = Process32FirstW(list, &mut entry);
        while ok != 0 {
            let pid = entry.th32ProcessID;
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if !handle.is_null() {
                let mut io = IO_COUNTERS::default();
                let mut times = [FILETIME::default(); 4];
                let [start, end, kernel, user] = &mut times;
                if GetProcessTimes(handle, start, end, kernel, user) != 0
                    && GetProcessIoCounters(handle, &mut io) != 0
                {
                    let born =
                        (u64::from(start.dwHighDateTime) << 32) | u64::from(start.dwLowDateTime);
                    let len = entry
                        .szExeFile
                        .iter()
                        .position(|&x| x == 0)
                        .unwrap_or(entry.szExeFile.len());
                    let name = String::from_utf16_lossy(&entry.szExeFile[..len]);
                    writers.insert((pid, born), (io.WriteTransferCount, name));
                }
                CloseHandle(handle);
            }
            ok = Process32NextW(list, &mut entry);
        }
        CloseHandle(list);
    }
    writers
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn live(stamp: u64, gib: u128) -> Value {
        json!({"source":"live", "stale":false, "updated_at":stamp.to_string(),
            "disks":[{"id":"nvme-1","model":"Test drive","stable_identity":true,
            "metrics":{"written_bytes": (gib * GIB).to_string()}}]})
    }

    #[test]
    fn observes_deltas_across_samples_and_suppresses_repeats() {
        let mut monitor = Monitor::default();
        let t = Instant::now();
        let writers = |bytes| {
            Writers::from([
                ((7, 1), (bytes, "writer.exe".to_string())),
                ((8, 2), (999, "idle.exe".to_string())),
            ])
        };
        assert!(monitor
            .evaluate(true, &live(1, 100), t, || writers(1))
            .is_empty());
        assert!(monitor
            .evaluate(
                true,
                &live(2, 104),
                t + Duration::from_secs(60),
                || writers(2)
            )
            .is_empty());
        let alerts = monitor.evaluate(true, &live(3, 110), t + Duration::from_secs(120), || {
            writers(3)
        });
        assert_eq!(alerts.len(), 1);
        assert_eq!(alerts[0].bytes, LIMIT);
        assert_eq!(alerts[0].seconds, 120);
        assert_eq!(alerts[0].writer.as_deref(), Some("writer.exe"));
        assert!(monitor
            .evaluate(
                true,
                &live(4, 150),
                t + Duration::from_secs(180),
                Writers::new
            )
            .is_empty());
        monitor.evaluate(
            true,
            &live(5, 160),
            t + Duration::from_secs(960),
            Writers::new,
        );
        assert_eq!(
            monitor
                .evaluate(
                    true,
                    &live(6, 170),
                    t + Duration::from_secs(1020),
                    Writers::new
                )
                .len(),
            1
        );
    }

    #[test]
    fn write_alert_cooldown_is_per_drive() {
        let mut monitor = Monitor::default();
        let t = Instant::now();
        let drive = |id: &str, model: &str, gib: u128| {
            json!({
                "id": id, "model": model, "stable_identity": true,
                "metrics": {"written_bytes": (gib * GIB).to_string()}
            })
        };
        let state = |sec: u64, a, b| {
            json!({
                "source": "live", "stale": false, "updated_at": sec.to_string(),
                "disks": [drive("nvme-1", "Drive A", a), drive("nvme-2", "Drive B", b)]
            })
        };

        assert!(monitor
            .evaluate(true, &state(0, 100, 100), t, Writers::new)
            .is_empty());

        let alerts = monitor.evaluate(
            true,
            &state(60, 110, 104),
            t + Duration::from_secs(60),
            Writers::new,
        );
        assert_eq!(alerts.len(), 1);
        assert_eq!(alerts[0].model, "Drive A");
        assert_eq!(alerts[0].bytes, LIMIT);
        assert_eq!(alerts[0].seconds, 60);

        let alerts = monitor.evaluate(
            true,
            &state(120, 120, 110),
            t + Duration::from_secs(120),
            Writers::new,
        );
        assert_eq!(alerts.len(), 1);
        assert_eq!(alerts[0].model, "Drive B");
        assert_eq!(alerts[0].bytes, LIMIT);
        assert_eq!(alerts[0].seconds, 120);
    }

    #[test]
    fn disabled_replay_stale_and_duplicate_samples_never_scan_processes() {
        let mut monitor = Monitor::default();
        let t = Instant::now();
        let state = live(1, 100);
        monitor.evaluate(true, &state, t, Writers::new);
        for (enabled, key, val) in [
            (true, "stale", json!(false)),
            (false, "stale", json!(false)),
            (true, "source", json!("replay")),
            (true, "stale", json!(true)),
        ] {
            let mut changed = state.clone();
            changed[key] = val;
            assert!(monitor
                .evaluate(enabled, &changed, t + Duration::from_secs(90), || panic!(
                    "unexpected process read"
                ))
                .is_empty());
        }
        assert!(monitor
            .evaluate(
                true,
                &live(2, 200),
                t + Duration::from_secs(120),
                Writers::new
            )
            .is_empty());
    }

    #[test]
    fn gaps_counter_resets_and_pid_reuse_do_not_create_false_attribution() {
        let mut monitor = Monitor::default();
        let t = Instant::now();
        for (sec, gib) in [(0, 90), (301, 110), (361, 2), (421, 10)] {
            assert!(monitor
                .evaluate(true, &live(sec, gib), t + Duration::from_secs(sec), || {
                    Writers::from([((5, 1), (1, "old".into()))])
                })
                .is_empty());
        }
        let alerts = monitor.evaluate(true, &live(481, 12), t + Duration::from_secs(481), || {
            Writers::from([((5, 2), (500, "new".into()))])
        });
        assert_eq!(alerts.len(), 1);
        assert!(alerts[0].writer.is_none());
    }

    #[test]
    fn never_combines_drives_or_bridges_missing_samples() {
        let mut monitor = Monitor::default();
        let t = Instant::now();
        for (sec, incomplete) in [(0, false), (60, true), (120, false)] {
            let mut state = live(sec, 10 + sec as u128 / 10);
            let mut second = state["disks"][0].clone();
            second["id"] = json!("nvme-2");
            second["metrics"]["written_bytes"] = json!((sec / 10).min(7) * (GIB as u64));
            state["disks"][0]["read_incomplete"] = json!(incomplete);
            state["disks"].as_array_mut().unwrap().push(second);
            assert!(monitor
                .evaluate(true, &state, t + Duration::from_secs(sec), Writers::new)
                .is_empty());
        }
    }

    #[test]
    fn reads_current_process_without_elevation() {
        assert!(process_writes()
            .keys()
            .any(|(pid, _)| *pid == std::process::id()));
    }
}
