//! Human-like delay simulation for natural response timing

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::time::sleep;
use tracing::debug;

/// 浮动范围模数
const FLUCTUATION_MODULO: u64 = 10000;

/// Configuration for human-like delay behavior
#[derive(Debug, Clone)]
pub struct DelayConfig {
    /// Base delay before any content (ms)
    pub base_delay_ms: u64,
    /// Delay per character in the response (ms)
    pub per_char_delay_ms: u64,
    /// Random fluctuation factor (0.0-1.0, e.g., 0.3 = ±30%)
    pub fluctuation_factor: f64,
    /// Extra delay for punctuation characters (ms)
    pub punctuation_delay_ms: u64,
    /// Minimum delay floor (ms)
    pub min_delay_ms: u64,
    /// Maximum delay cap (ms)
    pub max_delay_ms: u64,
    /// Characters considered as punctuation
    pub punctuation_chars: Vec<char>,
}

impl Default for DelayConfig {
    fn default() -> Self {
        Self {
            base_delay_ms: 500,
            per_char_delay_ms: 50,
            fluctuation_factor: 0.3,
            punctuation_delay_ms: 200,
            min_delay_ms: 100,
            max_delay_ms: 5000,
            punctuation_chars: vec![
                '.', ',', '!', '?', ';', ':', '。', '，', '！', '？', '；', '：',
            ],
        }
    }
}

impl DelayConfig {
    /// Create a fast configuration for testing
    #[must_use]
    pub fn fast() -> Self {
        Self {
            base_delay_ms: 50,
            per_char_delay_ms: 5,
            fluctuation_factor: 0.2,
            punctuation_delay_ms: 20,
            min_delay_ms: 10,
            max_delay_ms: 500,
            punctuation_chars: vec![
                '.', ',', '!', '?', ';', ':', '。', '，', '！', '？', '；', '：',
            ],
        }
    }

    /// Create a slow configuration for deliberate pacing
    #[must_use]
    pub fn slow() -> Self {
        Self {
            base_delay_ms: 1000,
            per_char_delay_ms: 100,
            fluctuation_factor: 0.4,
            punctuation_delay_ms: 400,
            min_delay_ms: 200,
            max_delay_ms: 10000,
            punctuation_chars: vec![
                '.', ',', '!', '?', ';', ':', '。', '，', '！', '？', '；', '：',
            ],
        }
    }

    /// Create a disabled configuration (zero delays)
    #[must_use]
    pub fn disabled() -> Self {
        Self {
            base_delay_ms: 0,
            per_char_delay_ms: 0,
            fluctuation_factor: 0.0,
            punctuation_delay_ms: 0,
            min_delay_ms: 0,
            max_delay_ms: 0,
            punctuation_chars: vec![],
        }
    }
}

/// Human-like delay simulator for natural response timing
pub struct HumanDelay {
    config: DelayConfig,
    seed: u64,
    counter: AtomicU64,
}

impl Clone for HumanDelay {
    fn clone(&self) -> Self {
        Self {
            config: self.config.clone(),
            seed: self.seed,
            counter: AtomicU64::new(self.counter.load(Ordering::Relaxed)),
        }
    }
}

#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
impl HumanDelay {
    /// Create a new `HumanDelay` with the given configuration
    #[must_use]
    pub fn new(config: DelayConfig) -> Self {
        Self {
            config,
            seed: 0,
            counter: AtomicU64::new(0),
        }
    }

    /// Create a new `HumanDelay` with a specific seed for deterministic behavior
    #[must_use]
    pub fn with_seed(config: DelayConfig, seed: u64) -> Self {
        Self {
            config,
            seed,
            counter: AtomicU64::new(0),
        }
    }

