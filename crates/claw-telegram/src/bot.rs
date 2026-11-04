//! Telegram bot implementation
//!
//! Provides Telegram Bot API integration for the Claw kernel.

use async_trait::async_trait;
use claw_api::{Channel, Result};
use claw_config::constants::{
    HTTP_CONNECT_TIMEOUT_SECS, HTTP_REQUEST_TIMEOUT_SECS, TELEGRAM_API_URL_TEMPLATE,
};
use reqwest::Client;
use serde_json::json;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tracing::{error, info};

/// Telegram bot
pub struct TelegramBot {
    token: String,
    chat_id: String,
    active: AtomicBool,
    client: Client,
}

impl TelegramBot {
    /// Create a new Telegram bot
    #[must_use]
    ///
    /// # Panics
    ///
    /// 如果无法构建 HTTP 客户端，此函数会 panic。
    pub fn new(token: String, chat_id: String) -> Self {
        Self {
            token,
            chat_id,
            active: AtomicBool::new(false),
            client: Client::builder()
                .timeout(Duration::from_secs(HTTP_REQUEST_TIMEOUT_SECS))
                .connect_timeout(Duration::from_secs(HTTP_CONNECT_TIMEOUT_SECS))
                .build()
                .expect("Failed to build HTTP client"),
        }
    }

    /// Get the Telegram Bot API base URL
    fn api_url(&self) -> String {
        TELEGRAM_API_URL_TEMPLATE.replace("{}", &self.token)
    }
}
#[async_trait]
impl Channel for TelegramBot {
    fn name(&self) -> &'static str {
        "telegram"
    }

    async fn start(&self) -> Result<()> {
        info!("Starting Telegram bot");
        self.active.store(true, Ordering::SeqCst);
        Ok(())
    }

    async fn stop(&self) -> Result<()> {
        info!("Stopping Telegram bot");
        self.active.store(false, Ordering::SeqCst);
        Ok(())
    }

    async fn send(&self, message: &str) -> Result<()> {
        let url = format!("{}/sendMessage", self.api_url());
        let payload = json!({
            "chat_id": self.chat_id,
            "text": message,
            "parse_mode": "Markdown"
        });

        match self.client.post(&url).json(&payload).send().await {
            Ok(resp) => {
                if resp.status().is_success() {
                    info!("Message sent to Telegram");
                    Ok(())
                } else {
                    let status = resp.status();
                    error!("Telegram API error: {}", status);
                    Err(claw_api::ClawError::Channel(format!(
                        "Telegram API error: {status}"
                    )))
                }
            }
            Err(e) => {
                error!("Failed to send message: {}", e);
                Err(claw_api::ClawError::Channel(format!(
                    "Failed to send message: {e}"
                )))
            }
        }
    }

    fn is_active(&self) -> bool {
        self.active.load(Ordering::SeqCst)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_telegram_bot_name() {
        let bot = TelegramBot::new("test_token".into(), "test_chat".into());
        assert_eq!(bot.name(), "telegram");
    }

    #[test]
    fn test_telegram_bot_initial_not_active() {
        let bot = TelegramBot::new("test_token".into(), "test_chat".into());
        assert!(!bot.is_active());
    }

    #[test]
    fn test_telegram_bot_api_url() {
        let bot = TelegramBot::new("my_token_123".into(), "chat_456".into());
        let url = bot.api_url();
        assert!(url.contains("my_token_123"));
        assert!(url.starts_with("https://api.telegram.org/bot"));
    }

    #[tokio::test]
    async fn test_telegram_bot_start_stop() {
        let bot = TelegramBot::new("test_token".into(), "test_chat".into());
        bot.start().await.unwrap();
        assert!(bot.is_active());
        bot.stop().await.unwrap();
        assert!(!bot.is_active());
    }

    #[tokio::test]
    async fn test_telegram_bot_send_no_token() {
        let bot = TelegramBot::new("invalid_token".into(), "0".into());
        let result = bot.send("test message").await;
        assert!(result.is_err());
    }
}
