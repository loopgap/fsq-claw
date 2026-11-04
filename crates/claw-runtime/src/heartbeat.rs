//! Heartbeat health check system for monitoring runtime components

use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{Mutex, watch};
use tokio::task::JoinHandle;
use tracing::{info, warn};

/// Health status of the runtime
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HealthStatus {
    /// All systems operational
    Healthy,
    /// Some systems degraded but still functional
    Degraded,
    /// Critical systems unavailable
    Unhealthy,
}

impl std::fmt::Display for HealthStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HealthStatus::Healthy => write!(f, "Healthy"),
            HealthStatus::Degraded => write!(f, "Degraded"),
            HealthStatus::Unhealthy => write!(f, "Unhealthy"),
        }
    }
}

/// Result of a single health check component
#[derive(Debug, Clone)]
pub struct ComponentHealth {
    /// Name of the component
    pub name: String,
    /// Whether the component is healthy
    pub healthy: bool,
    /// Optional status message
    pub message: Option<String>,
    /// Response time in milliseconds
    pub latency_ms: u64,
}

/// Aggregated health report
#[derive(Debug, Clone)]
pub struct HealthReport {
    /// Overall health status
    pub status: HealthStatus,
    /// Individual component health
    pub components: Vec<ComponentHealth>,
    /// Timestamp of the check
    pub checked_at: Instant,
}

/// Health check function type
pub type HealthCheckFn = Box<
    dyn Fn() -> std::pin::Pin<Box<dyn std::future::Future<Output = ComponentHealth> + Send>>
        + Send
        + Sync,
>;
type HealthChecks = Arc<Mutex<Vec<(String, HealthCheckFn)>>>;

/// Configuration for the heartbeat manager
#[derive(Debug, Clone)]
pub struct HeartbeatConfig {
    /// Interval between health checks
    pub interval: Duration,
    /// Timeout for individual health checks
    pub check_timeout: Duration,
    /// Number of consecutive failures before marking unhealthy
    pub failure_threshold: u32,
}

impl Default for HeartbeatConfig {
    fn default() -> Self {
        Self {
            interval: Duration::from_secs(30),
            check_timeout: Duration::from_secs(5),
            failure_threshold: 3,
        }
    }
}

/// Execute a single health check cycle (shared implementation used by `check()` and `start()`)
async fn run_health_check_cycle(
    checks: &HealthChecks,
    report: &Arc<Mutex<HealthReport>>,
    failure_count: &Arc<Mutex<u32>>,
    config: &HeartbeatConfig,
) -> HealthReport {
    let checks_guard = checks.lock().await;
    let mut components = Vec::new();

    for (name, check_fn) in checks_guard.iter() {
        let start = Instant::now();
        let timeout = config.check_timeout;

        let result = tokio::time::timeout(timeout, check_fn()).await;

        let component = match result {
            Ok(mut health) => {
                health.latency_ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
                health
            }
            Err(_) => ComponentHealth {
                name: name.clone(),
                healthy: false,
                message: Some("Health check timed out".to_string()),
                latency_ms: u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX),
            },
        };

        components.push(component);
    }
    drop(checks_guard);

    // Determine overall status
    let unhealthy_count = components.iter().filter(|c| !c.healthy).count();
    let total = components.len();

    let status = if total == 0 || unhealthy_count == 0 {
        HealthStatus::Healthy
    } else if unhealthy_count < total {
        HealthStatus::Degraded
    } else {
        HealthStatus::Unhealthy
    };

    let new_report = HealthReport {
        status,
        components,
        checked_at: Instant::now(),
    };

    // Update failure count and apply threshold logic
    let mut count = failure_count.lock().await;
    if status == HealthStatus::Unhealthy {
        *count += 1;
        if *count >= config.failure_threshold {
            warn!(
                "Health check CRITICAL: {} consecutive failures (threshold: {}) — system may need intervention",
                *count, config.failure_threshold
            );
        } else {
            warn!(
                "Health check failed (consecutive failures: {}/{})",
                *count, config.failure_threshold
            );
        }
    } else {
        if *count > 0 {
            info!("Health recovered after {} failures", *count);
        }
        *count = 0;
    }
    drop(count);

    // Update stored report
    let mut stored = report.lock().await;
    *stored = new_report.clone();

    new_report
}