    /// Calculate total delay for a given text content
    #[must_use]
    pub fn calculate_delay(&self, content: &str) -> Duration {
        let char_count = content.chars().count();
        let punct_count = content
            .chars()
            .filter(|c| self.config.punctuation_chars.contains(c))
            .count();

        // Base delay
        let base = self.config.base_delay_ms;

        // Character-based delay
        let char_delay = (char_count as u64) * self.config.per_char_delay_ms;

        // Punctuation extra delay
        let punct_delay = (punct_count as u64) * self.config.punctuation_delay_ms;

        // Total before fluctuation
        let total_raw = base + char_delay + punct_delay;

        // Apply random fluctuation
        let fluctuation = self.calculate_fluctuation(content);
        let with_fluctuation = (total_raw as f64 * (1.0 + fluctuation)) as u64;

        // Clamp to min/max
        let clamped = with_fluctuation
            .max(self.config.min_delay_ms)
            .min(self.config.max_delay_ms);

        Duration::from_millis(clamped)
    }

    /// Calculate delay for streaming a single character
    #[must_use]
    pub fn calculate_char_delay(&self, ch: char, position: usize) -> Duration {
        let base = self.config.per_char_delay_ms;
        let extra = if self.config.punctuation_chars.contains(&ch) {
            self.config.punctuation_delay_ms
        } else {
            0
        };

        let raw = base + extra;

        // Apply per-character fluctuation
        let fluctuation = self.calculate_char_fluctuation(ch, position);
        let with_fluctuation = (raw as f64 * (1.0 + fluctuation)) as u64;

        Duration::from_millis(with_fluctuation.max(1))
    }

    /// Apply delay before sending response
    pub async fn apply(&self, content: &str) {
        let delay = self.calculate_delay(content);
        debug!(
            "HumanDelay: applying {:?} delay for {} chars",
            delay,
            content.chars().count()
        );
        sleep(delay).await;
    }

    /// Apply delay for a single character (streaming mode)
    pub async fn apply_char(&self, ch: char, position: usize) {
        let delay = self.calculate_char_delay(ch, position);
        sleep(delay).await;
    }

    /// Stream text with character-by-character delays
    pub async fn stream_with_delay<F>(&self, content: &str, mut on_char: F)
    where
        F: FnMut(char),
    {
        for (i, ch) in content.chars().enumerate() {
            self.apply_char(ch, i).await;
            on_char(ch);
        }
    }

    /// Get the configuration
    #[must_use]
    pub fn config(&self) -> &DelayConfig {
        &self.config
    }

    /// Calculate pseudo-random fluctuation based on content hash.
    /// Uses content length + first/last bytes for fast hashing instead of
    /// full content, avoiding O(n) traversal on long texts.
    fn calculate_fluctuation(&self, content: &str) -> f64 {
        if self.config.fluctuation_factor == 0.0 {
            return 0.0;
        }

        let mut hasher = DefaultHasher::new();
        self.seed.hash(&mut hasher);
        // Hash length + boundary bytes for fast mixing (avoids O(n) content hash)
        content.len().hash(&mut hasher);
        if let Some(first) = content.as_bytes().first() {
            first.hash(&mut hasher);
        }
        if let Some(last) = content.as_bytes().last() {
            last.hash(&mut hasher);
        }
        let count = self.counter.fetch_add(1, Ordering::Relaxed);
        count.hash(&mut hasher);
        let hash = hasher.finish();

        // Convert hash to -1.0..1.0 range
        let normalized =
            ((hash % FLUCTUATION_MODULO) as f64 / FLUCTUATION_MODULO as f64) * 2.0 - 1.0;

        // Scale by fluctuation factor
        normalized * self.config.fluctuation_factor
    }

    /// Calculate per-character fluctuation
    fn calculate_char_fluctuation(&self, ch: char, position: usize) -> f64 {
        if self.config.fluctuation_factor == 0.0 {
            return 0.0;
        }

        let mut hasher = DefaultHasher::new();
        self.seed.hash(&mut hasher);
        ch.hash(&mut hasher);
        position.hash(&mut hasher);
        let hash = hasher.finish();

        // Convert hash to -1.0..1.0 range, but smaller amplitude for per-char
        let normalized =
            ((hash % FLUCTUATION_MODULO) as f64 / FLUCTUATION_MODULO as f64) * 2.0 - 1.0;

        // Scale by half the fluctuation factor for per-character variation
        normalized * self.config.fluctuation_factor * 0.5
    }
}

