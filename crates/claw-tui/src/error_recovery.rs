#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap
)]
//! TUI 错误恢复与自愈机制模块
//!
//! 提供错误恢复策略、自愈机制、错误统计等功能。

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;
use tracing::{error, info, warn};

use crate::error::TuiError;

/// 错误恢复策略
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecoveryStrategy {
    /// 不恢复，直接失败
    None,
    /// 重试操作
    Retry,
    /// 重试并退避
    RetryWithBackoff,
    /// 回退到默认值
    Fallback,
    /// 忽略错误，继续执行
    Ignore,
    /// 重启组件
    Restart,
}

/// 错误恢复配置
#[derive(Debug, Clone)]
pub struct RecoveryConfig {
    /// 最大重试次数
    pub max_retries: u32,
    /// 初始退避时间
    pub initial_backoff: Duration,
    /// 最大退避时间
    pub max_backoff: Duration,
    /// 退避倍数
    pub backoff_multiplier: f64,
    /// 是否启用自愈
    pub enable_self_healing: bool,
    /// 自愈检查间隔
    pub self_healing_interval: Duration,
}

impl Default for RecoveryConfig {
    fn default() -> Self {
        Self {
            max_retries: 3,
            initial_backoff: Duration::from_millis(100),
            max_backoff: Duration::from_secs(30),
            backoff_multiplier: 2.0,
            enable_self_healing: true,
            self_healing_interval: Duration::from_mins(1),
        }
    }
}

/// 错误统计信息
#[derive(Debug, Clone, Default)]
pub struct ErrorStats {
    /// 错误计数
    pub error_count: u64,
    /// 重试次数
    pub retry_count: u64,
    /// 恢复成功次数
    pub recovery_success_count: u64,
    /// 恢复失败次数
    pub recovery_failure_count: u64,
    /// 最后一次错误时间
    pub last_error_time: Option<Instant>,
    /// 错误类型统计
    pub error_type_counts: HashMap<String, u64>,
}

impl ErrorStats {
    /// 计算恢复成功率
    #[must_use]
    pub fn recovery_success_rate(&self) -> f64 {
        let total = self.recovery_success_count + self.recovery_failure_count;
        if total == 0 {
            0.0
        } else {
            (self.recovery_success_count as f64 / total as f64) * 100.0
        }
    }

    /// 检查是否需要自愈
    #[must_use]
    pub fn needs_self_healing(&self, interval: Duration) -> bool {
        if let Some(last_error) = self.last_error_time {
            last_error.elapsed() > interval
        } else {
            false
        }
    }
}

/// 错误恢复管理器
#[derive(Clone)]
pub struct ErrorRecoveryManager {
    config: RecoveryConfig,
    stats: Arc<Mutex<ErrorStats>>,
    retry_counts: Arc<Mutex<HashMap<String, u32>>>,
}

