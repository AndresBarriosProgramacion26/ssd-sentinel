//! Watchdog daemon configuration and CLI flag parsing (`--interval`, thresholds, `--webhook`).

use super::{validate_webhook_url, ParsedWebhookUrl, WebhookFormat};
use crate::cli;

#[derive(Clone, Debug)]
pub struct WatchConfig {
    pub interval_secs: u64,
    pub warn_temp: f64,
    pub crit_temp: f64,
    pub min_health: f64,
    pub webhook: Option<ParsedWebhookUrl>,
    pub webhook_format: WebhookFormat,
    pub telegram_chat_id: Option<String>,
    pub cooldown_secs: u64,
    pub notify_recovery: bool,
    pub once: bool,
    pub json: bool,
}

pub fn parse_watch_config(args: &[String], json: bool) -> Result<WatchConfig, String> {
    let interval_secs = cli::parse_u64_flag(args, "--interval", 60)?;
    if interval_secs == 0 {
        return Err("--interval must be >= 1 second".into());
    }
    let (warn_temp, crit_temp, min_health) = cli::parse_check_thresholds(args)?;
    let webhook = match cli::find_flag_value(args, "--webhook")? {
        Some(raw) => Some(validate_webhook_url(&raw)?),
        None => None,
    };
    let webhook_format = match cli::find_flag_value(args, "--webhook-format")? {
        Some(raw) => WebhookFormat::parse(&raw)?,
        None => WebhookFormat::Generic,
    };
    let telegram_chat_id = cli::find_flag_value(args, "--telegram-chat-id")?;
    if webhook_format == WebhookFormat::Telegram
        && telegram_chat_id
            .as_deref()
            .is_none_or(|id| id.trim().is_empty())
    {
        return Err("--telegram-chat-id is required when --webhook-format=telegram".into());
    }
    let cooldown_secs = cli::parse_u64_flag(args, "--cooldown", 900)?;
    let notify_recovery = cli::has_flag(args, "--notify-recovery");
    let once = cli::has_flag(args, "--once");

    Ok(WatchConfig {
        interval_secs,
        warn_temp,
        crit_temp,
        min_health,
        webhook,
        webhook_format,
        telegram_chat_id,
        cooldown_secs,
        notify_recovery,
        once,
        json,
    })
}

#[cfg(test)]
mod tests {
    use super::super::sleep_interruptible;
    use super::*;
    use std::{
        sync::atomic::AtomicBool,
        time::{Duration, Instant},
    };

    fn vecs(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn parse_watch_config_applies_defaults_and_rejects_invalid_telegram_or_interval() {
        let def = parse_watch_config(&[], false).unwrap();
        assert_eq!(def.interval_secs, 60);
        assert_eq!(def.cooldown_secs, 900);
        assert!(def.webhook.is_none());
        assert_eq!(def.webhook_format, WebhookFormat::Generic);
        assert!(!def.notify_recovery);
        assert!(!def.once);
        assert!(!def.json);

        assert!(parse_watch_config(&vecs(&["--interval", "0"]), false).is_err());
        assert!(parse_watch_config(&vecs(&["--webhook-format", "telegram"]), false).is_err());
        assert!(parse_watch_config(
            &vecs(&["--webhook-format", "telegram", "--telegram-chat-id", "   "]),
            false
        )
        .is_err());

        let tg = parse_watch_config(
            &vecs(&[
                "--webhook",
                "https://api.telegram.org/bot123/sendMessage",
                "--webhook-format",
                "telegram",
                "--telegram-chat-id",
                "999",
                "--cooldown",
                "120",
                "--notify-recovery",
                "--once",
            ]),
            true,
        )
        .unwrap();
        assert!(tg.webhook.is_some());
        assert_eq!(tg.webhook_format, WebhookFormat::Telegram);
        assert_eq!(tg.telegram_chat_id.as_deref(), Some("999"));
        assert_eq!(tg.cooldown_secs, 120);
        assert!(tg.notify_recovery);
        assert!(tg.once);
        assert!(tg.json);
    }

    #[test]
    fn sleep_interruptible_wakes_immediately_when_stop_is_set() {
        let start = Instant::now();
        sleep_interruptible(Duration::from_secs(10), &AtomicBool::new(true));
        assert!(start.elapsed() < Duration::from_millis(500));
    }
}