/// Manages periodic health checks for the runtime
pub struct HeartbeatManager {
    /// Configuration
    config: HeartbeatConfig,
    /// Registered health check functions
    checks: HealthChecks,
    /// Current health report
    report: Arc<Mutex<HealthReport>>,
    /// Background task handle
    handle: Arc<Mutex<Option<JoinHandle<()>>>>,
    /// Shutdown signal sender
    shutdown_tx: watch::Sender<bool>,
    /// Shutdown signal receiver (cloned for background task)
    shutdown_rx: watch::Receiver<bool>,
    /// Consecutive failure count
    failure_count: Arc<Mutex<u32>>,
}

impl HeartbeatManager {
    /// Create a new heartbeat manager
    #[must_use]
    pub fn new(config: HeartbeatConfig) -> Self {
        let (shutdown_tx, shutdown_rx) = watch::channel(false);

        Self {
            config,
            checks: Arc::new(Mutex::new(Vec::new())),
            report: Arc::new(Mutex::new(HealthReport {
                status: HealthStatus::Healthy,
                components: Vec::new(),
                checked_at: Instant::now(),
            })),
            handle: Arc::new(Mutex::new(None)),
            shutdown_tx,
            shutdown_rx,
            failure_count: Arc::new(Mutex::new(0)),
        }
    }

    /// Register a health check function
    pub async fn register_check<F, Fut>(&self, name: &str, check_fn: F)
    where
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = ComponentHealth> + Send + 'static,
    {
        let boxed: HealthCheckFn = Box::new(move || Box::pin(check_fn()));
        let mut checks = self.checks.lock().await;
        checks.push((name.to_string(), boxed));
    }

    /// Execute a single health check cycle
    pub async fn check(&self) -> HealthReport {
        run_health_check_cycle(
            &self.checks,
            &self.report,
            &self.failure_count,
            &self.config,
        )
        .await
    }

    /// Start periodic health checks in the background
    pub async fn start(&self) {
        let mut handle = self.handle.lock().await;

        // Don't start if already running
        if handle.is_some() {
            return;
        }

        let checks = self.checks.clone();
        let report = self.report.clone();
        let failure_count = self.failure_count.clone();
        let config = self.config.clone();
        let interval_duration = config.interval;
        let mut shutdown_rx = self.shutdown_rx.clone();

        let task = tokio::spawn(async move {
            let mut interval = tokio::time::interval(config.interval);

            loop {
                tokio::select! {
                    _ = interval.tick() => {
                        run_health_check_cycle(&checks, &report, &failure_count, &config).await;
                    }
                    _ = shutdown_rx.changed() => {
                        if *shutdown_rx.borrow() {
                            info!("Heartbeat manager shutting down");
                            break;
                        }
                    }
                }
            }
        });

        *handle = Some(task);
        info!(
            "Heartbeat manager started (interval: {:?})",
            interval_duration
        );
    }

    /// Stop the periodic health checks
    pub async fn stop(&self) {
        // Send shutdown signal
        let _ = self.shutdown_tx.send(true);

        // Wait for task to complete
        let mut handle = self.handle.lock().await;
        if let Some(h) = handle.take() {
            let _ = h.await;
        }
        info!("Heartbeat manager stopped");
    }

    /// Get the current health status
    pub async fn status(&self) -> HealthStatus {
        let report = self.report.lock().await;
        report.status
    }

    /// Get the full health report
    pub async fn report(&self) -> HealthReport {
        let report = self.report.lock().await;
        report.clone()
    }

    /// Get the number of consecutive failures
    pub async fn failure_count(&self) -> u32 {
        let count = self.failure_count.lock().await;
        *count
    }

    /// Check if the heartbeat manager is running
    pub async fn is_running(&self) -> bool {
        let handle = self.handle.lock().await;
        handle.is_some()
    }
}

