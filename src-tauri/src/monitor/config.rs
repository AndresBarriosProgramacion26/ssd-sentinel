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