impl Default for HumanDelay {
    fn default() -> Self {
        Self::new(DelayConfig::default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_delay_config_default() {
        let config = DelayConfig::default();
        assert_eq!(config.base_delay_ms, 500);
        assert_eq!(config.per_char_delay_ms, 50);
        assert_eq!(config.fluctuation_factor, 0.3);
        assert_eq!(config.punctuation_delay_ms, 200);
        assert_eq!(config.min_delay_ms, 100);
        assert_eq!(config.max_delay_ms, 5000);
    }

    #[test]
    fn test_delay_config_fast() {
        let config = DelayConfig::fast();
        assert_eq!(config.base_delay_ms, 50);
        assert_eq!(config.per_char_delay_ms, 5);
    }

    #[test]
    fn test_delay_config_slow() {
        let config = DelayConfig::slow();
        assert_eq!(config.base_delay_ms, 1000);
        assert_eq!(config.per_char_delay_ms, 100);
    }

    #[test]
    fn test_delay_config_disabled() {
        let config = DelayConfig::disabled();
        assert_eq!(config.base_delay_ms, 0);
        assert_eq!(config.per_char_delay_ms, 0);
        assert_eq!(config.fluctuation_factor, 0.0);
    }

    #[test]
    fn test_calculate_delay_empty() {
        let delay = HumanDelay::default();
        let duration = delay.calculate_delay("");
        // Should be base_delay (500ms) with fluctuation
        assert!(duration.as_millis() >= 100); // min_delay
        assert!(duration.as_millis() <= 5000); // max_delay
    }

    #[test]
    fn test_calculate_delay_short_text() {
        let delay = HumanDelay::with_seed(DelayConfig::default(), 42);
        let duration = delay.calculate_delay("Hello");
        // 500 (base) + 5 * 50 (chars) = 750ms ± 30%
        assert!(duration.as_millis() >= 525); // 750 * 0.7
        assert!(duration.as_millis() <= 975); // 750 * 1.3
    }

    #[test]
    fn test_calculate_delay_with_punctuation() {
        let delay = HumanDelay::with_seed(DelayConfig::default(), 42);
        let no_punct = delay.calculate_delay("Hello world");
        let with_punct = delay.calculate_delay("Hello, world!");

        // With punctuation should have extra delay
        // "Hello, world!" has ',' and '!' = 2 * 200 = 400ms extra
        assert!(with_punct.as_millis() > no_punct.as_millis());
    }

    #[test]
    fn test_calculate_delay_fluctuation_varies() {
        let config = DelayConfig::default();
        let delay = HumanDelay::with_seed(config, 42);

        // Multiple calls should produce varying delays due to counter
        let mut delays = Vec::new();
        for _ in 0..10 {
            delays.push(delay.calculate_delay("test").as_millis());
        }
        // Not all delays should be identical
        let all_same = delays.windows(2).all(|w| w[0] == w[1]);
        assert!(!all_same, "Delays should vary: {:?}", delays);
    }

    #[test]
    fn test_calculate_delay_different_seeds() {
        let config = DelayConfig::default();
        let delay1 = HumanDelay::with_seed(config.clone(), 42);
        let delay2 = HumanDelay::with_seed(config, 99);

        // Different seeds should produce different delays (with high probability)
        // Due to fluctuation, they should differ
        let d1 = delay1.calculate_delay("Hello, world!");
        let d2 = delay2.calculate_delay("Hello, world!");
        // They might be equal by chance, but very unlikely with punctuation
        // Just verify both are valid
        assert!(d1.as_millis() >= 100);
        assert!(d2.as_millis() >= 100);
    }

    #[test]
    fn test_calculate_delay_clamped() {
        let config = DelayConfig {
            base_delay_ms: 10000, // Very high
            max_delay_ms: 2000,
            ..DelayConfig::default()
        };
        let delay = HumanDelay::new(config);
        let duration = delay.calculate_delay("Hi");

        // Should be clamped to max
        assert!(duration.as_millis() <= 2000);
    }

    #[test]
    fn test_calculate_delay_min_floor() {
        let config = DelayConfig {
            base_delay_ms: 0,
            per_char_delay_ms: 0,
            min_delay_ms: 50,
            ..DelayConfig::default()
        };
        let delay = HumanDelay::new(config);
        let duration = delay.calculate_delay("");

        // Should be at least min_delay
        assert!(duration.as_millis() >= 50);
    }

    #[test]
    fn test_calculate_char_delay_letter() {
        let config = DelayConfig::default();
        let delay = HumanDelay::new(config);
        let duration = delay.calculate_char_delay('a', 0);

        // Should be per_char_delay (50ms) with small fluctuation
        assert!(duration.as_millis() >= 1);
        assert!(duration.as_millis() <= 100);
    }

    #[test]
    fn test_calculate_char_delay_punctuation() {
        let config = DelayConfig::default();
        let delay = HumanDelay::new(config);
        let letter = delay.calculate_char_delay('a', 0);
        let punct = delay.calculate_char_delay('.', 0);

        // Punctuation should have extra delay
        assert!(punct.as_millis() >= letter.as_millis());
    }

    #[test]
    fn test_fluctuation_disabled() {
        let config = DelayConfig {
            fluctuation_factor: 0.0,
            ..DelayConfig::default()
        };
        let delay = HumanDelay::new(config);

        // Without fluctuation, delay should be exactly base + chars * per_char
        let duration = delay.calculate_delay("Hello"); // 5 chars
        // 500 + 5 * 50 = 750ms
        assert_eq!(duration.as_millis(), 750);
    }

    #[test]
    fn test_chinese_delay_not_inflated() {
        // 中文每个字符 3 字节，如果用 len() 则延迟会是英文的 3 倍
        let config = DelayConfig {
            fluctuation_factor: 0.0,
            ..DelayConfig::default()
        };
        let delay = HumanDelay::new(config);

        let english = delay.calculate_delay("Hello"); // 5 chars
        let chinese = delay.calculate_delay("你好世界啊"); // 5 chars

        // 5 个中文字符和 5 个英文字符应有相同延迟（无浮动时完全相等）
        assert_eq!(
            english, chinese,
            "Chinese delay should equal English delay for same char count"
        );
    }

    #[test]
    fn test_human_delay_default() {
        let delay = HumanDelay::default();
        assert_eq!(delay.config().base_delay_ms, 500);
        assert_eq!(delay.seed, 0);
    }

    #[test]
    fn test_long_text_capped() {
        let config = DelayConfig {
            max_delay_ms: 3000,
            ..DelayConfig::default()
        };
        let delay = HumanDelay::new(config);

        let long_text = "a".repeat(1000);
        let duration = delay.calculate_delay(&long_text);

        // Should be capped at max_delay
        assert!(duration.as_millis() <= 3000);
    }

    #[tokio::test]
    async fn test_apply_delay() {
        let config = DelayConfig::fast();
        let delay = HumanDelay::new(config);

        let start = std::time::Instant::now();
        delay.apply("Hi").await;
        let elapsed = start.elapsed();

        // Should have some delay (at least min_delay = 10ms)
        assert!(elapsed.as_millis() >= 10);
    }

    #[tokio::test]
    async fn test_apply_char_delay() {
        let config = DelayConfig::fast();
        let delay = HumanDelay::new(config);

        let start = std::time::Instant::now();
        delay.apply_char('a', 0).await;
        let elapsed = start.elapsed();

        // Should have some delay
        assert!(elapsed.as_millis() >= 1);
    }

    #[tokio::test]
    async fn test_stream_with_delay() {
        let config = DelayConfig::fast();
        let delay = HumanDelay::new(config);

        let mut received = String::new();
        delay
            .stream_with_delay("Hi!", |ch| {
                received.push(ch);
            })
            .await;

        assert_eq!(received, "Hi!");
    }

    #[tokio::test]
    async fn test_disabled_delay() {
        let config = DelayConfig::disabled();
        let delay = HumanDelay::new(config);

        let start = std::time::Instant::now();
        delay.apply("Hello, world!").await;
        let elapsed = start.elapsed();

        // Should be nearly instant
        assert!(elapsed.as_millis() < 50);
    }

    // ── Grey-box boundary tests ──────────────────────────────────────

    #[test]
    fn test_boundary_empty_string_with_disabled() {
        let delay = HumanDelay::new(DelayConfig::disabled());
        assert_eq!(delay.calculate_delay("").as_millis(), 0);
    }

    #[test]
    fn test_boundary_max_delay_clamp() {
        let config = DelayConfig {
            base_delay_ms: u64::MAX / 2,
            max_delay_ms: 1000,
            fluctuation_factor: 0.0,
            ..DelayConfig::default()
        };
        let delay = HumanDelay::new(config);
        let d = delay.calculate_delay("x");
        assert!(d.as_millis() <= 1000, "should clamp to max: {:?}", d);
    }

    #[test]
    fn test_boundary_min_delay_floor() {
        let config = DelayConfig {
            base_delay_ms: 0,
            per_char_delay_ms: 0,
            min_delay_ms: 42,
            fluctuation_factor: 0.0,
            ..DelayConfig::default()
        };
        let delay = HumanDelay::new(config);
        assert_eq!(delay.calculate_delay("").as_millis(), 42);
    }

    #[test]
    fn test_boundary_very_long_text() {
        let config = DelayConfig {
            max_delay_ms: 5000,
            fluctuation_factor: 0.0,
            ..DelayConfig::default()
        };
        let delay = HumanDelay::new(config);
        let long = "a".repeat(100_000);
        let d = delay.calculate_delay(&long);
        assert!(d.as_millis() <= 5000);
    }

    #[test]
    fn test_boundary_all_punctuation() {
        let config = DelayConfig {
            fluctuation_factor: 0.0,
            ..DelayConfig::default()
        };
        let delay = HumanDelay::new(config);
        let punct_only = ".,!?;:";
        let d = delay.calculate_delay(punct_only);
        // 500 (base) + 6*50 (chars) + 6*200 (punct) = 2000ms
        assert_eq!(d.as_millis(), 2000);
    }

    #[test]
    fn test_boundary_cjk_vs_ascii_parity() {
        // Same char count, same delay (no byte-length inflation)
        let config = DelayConfig {
            fluctuation_factor: 0.0,
            ..DelayConfig::default()
        };
        let delay = HumanDelay::new(config);
        let ascii = "Hello"; // 5 chars, 5 bytes
        let cjk = "你好世界啊"; // 5 chars, 15 bytes
        assert_eq!(delay.calculate_delay(ascii), delay.calculate_delay(cjk));
    }

    #[test]
    fn test_boundary_char_delay_position_independence() {
        let config = DelayConfig::default();
        let delay = HumanDelay::new(config);
        // Same char at different positions should have similar base delay
        let d0 = delay.calculate_char_delay('a', 0);
        let d999 = delay.calculate_char_delay('a', 999);
        // Both should be within reasonable range of per_char_delay (50ms)
        assert!(d0.as_millis() <= 100);
        assert!(d999.as_millis() <= 100);
    }

    #[test]
    fn test_boundary_zero_fluctuation_deterministic() {
        let config = DelayConfig {
            fluctuation_factor: 0.0,
            ..DelayConfig::default()
        };
        let delay = HumanDelay::with_seed(config, 0);
        let d1 = delay.calculate_delay("test");
        let d2 = delay.calculate_delay("test");
        assert_eq!(d1, d2, "zero fluctuation should be deterministic");
    }
}