impl ErrorRecoveryManager {
    /// 创建新的错误恢复管理器
    #[must_use]
    pub fn new(config: RecoveryConfig) -> Self {
        Self {
            config,
            stats: Arc::new(Mutex::new(ErrorStats::default())),
            retry_counts: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// 获取错误恢复策略
    #[must_use]
    pub fn get_recovery_strategy(&self, error: &TuiError) -> RecoveryStrategy {
        match error {
            TuiError::Io(_) => RecoveryStrategy::None,
            TuiError::Render(_) => RecoveryStrategy::Restart,
            TuiError::Network(msg) => {
                let lower = msg.to_lowercase();
                if lower.contains("timeout")
                    || lower.contains("timed out")
                    || lower.contains("connect")
                {
                    RecoveryStrategy::RetryWithBackoff
                } else {
                    RecoveryStrategy::Retry
                }
            }
            TuiError::Timeout(_) => RecoveryStrategy::RetryWithBackoff,
            TuiError::Provider(msg) => {
                let lower = msg.to_lowercase();
                if lower.contains("rate") || lower.contains("limit") || lower.contains("overloaded")
                {
                    RecoveryStrategy::RetryWithBackoff
                } else {
                    RecoveryStrategy::Retry
                }
            }
            TuiError::Auth(_) => RecoveryStrategy::None,
            TuiError::InvalidInput(_) => RecoveryStrategy::Ignore,
            TuiError::ToolExecution(_) => RecoveryStrategy::Retry,
            TuiError::Channel(_) => RecoveryStrategy::Restart,
            TuiError::Config(_) => RecoveryStrategy::None,
            // 不猜恢复动作：durable 失败的收敛方式由操作员判断。
            TuiError::Runtime(_) => RecoveryStrategy::None,
        }
    }

    /// 记录错误
    pub async fn record_error(&self, error: &TuiError) {
        let mut stats = self.stats.lock().await;
        stats.error_count += 1;
        stats.last_error_time = Some(Instant::now());

        let error_type = match error {
            TuiError::Io(_) => "Io",
            TuiError::Render(_) => "Render",
            TuiError::Network(_) => "Network",
            TuiError::Timeout(_) => "Timeout",
            TuiError::Provider(_) => "Provider",
            TuiError::Auth(_) => "Auth",
            TuiError::InvalidInput(_) => "InvalidInput",
            TuiError::ToolExecution(_) => "ToolExecution",
            TuiError::Channel(_) => "Channel",
            TuiError::Config(_) => "Config",
            TuiError::Runtime(_) => "Runtime",
        };

        *stats
            .error_type_counts
            .entry(error_type.to_string())
            .or_insert(0) += 1;
    }

    /// 记录重试
    pub async fn record_retry(&self, operation_id: &str) {
        let mut stats = self.stats.lock().await;
        stats.retry_count += 1;

        let mut retry_counts = self.retry_counts.lock().await;
        *retry_counts.entry(operation_id.to_string()).or_insert(0) += 1;
    }

    /// 记录恢复成功
    pub async fn record_recovery_success(&self) {
        let mut stats = self.stats.lock().await;
        stats.recovery_success_count += 1;
    }

    /// 记录恢复失败
    pub async fn record_recovery_failure(&self) {
        let mut stats = self.stats.lock().await;
        stats.recovery_failure_count += 1;
    }

    /// 检查是否应该重试
    pub async fn should_retry(&self, operation_id: &str) -> bool {
        let retry_counts = self.retry_counts.lock().await;
        let count = retry_counts.get(operation_id).copied().unwrap_or(0);
        count < self.config.max_retries
    }

    /// 计算退避时间
    #[must_use]
    pub fn calculate_backoff(&self, retry_count: u32) -> Duration {
        let backoff = self.config.initial_backoff.as_millis() as f64
            * self.config.backoff_multiplier.powi(retry_count as i32);
        let backoff = Duration::from_millis(backoff as u64);
        backoff.min(self.config.max_backoff)
    }

    /// 重置重试计数
    pub async fn reset_retry_count(&self, operation_id: &str) {
        let mut retry_counts = self.retry_counts.lock().await;
        retry_counts.remove(operation_id);
    }

    /// 获取错误统计
    pub async fn get_stats(&self) -> ErrorStats {
        self.stats.lock().await.clone()
    }

    /// 执行带恢复的操作
    pub async fn execute_with_recovery<F, Fut, T>(
        &self,
        operation_id: &str,
        operation: F,
    ) -> Result<T, TuiError>
    where
        F: Fn() -> Fut,
        Fut: std::future::Future<Output = Result<T, TuiError>>,
    {
        let mut retry_count = 0;

        loop {
            match operation().await {
                Ok(result) => {
                    if retry_count > 0 {
                        self.record_recovery_success().await;
                        self.reset_retry_count(operation_id).await;
                        info!(
                            "Operation '{}' succeeded after {} retries",
                            operation_id, retry_count
                        );
                    }
                    return Ok(result);
                }
                Err(error) => {
                    self.record_error(&error).await;

                    let strategy = self.get_recovery_strategy(&error);

                    match strategy {
                        RecoveryStrategy::None => {
                            error!(
                                "Operation '{}' failed with non-recoverable error: {}",
                                operation_id, error
                            );
                            return Err(error);
                        }
                        RecoveryStrategy::Retry | RecoveryStrategy::RetryWithBackoff => {
                            if !self.should_retry(operation_id).await {
                                error!(
                                    "Operation '{}' exceeded max retries ({})",
                                    operation_id, self.config.max_retries
                                );
                                self.record_recovery_failure().await;
                                return Err(error);
                            }

                            self.record_retry(operation_id).await;
                            retry_count += 1;

                            if strategy == RecoveryStrategy::RetryWithBackoff {
                                let backoff = self.calculate_backoff(retry_count);
                                warn!(
                                    "Operation '{}' failed, retrying in {:?} (attempt {}/{})",
                                    operation_id, backoff, retry_count, self.config.max_retries
                                );
                                tokio::time::sleep(backoff).await;
                            } else {
                                warn!(
                                    "Operation '{}' failed, retrying (attempt {}/{})",
                                    operation_id, retry_count, self.config.max_retries
                                );
                            }
                        }
                        RecoveryStrategy::Fallback => {
                            warn!(
                                "Operation '{}' failed, fallback not available (propagating error)",
                                operation_id
                            );
                            self.record_recovery_failure().await;
                            return Err(error);
                        }
                        RecoveryStrategy::Ignore => {
                            warn!(
                                "Operation '{}' failed, error ignored but result unavailable: {}",
                                operation_id, error
                            );
                            self.record_recovery_failure().await;
                            return Err(error);
                        }
                        RecoveryStrategy::Restart => {
                            warn!(
                                "Operation '{}' failed, component restart required",
                                operation_id
                            );
                            self.record_recovery_failure().await;
                            return Err(error);
                        }
                    }
                }
            }
        }
    }

    /// 执行自愈检查
    pub async fn perform_self_healing(&self) -> bool {
        if !self.config.enable_self_healing {
            return false;
        }

        let mut stats = self.stats.lock().await;

        if !stats.needs_self_healing(self.config.self_healing_interval) {
            return false;
        }

        // 检查错误率（基于总操作次数而非仅重试次数）
        let total_operations = stats.error_count + stats.retry_count;
        let error_rate = if total_operations > 0 {
            stats.error_count as f64 / total_operations as f64
        } else {
            0.0
        };

        let mut should_heal = false;

        // 如果错误率过高，触发自愈
        if error_rate > 0.5 {
            warn!(
                "High error rate detected ({:.1}%), triggering self-healing",
                error_rate * 100.0
            );
            should_heal = true;
        }

        // 检查恢复成功率
        let recovery_rate = stats.recovery_success_rate();
        if recovery_rate < 50.0 && stats.recovery_success_count + stats.recovery_failure_count > 10
        {
            warn!(
                "Low recovery success rate ({:.1}%), triggering self-healing",
                recovery_rate
            );
            should_heal = true;
        }

        if should_heal {
            // 执行实际自愈：重置错误统计和重试计数
            info!("Performing self-healing: resetting error stats and retry counts");
            stats.error_count = 0;
            stats.retry_count = 0;
            stats.recovery_success_count = 0;
            stats.recovery_failure_count = 0;
            stats.last_error_time = None;
            stats.error_type_counts.clear();
            drop(stats);

            // 清除所有操作的重试计数
            let mut retry_counts = self.retry_counts.lock().await;
            retry_counts.clear();

            info!("Self-healing completed successfully");
            return true;
        }

        false
    }

    /// 生成错误报告
    pub async fn generate_error_report(&self) -> String {
        let stats = self.stats.lock().await;

        let mut report = String::new();
        report.push_str("=== TUI Error Report ===\n\n");

        report.push_str(&format!("Total Errors: {}\n", stats.error_count));
        report.push_str(&format!("Total Retries: {}\n", stats.retry_count));
        report.push_str(&format!(
            "Recovery Success: {}\n",
            stats.recovery_success_count
        ));
        report.push_str(&format!(
            "Recovery Failure: {}\n",
            stats.recovery_failure_count
        ));
        report.push_str(&format!(
            "Recovery Success Rate: {:.1}%\n",
            stats.recovery_success_rate()
        ));

        if let Some(last_error) = stats.last_error_time {
            report.push_str(&format!("Last Error: {:?} ago\n", last_error.elapsed()));
        }

        if !stats.error_type_counts.is_empty() {
            report.push_str("\nError Type Breakdown:\n");
            let mut sorted_errors: Vec<_> = stats.error_type_counts.iter().collect();
            sorted_errors.sort_by(|a, b| b.1.cmp(a.1));

            for (error_type, count) in sorted_errors {
                report.push_str(&format!("  {error_type}: {count}\n"));
            }
        }

        report
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_recovery_strategy_for_io_error() {
        let manager = ErrorRecoveryManager::new(RecoveryConfig::default());
        let error = TuiError::Io("test".to_string());
        assert_eq!(
            manager.get_recovery_strategy(&error),
            RecoveryStrategy::None
        );
    }

    #[test]
    fn test_recovery_strategy_for_render_error() {
        let manager = ErrorRecoveryManager::new(RecoveryConfig::default());
        let error = TuiError::Render("test".to_string());
        assert_eq!(
            manager.get_recovery_strategy(&error),
            RecoveryStrategy::Restart
        );
    }

    #[test]
    fn test_recovery_strategy_for_timeout_error() {
        let manager = ErrorRecoveryManager::new(RecoveryConfig::default());
        let error = TuiError::Timeout("test".to_string());
        assert_eq!(
            manager.get_recovery_strategy(&error),
            RecoveryStrategy::RetryWithBackoff
        );
    }

    #[test]
    fn test_recovery_strategy_for_auth_error() {
        let manager = ErrorRecoveryManager::new(RecoveryConfig::default());
        let error = TuiError::Auth("test".to_string());
        assert_eq!(
            manager.get_recovery_strategy(&error),
            RecoveryStrategy::None
        );
    }

    #[test]
    fn test_recovery_strategy_for_invalid_input() {
        let manager = ErrorRecoveryManager::new(RecoveryConfig::default());
        let error = TuiError::InvalidInput("test".to_string());
        assert_eq!(
            manager.get_recovery_strategy(&error),
            RecoveryStrategy::Ignore
        );
    }

    #[test]
    fn test_recovery_strategy_for_channel_error() {
        let manager = ErrorRecoveryManager::new(RecoveryConfig::default());
        let error = TuiError::Channel("test".to_string());
        assert_eq!(
            manager.get_recovery_strategy(&error),
            RecoveryStrategy::Restart
        );
    }

    #[test]
    fn test_recovery_strategy_for_config_error() {
        let manager = ErrorRecoveryManager::new(RecoveryConfig::default());
        let error = TuiError::Config("test".to_string());
        assert_eq!(
            manager.get_recovery_strategy(&error),
            RecoveryStrategy::None
        );
    }

    #[test]
    fn test_recovery_config_default() {
        let config = RecoveryConfig::default();
        assert_eq!(config.max_retries, 3);
        assert_eq!(config.initial_backoff, Duration::from_millis(100));
        assert_eq!(config.max_backoff, Duration::from_secs(30));
        assert_eq!(config.backoff_multiplier, 2.0);
        assert!(config.enable_self_healing);
        assert_eq!(config.self_healing_interval, Duration::from_secs(60));
    }

    #[test]
    fn test_error_stats_default() {
        let stats = ErrorStats::default();
        assert_eq!(stats.error_count, 0);
        assert_eq!(stats.retry_count, 0);
        assert_eq!(stats.recovery_success_count, 0);
        assert_eq!(stats.recovery_failure_count, 0);
        assert!(stats.last_error_time.is_none());
        assert!(stats.error_type_counts.is_empty());
    }

    #[test]
    fn test_error_stats_recovery_success_rate() {
        let stats = ErrorStats {
            recovery_success_count: 7,
            recovery_failure_count: 3,
            ..Default::default()
        };
        assert!((stats.recovery_success_rate() - 70.0).abs() < f64::EPSILON);
    }

    #[test]
    fn test_error_stats_recovery_success_rate_zero() {
        let stats = ErrorStats::default();
        assert!((stats.recovery_success_rate() - 0.0).abs() < f64::EPSILON);
    }

    #[test]
    fn test_error_stats_needs_self_healing() {
        let stats = ErrorStats {
            last_error_time: Some(Instant::now() - Duration::from_secs(120)),
            ..Default::default()
        };
        assert!(stats.needs_self_healing(Duration::from_secs(60)));
    }

    #[test]
    fn test_error_stats_needs_self_healing_recent() {
        let stats = ErrorStats {
            last_error_time: Some(Instant::now() - Duration::from_secs(30)),
            ..Default::default()
        };
        assert!(!stats.needs_self_healing(Duration::from_secs(60)));
    }

    #[test]
    fn test_error_stats_needs_self_healing_no_error() {
        let stats = ErrorStats::default();
        assert!(!stats.needs_self_healing(Duration::from_secs(60)));
    }

    #[tokio::test]
    async fn test_error_recovery_manager_record_error() {
        let manager = ErrorRecoveryManager::new(RecoveryConfig::default());
        let error = TuiError::Timeout("test".to_string());

        manager.record_error(&error).await;
        let stats = manager.get_stats().await;

        assert_eq!(stats.error_count, 1);
        assert!(stats.last_error_time.is_some());
        assert_eq!(stats.error_type_counts.get("Timeout"), Some(&1));
    }

    #[tokio::test]
    async fn test_error_recovery_manager_record_retry() {
        let manager = ErrorRecoveryManager::new(RecoveryConfig::default());

        manager.record_retry("test_op").await;
        manager.record_retry("test_op").await;
        let stats = manager.get_stats().await;

        assert_eq!(stats.retry_count, 2);
    }

    #[tokio::test]
    async fn test_error_recovery_manager_record_recovery_success() {
        let manager = ErrorRecoveryManager::new(RecoveryConfig::default());

        manager.record_recovery_success().await;
        let stats = manager.get_stats().await;

        assert_eq!(stats.recovery_success_count, 1);
    }

    #[tokio::test]
    async fn test_error_recovery_manager_record_recovery_failure() {
        let manager = ErrorRecoveryManager::new(RecoveryConfig::default());

        manager.record_recovery_failure().await;
        let stats = manager.get_stats().await;

        assert_eq!(stats.recovery_failure_count, 1);
    }

    #[tokio::test]
    async fn test_error_recovery_manager_should_retry() {
        let config = RecoveryConfig {
            max_retries: 3,
            ..Default::default()
        };
        let manager = ErrorRecoveryManager::new(config);

        assert!(manager.should_retry("test_op").await);

        manager.record_retry("test_op").await;
        manager.record_retry("test_op").await;
        manager.record_retry("test_op").await;

        assert!(!manager.should_retry("test_op").await);
    }

    #[test]
    fn test_error_recovery_manager_calculate_backoff() {
        let config = RecoveryConfig {
            initial_backoff: Duration::from_millis(100),
            backoff_multiplier: 2.0,
            max_backoff: Duration::from_secs(10),
            ..Default::default()
        };
        let manager = ErrorRecoveryManager::new(config);

        assert_eq!(manager.calculate_backoff(0), Duration::from_millis(100));
        assert_eq!(manager.calculate_backoff(1), Duration::from_millis(200));
        assert_eq!(manager.calculate_backoff(2), Duration::from_millis(400));
        assert_eq!(manager.calculate_backoff(3), Duration::from_millis(800));
    }

    #[test]
    fn test_error_recovery_manager_calculate_backoff_max() {
        let config = RecoveryConfig {
            initial_backoff: Duration::from_millis(100),
            backoff_multiplier: 2.0,
            max_backoff: Duration::from_secs(1),
            ..Default::default()
        };
        let manager = ErrorRecoveryManager::new(config);

        // 应该被限制在 max_backoff
        assert_eq!(manager.calculate_backoff(10), Duration::from_secs(1));
    }

    #[tokio::test]
    async fn test_error_recovery_manager_reset_retry_count() {
        let manager = ErrorRecoveryManager::new(RecoveryConfig::default());

        manager.record_retry("test_op").await;
        manager.record_retry("test_op").await;

        manager.reset_retry_count("test_op").await;

        assert!(manager.should_retry("test_op").await);
    }

    #[tokio::test]
    async fn test_error_recovery_manager_execute_with_recovery_success() {
        let manager = ErrorRecoveryManager::new(RecoveryConfig::default());

        let result = manager
            .execute_with_recovery("test_op", || async { Ok::<_, TuiError>(42) })
            .await;

        assert_eq!(result.unwrap(), 42);
        let stats = manager.get_stats().await;
        assert_eq!(stats.recovery_success_count, 0); // 没有重试，所以没有恢复记录
    }

    #[tokio::test]
    async fn test_error_recovery_manager_execute_with_recovery_retry() {
        let config = RecoveryConfig {
            max_retries: 3,
            initial_backoff: Duration::from_millis(10),
            ..Default::default()
        };
        let manager = ErrorRecoveryManager::new(config);

        let attempt = Arc::new(Mutex::new(0));
        let attempt_clone = Arc::clone(&attempt);

        let result = manager
            .execute_with_recovery("test_op", || {
                let attempt = Arc::clone(&attempt_clone);
                async move {
                    let mut attempt = attempt.lock().await;
                    *attempt += 1;
                    if *attempt < 3 {
                        Err(TuiError::Timeout("test".to_string()))
                    } else {
                        Ok(42)
                    }
                }
            })
            .await;

        assert_eq!(result.unwrap(), 42);
        let stats = manager.get_stats().await;
        assert_eq!(stats.recovery_success_count, 1);
        assert_eq!(stats.retry_count, 2);
    }

    #[tokio::test]
    async fn test_error_recovery_manager_execute_with_recovery_failure() {
        let config = RecoveryConfig {
            max_retries: 2,
            initial_backoff: Duration::from_millis(10),
            ..Default::default()
        };
        let manager = ErrorRecoveryManager::new(config);

        let result = manager
            .execute_with_recovery("test_op", || async {
                Err::<i32, _>(TuiError::Timeout("test".to_string()))
            })
            .await;

        assert!(result.is_err());
        let stats = manager.get_stats().await;
        assert_eq!(stats.recovery_failure_count, 1);
        assert_eq!(stats.retry_count, 2);
    }

    #[tokio::test]
    async fn test_error_recovery_manager_generate_error_report() {
        let manager = ErrorRecoveryManager::new(RecoveryConfig::default());

        manager
            .record_error(&TuiError::Timeout("test1".to_string()))
            .await;
        manager
            .record_error(&TuiError::Timeout("test2".to_string()))
            .await;
        manager
            .record_error(&TuiError::Io("test3".to_string()))
            .await;
        manager.record_recovery_success().await;
        manager.record_recovery_failure().await;

        let report = manager.generate_error_report().await;

        assert!(report.contains("Total Errors: 3"));
        assert!(report.contains("Total Retries: 0"));
        assert!(report.contains("Recovery Success: 1"));
        assert!(report.contains("Recovery Failure: 1"));
        assert!(report.contains("Timeout: 2"));
        assert!(report.contains("Io: 1"));
    }

    #[tokio::test]
    async fn test_error_recovery_manager_perform_self_healing_disabled() {
        let config = RecoveryConfig {
            enable_self_healing: false,
            ..Default::default()
        };
        let manager = ErrorRecoveryManager::new(config);

        assert!(!manager.perform_self_healing().await);
    }

    #[tokio::test]
    async fn test_error_recovery_manager_perform_self_healing_high_error_rate() {
        let config = RecoveryConfig {
            enable_self_healing: true,
            self_healing_interval: Duration::from_secs(0),
            ..Default::default()
        };
        let manager = ErrorRecoveryManager::new(config);

        // 模拟高错误率
        manager.record_retry("op1").await;
        manager.record_retry("op2").await;
        manager
            .record_error(&TuiError::Timeout("test".to_string()))
            .await;
        manager
            .record_error(&TuiError::Timeout("test".to_string()))
            .await;
        manager
            .record_error(&TuiError::Timeout("test".to_string()))
            .await;

        // 设置 last_error_time 为过去的时间
        {
            let mut stats = manager.stats.lock().await;
            stats.last_error_time = Some(Instant::now() - Duration::from_secs(120));
        }

        assert!(manager.perform_self_healing().await);

        // 验证自愈后统计信息被重置
        let stats = manager.get_stats().await;
        assert_eq!(stats.error_count, 0);
        assert_eq!(stats.retry_count, 0);
        assert_eq!(stats.recovery_success_count, 0);
        assert_eq!(stats.recovery_failure_count, 0);
        assert!(stats.last_error_time.is_none());
        assert!(stats.error_type_counts.is_empty());
    }

    #[tokio::test]
    async fn test_network_error_classification() {
        let manager = ErrorRecoveryManager::new(RecoveryConfig::default());

        // Non-timeout, non-connect network error -> Retry
        let net_err = TuiError::Network("builder error: invalid URL".to_string());
        assert_eq!(
            manager.get_recovery_strategy(&net_err),
            RecoveryStrategy::Retry
        );

        // Connect error -> RetryWithBackoff
        let connect_err = TuiError::Network("connection refused".to_string());
        assert_eq!(
            manager.get_recovery_strategy(&connect_err),
            RecoveryStrategy::RetryWithBackoff
        );

        // Timeout error -> RetryWithBackoff
        let timeout_err = TuiError::Network("request timed out".to_string());
        assert_eq!(
            manager.get_recovery_strategy(&timeout_err),
            RecoveryStrategy::RetryWithBackoff
        );
    }

    #[test]
    fn test_provider_error_classification() {
        let manager = ErrorRecoveryManager::new(RecoveryConfig::default());

        // Rate limit keywords -> RetryWithBackoff
        let err = TuiError::Provider("rate limit exceeded".to_string());
        assert_eq!(
            manager.get_recovery_strategy(&err),
            RecoveryStrategy::RetryWithBackoff
        );

        // Overloaded keyword -> RetryWithBackoff
        let err = TuiError::Provider("server is overloaded".to_string());
        assert_eq!(
            manager.get_recovery_strategy(&err),
            RecoveryStrategy::RetryWithBackoff
        );

        // Generic provider error -> Retry
        let err = TuiError::Provider("internal server error".to_string());
        assert_eq!(manager.get_recovery_strategy(&err), RecoveryStrategy::Retry);
    }

    #[test]
    fn test_provider_keyword_detection() {
        let manager = ErrorRecoveryManager::new(RecoveryConfig::default());

        // Messages that should NOT match rate/limit/overloaded -> Retry
        let err = TuiError::Provider("provider unavailable".to_string());
        assert_eq!(manager.get_recovery_strategy(&err), RecoveryStrategy::Retry);

        let err = TuiError::Provider("api connection failed".to_string());
        assert_eq!(manager.get_recovery_strategy(&err), RecoveryStrategy::Retry);

        let err = TuiError::Provider("request timeout".to_string());
        assert_eq!(manager.get_recovery_strategy(&err), RecoveryStrategy::Retry);

        // Verify that actual trigger keywords still work
        let err = TuiError::Provider("rate limit".to_string());
        assert_eq!(
            manager.get_recovery_strategy(&err),
            RecoveryStrategy::RetryWithBackoff
        );
    }

    #[tokio::test]
    async fn test_recovery_rate_calculation() {
        let manager = ErrorRecoveryManager::new(RecoveryConfig::default());

        // No recoveries -> rate = 0%
        let stats = manager.get_stats().await;
        assert!((stats.recovery_success_rate() - 0.0).abs() < f64::EPSILON);

        // 3 successes, 1 failure -> rate = 75%
        manager.record_recovery_success().await;
        manager.record_recovery_success().await;
        manager.record_recovery_success().await;
        manager.record_recovery_failure().await;

        let stats = manager.get_stats().await;
        assert!((stats.recovery_success_rate() - 75.0).abs() < f64::EPSILON);
    }

    #[tokio::test]
    async fn test_recovery_rate_trigger() {
        let config = RecoveryConfig {
            enable_self_healing: true,
            self_healing_interval: Duration::from_secs(0),
            ..Default::default()
        };
        let manager = ErrorRecoveryManager::new(config);

        // 11 recovery failures, 0 successes -> rate = 0% (< 50%, > 10 total)
        for _ in 0..11 {
            manager.record_recovery_failure().await;
        }

        // Set last_error_time to past so needs_self_healing returns true
        {
            let mut stats = manager.stats.lock().await;
            stats.last_error_time = Some(Instant::now() - Duration::from_secs(1));
        }

        assert!(manager.perform_self_healing().await);

        // 验证自愈后统计信息被重置
        let stats = manager.get_stats().await;
        assert_eq!(stats.recovery_failure_count, 0);
        assert_eq!(stats.recovery_success_count, 0);
        assert!(stats.last_error_time.is_none());
    }

    #[tokio::test]
    async fn test_recovery_rate_no_trigger_above_threshold() {
        let config = RecoveryConfig {
            enable_self_healing: true,
            self_healing_interval: Duration::from_secs(0),
            ..Default::default()
        };
        let manager = ErrorRecoveryManager::new(config);

        // 6 successes + 4 failures = 10 total, rate = 60% > 50% -> no trigger
        for _ in 0..6 {
            manager.record_recovery_success().await;
        }
        for _ in 0..4 {
            manager.record_recovery_failure().await;
        }
        {
            let mut stats = manager.stats.lock().await;
            stats.last_error_time = Some(Instant::now() - Duration::from_secs(120));
        }

        assert!(!manager.perform_self_healing().await);
    }

    #[tokio::test]
    async fn test_recovery_rate_no_trigger_few_attempts() {
        let config = RecoveryConfig {
            enable_self_healing: true,
            self_healing_interval: Duration::from_secs(0),
            ..Default::default()
        };
        let manager = ErrorRecoveryManager::new(config);

        // 2 successes + 5 failures = 7 total <= 10, rate ≈ 28.6% < 50% -> but not enough attempts
        for _ in 0..2 {
            manager.record_recovery_success().await;
        }
        for _ in 0..5 {
            manager.record_recovery_failure().await;
        }
        {
            let mut stats = manager.stats.lock().await;
            stats.last_error_time = Some(Instant::now() - Duration::from_secs(120));
        }

        assert!(!manager.perform_self_healing().await);
    }
}
