use std::{
    io::{Read, Seek, SeekFrom},
    path::Path,
    process::{Child, Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

pub const CANCELLED: &str = "İşlem iptal edildi.";
pub struct Output {
    pub code: u32,
    pub stdout: String,
    pub stderr: String,
}

struct OwnedChild(Child);
impl Drop for OwnedChild {
    fn drop(&mut self) {
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            let _ = self.0.kill();
        }
        let _ = self.0.wait();
    }
}

pub fn run(
    program: &Path,
    args: &[String],
    timeout: Duration,
    cancel: &AtomicBool,
) -> Result<Output, String> {
    if cancel.load(Ordering::SeqCst) {
        return Err(CANCELLED.into());
    }
    let mut out = tempfile::tempfile().map_err(|e| e.to_string())?;
    let mut errors = tempfile::tempfile().map_err(|e| e.to_string())?;
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(out.try_clone().map_err(|e| e.to_string())?)
        .stderr(errors.try_clone().map_err(|e| e.to_string())?);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    let mut child = OwnedChild(
        command
            .spawn()
            .map_err(|e| format!("{} başlatılamadı: {e}", program.display()))?,
    );
    let deadline = Instant::now().checked_add(timeout);
    let status = loop {
        if cancel.load(Ordering::SeqCst) {
            return Err(CANCELLED.into());
        }
        if deadline.is_some_and(|d| Instant::now() >= d) {
            return Err("İşlem zaman aşımına uğradı; alt süreç durduruldu.".into());
        }
        let total_bytes = out
            .metadata()
            .map_err(|e| e.to_string())?
            .len()
            .saturating_add(errors.metadata().map_err(|e| e.to_string())?.len());
        if total_bytes > 8 * 1024 * 1024 {
            return Err("Süreç çıktısı 8 MiB sınırını aştı.".into());
        }
        if let Some(status) = child.0.try_wait().map_err(|e| e.to_string())? {
            break status;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let read = |file: &mut std::fs::File| -> Result<String, String> {
        let size = file.metadata().map_err(|e| e.to_string())?.len();
        if size > 8 * 1024 * 1024 {
            return Err("Çıktı boyut sınırını aştı.".into());
        }
        file.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
        let mut bytes = Vec::new();
        file.take(8 * 1024 * 1024 + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| e.to_string())?;
        if bytes.len() > 8 * 1024 * 1024 {
            return Err("Output exceeded 8 MiB limit.".into());
        }
        Ok(String::from_utf8_lossy(&bytes)
            .trim_start_matches('\u{feff}')
            .to_owned())
    };
    Ok(Output {
        code: status.code().unwrap_or(-1) as u32,
        stdout: read(&mut out)?,
        stderr: read(&mut errors)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn run_captures_stdout_stderr_and_respects_cancel_timeout_and_duration_max() {
        let sh = Path::new("/bin/sh");
        let cancel = AtomicBool::new(false);
        let ok = run(
            sh,
            &["-c".into(), "printf out; printf err >&2".into()],
            Duration::from_secs(5),
            &cancel,
        )
        .unwrap();
        assert_eq!(ok.code, 0);
        assert_eq!(ok.stdout, "out");
        assert_eq!(ok.stderr, "err");

        let cancelled_flag = AtomicBool::new(true);
        let canceled_err = run(
            sh,
            &["-c".into(), "true".into()],
            Duration::from_secs(5),
            &cancelled_flag,
        )
        .err()
        .unwrap();
        assert_eq!(canceled_err, CANCELLED);

        let timeout_err = run(
            sh,
            &["-c".into(), "sleep 5".into()],
            Duration::from_millis(100),
            &cancel,
        )
        .err()
        .unwrap();
        assert!(timeout_err.contains("zaman aşımına"), "err: {timeout_err}");

        let max_ok = run(sh, &["-c".into(), "true".into()], Duration::MAX, &cancel).unwrap();
        assert_eq!(max_ok.code, 0);
    }

    #[test]
    fn run_returns_cancelled_immediately_before_spawning() {
        let cancel = AtomicBool::new(true);
        let err = run(
            Path::new("nonexistent-sentinel-helper"),
            &[],
            Duration::from_secs(1),
            &cancel,
        )
        .err()
        .unwrap();
        assert_eq!(err, CANCELLED);
    }
}