impl Default for HeartbeatManager {
    fn default() -> Self {
        Self::new(HeartbeatConfig::default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    fn healthy_check() -> ComponentHealth {
        ComponentHealth {
            name: "test".to_string(),
            healthy: true,
            message: Some("OK".to_string()),
            latency_ms: 0,
        }
    }

    fn unhealthy_check() -> ComponentHealth {
        ComponentHealth {
            name: "test".to_string(),
            healthy: false,
            message: Some("Failed".to_string()),
            latency_ms: 0,
        }
    }

    #[test]
    fn test_health_status_display() {
        assert_eq!(HealthStatus::Healthy.to_string(), "Healthy");
        assert_eq!(HealthStatus::Degraded.to_string(), "Degraded");
        assert_eq!(HealthStatus::Unhealthy.to_string(), "Unhealthy");
    }

    #[test]
    fn test_health_status_equality() {
        assert_eq!(HealthStatus::Healthy, HealthStatus::Healthy);
        assert_ne!(HealthStatus::Healthy, HealthStatus::Unhealthy);
    }

    #[test]
    fn test_heartbeat_config_default() {
        let config = HeartbeatConfig::default();
        assert_eq!(config.interval, Duration::from_secs(30));
        assert_eq!(config.check_timeout, Duration::from_secs(5));
        assert_eq!(config.failure_threshold, 3);
    }

    #[test]
    fn test_heartbeat_manager_default() {
        let manager = HeartbeatManager::default();
        assert_eq!(manager.config.interval, Duration::from_secs(30));
    }

    #[tokio::test]
    async fn test_initial_status_healthy() {
        let manager = HeartbeatManager::new(HeartbeatConfig::default());
        assert_eq!(manager.status().await, HealthStatus::Healthy);
        assert_eq!(manager.failure_count().await, 0);
    }

    #[tokio::test]
    async fn test_register_check() {
        let manager = HeartbeatManager::new(HeartbeatConfig::default());

        manager
            .register_check("provider", || async {
                ComponentHealth {
                    name: "provider".to_string(),
                    healthy: true,
                    message: None,
                    latency_ms: 0,
                }
            })
            .await;

        let checks = manager.checks.lock().await;
        assert_eq!(checks.len(), 1);
        assert_eq!(checks[0].0, "provider");
    }

    #[tokio::test]
    async fn test_check_all_healthy() {
        let manager = HeartbeatManager::new(HeartbeatConfig::default());

        manager
            .register_check("comp1", || async { healthy_check() })
            .await;
        manager
            .register_check("comp2", || async {
                ComponentHealth {
                    name: "comp2".to_string(),
                    healthy: true,
                    message: Some("OK".to_string()),
                    latency_ms: 0,
                }
            })
            .await;

        let report = manager.check().await;
        assert_eq!(report.status, HealthStatus::Healthy);
        assert_eq!(report.components.len(), 2);
        assert!(report.components.iter().all(|c| c.healthy));
    }

    #[tokio::test]
    async fn test_check_one_unhealthy() {
        let manager = HeartbeatManager::new(HeartbeatConfig::default());

        manager
            .register_check("healthy", || async { healthy_check() })
            .await;
        manager
            .register_check("unhealthy", || async { unhealthy_check() })
            .await;

        let report = manager.check().await;
        assert_eq!(report.status, HealthStatus::Degraded);
        assert_eq!(report.components.len(), 2);
    }

    #[tokio::test]
    async fn test_check_all_unhealthy() {
        let manager = HeartbeatManager::new(HeartbeatConfig::default());

        manager
            .register_check("comp1", || async { unhealthy_check() })
            .await;
        manager
            .register_check("comp2", || async { unhealthy_check() })
            .await;

        let report = manager.check().await;
        assert_eq!(report.status, HealthStatus::Unhealthy);
    }

    #[tokio::test]
    async fn test_check_no_components() {
        let manager = HeartbeatManager::new(HeartbeatConfig::default());
        let report = manager.check().await;
        assert_eq!(report.status, HealthStatus::Healthy);
        assert!(report.components.is_empty());
    }

    #[tokio::test]
    async fn test_failure_count_increments() {
        let manager = HeartbeatManager::new(HeartbeatConfig::default());

        manager
            .register_check("fail", || async { unhealthy_check() })
            .await;

        manager.check().await;
        assert_eq!(manager.failure_count().await, 1);

        manager.check().await;
        assert_eq!(manager.failure_count().await, 2);

        manager.check().await;
        assert_eq!(manager.failure_count().await, 3);
    }

    #[tokio::test]
    async fn test_failure_count_resets_on_success() {
        let manager = HeartbeatManager::new(HeartbeatConfig::default());

        let counter = Arc::new(AtomicU32::new(0));
        let counter_clone = counter.clone();

        manager
            .register_check("dynamic", move || {
                let count = counter_clone.fetch_add(1, Ordering::SeqCst);
                async move {
                    if count < 2 {
                        unhealthy_check()
                    } else {
                        healthy_check()
                    }
                }
            })
            .await;

        // First two checks fail
        manager.check().await;
        assert_eq!(manager.failure_count().await, 1);
        manager.check().await;
        assert_eq!(manager.failure_count().await, 2);

        // Third check succeeds
        manager.check().await;
        assert_eq!(manager.failure_count().await, 0);
    }

    #[tokio::test]
    async fn test_status_reflects_last_check() {
        let manager = HeartbeatManager::new(HeartbeatConfig::default());

        manager
            .register_check("ok", || async { healthy_check() })
            .await;
        assert_eq!(manager.status().await, HealthStatus::Healthy);

        manager.check().await;
        assert_eq!(manager.status().await, HealthStatus::Healthy);
    }

    #[tokio::test]
    async fn test_report_contains_components() {
        let manager = HeartbeatManager::new(HeartbeatConfig::default());

        manager
            .register_check("provider", || async {
                ComponentHealth {
                    name: "provider".to_string(),
                    healthy: true,
                    message: Some("Connected".to_string()),
                    latency_ms: 10,
                }
            })
            .await;

        manager
            .register_check("memory", || async {
                ComponentHealth {
                    name: "memory".to_string(),
                    healthy: false,
                    message: Some("Disconnected".to_string()),
                    latency_ms: 0,
                }
            })
            .await;

        let report = manager.check().await;
        assert_eq!(report.status, HealthStatus::Degraded);
        assert_eq!(report.components.len(), 2);

        let provider = report
            .components
            .iter()
            .find(|c| c.name == "provider")
            .unwrap();
        assert!(provider.healthy);
        assert_eq!(provider.message, Some("Connected".to_string()));

        let memory = report
            .components
            .iter()
            .find(|c| c.name == "memory")
            .unwrap();
        assert!(!memory.healthy);
    }

    #[tokio::test]
    async fn test_start_and_stop() {
        let config = HeartbeatConfig {
            interval: Duration::from_millis(50),
            ..HeartbeatConfig::default()
        };
        let manager = HeartbeatManager::new(config);

        manager
            .register_check("test", || async { healthy_check() })
            .await;

        assert!(!manager.is_running().await);

        manager.start().await;
        assert!(manager.is_running().await);

        // Let it run for a bit
        tokio::time::sleep(Duration::from_millis(120)).await;

        manager.stop().await;
        assert!(!manager.is_running().await);
    }

    #[tokio::test]
    async fn test_start_idempotent() {
        let config = HeartbeatConfig {
            interval: Duration::from_millis(50),
            ..HeartbeatConfig::default()
        };
        let manager = HeartbeatManager::new(config);

        manager.start().await;
        assert!(manager.is_running().await);

        // Starting again should not create a new task
        manager.start().await;
        assert!(manager.is_running().await);

        manager.stop().await;
    }

    #[tokio::test]
    async fn test_stop_when_not_running() {
        let manager = HeartbeatManager::new(HeartbeatConfig::default());
        // Should not panic
        manager.stop().await;
        assert!(!manager.is_running().await);
    }

    #[tokio::test]
    async fn test_check_timeout() {
        let config = HeartbeatConfig {
            check_timeout: Duration::from_millis(50),
            ..HeartbeatConfig::default()
        };
        let manager = HeartbeatManager::new(config);

        manager
            .register_check("slow", || async {
                // Simulate a slow check
                tokio::time::sleep(Duration::from_millis(200)).await;
                healthy_check()
            })
            .await;

        let report = manager.check().await;
        assert_eq!(report.status, HealthStatus::Unhealthy);
        assert_eq!(report.components.len(), 1);
        assert!(!report.components[0].healthy);
        assert!(
            report.components[0]
                .message
                .as_ref()
                .unwrap()
                .contains("timed out")
        );
    }

    #[tokio::test]
    async fn test_check_latency_recorded() {
        let manager = HeartbeatManager::new(HeartbeatConfig::default());

        manager
            .register_check("fast", || async {
                tokio::time::sleep(Duration::from_millis(10)).await;
                ComponentHealth {
                    name: "fast".to_string(),
                    healthy: true,
                    message: None,
                    latency_ms: 0, // Will be overwritten
                }
            })
            .await;

        let report = manager.check().await;
        assert!(report.components[0].latency_ms >= 10);
    }

    #[tokio::test]
    async fn test_component_health_clone() {
        let health = ComponentHealth {
            name: "test".to_string(),
            healthy: true,
            message: Some("OK".to_string()),
            latency_ms: 5,
        };
        let cloned = health.clone();
        assert_eq!(cloned.name, "test");
        assert!(cloned.healthy);
    }

    #[tokio::test]
    async fn test_health_report_clone() {
        let manager = HeartbeatManager::new(HeartbeatConfig::default());
        manager
            .register_check("test", || async { healthy_check() })
            .await;

        let report1 = manager.check().await;
        let report2 = report1.clone();

        assert_eq!(report1.status, report2.status);
        assert_eq!(report1.components.len(), report2.components.len());
    }
}
