#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap
)]
//! TUI 压力测试模块
//!
//! 验证 TUI 在高并发、大量数据、长时间运行等情况下的稳定性。

use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;
use tokio::task::JoinSet;

/// 压力测试配置
#[derive(Debug, Clone)]
pub struct StressTestConfig {
    /// 并发任务数量
    pub concurrency: usize,
    /// 每个任务的迭代次数
    pub iterations: usize,
    /// 测试超时时间
    pub timeout: Duration,
    /// 是否记录详细日志
    pub verbose: bool,
}

impl Default for StressTestConfig {
    fn default() -> Self {
        Self {
            concurrency: 10,
            iterations: 100,
            timeout: Duration::from_secs(30),
            verbose: false,
        }
    }
}

/// 压力测试结果
#[derive(Debug, Clone)]
pub struct StressTestResult {
    /// 测试名称
    pub test_name: String,
    /// 总耗时
    pub total_duration: Duration,
    /// 成功的迭代数
    pub successful_iterations: usize,
    /// 失败的迭代数
    pub failed_iterations: usize,
    /// 总迭代次数
    pub total_iterations: usize,
    /// 每秒迭代次数
    pub iterations_per_second: f64,
    /// 平均延迟
    pub average_latency: Duration,
    /// 最大延迟
    pub max_latency: Duration,
    /// 最小延迟
    pub min_latency: Duration,
}

impl StressTestResult {
    /// 计算成功率
    #[must_use]
    pub fn success_rate(&self) -> f64 {
        let total = self.successful_iterations + self.failed_iterations;
        if total == 0 {
            0.0
        } else {
            (self.successful_iterations as f64 / total as f64) * 100.0
        }
    }

    /// 检查测试是否通过
    #[must_use]
    pub fn is_passed(&self) -> bool {
        self.success_rate() >= 95.0 && self.average_latency < Duration::from_millis(100)
    }
}

/// 压力测试运行器
pub struct StressTestRunner {
    config: StressTestConfig,
}

impl StressTestRunner {
    /// 创建新的压力测试运行器
    #[must_use]
    pub fn new(config: StressTestConfig) -> Self {
        Self { config }
    }

    /// 运行并发压力测试
    pub async fn run_concurrent_test<F, Fut>(&self, test_name: &str, test_fn: F) -> StressTestResult
    where
        F: Fn(usize) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = Result<(), String>> + Send + 'static,
    {
        let start = Instant::now();
        let results = Arc::new(Mutex::new(Vec::new()));
        let mut join_set = JoinSet::new();
        let test_fn = Arc::new(test_fn);

        // 启动并发任务
        for task_id in 0..self.config.concurrency {
            let results = Arc::clone(&results);
            let iterations = self.config.iterations;
            let test_fn = Arc::clone(&test_fn);

            join_set.spawn(async move {
                let mut task_results = Vec::new();

                for iteration in 0..iterations {
                    let iteration_start = Instant::now();
                    let result = test_fn(task_id * iterations + iteration).await;
                    let iteration_duration = iteration_start.elapsed();

                    task_results.push((result.is_ok(), iteration_duration));

                    if result.is_err() {
                        break;
                    }
                }

                let mut results = results.lock().await;
                results.extend(task_results);
            });
        }

        // 等待所有任务完成或超时
        let timeout_result = tokio::time::timeout(self.config.timeout, async {
            while let Some(result) = join_set.join_next().await {
                if let Err(e) = result {
                    eprintln!("Task panicked: {e}");
                }
            }
        })
        .await;

        if timeout_result.is_err() {
            eprintln!(
                "Test '{}' timed out after {:?}",
                test_name, self.config.timeout
            );
        }

        let total_duration = start.elapsed();
        let results = results.lock().await;

        // 计算统计信息
        let successful_iterations = results.iter().filter(|(success, _)| *success).count();
        let failed_iterations = results.iter().filter(|(success, _)| !*success).count();
        let total_iterations = results.len();

        let latencies: Vec<Duration> = results.iter().map(|(_, duration)| *duration).collect();
        let average_latency = if latencies.is_empty() {
            Duration::ZERO
        } else {
            let total: Duration = latencies.iter().sum();
            total / latencies.len() as u32
        };

        let max_latency = latencies.iter().max().copied().unwrap_or(Duration::ZERO);
        let min_latency = latencies.iter().min().copied().unwrap_or(Duration::ZERO);

        let iterations_per_second = if total_duration.as_secs_f64() > 0.0 {
            total_iterations as f64 / total_duration.as_secs_f64()
        } else {
            0.0
        };

        StressTestResult {
            test_name: test_name.to_string(),
            total_duration,
            successful_iterations,
            failed_iterations,
            total_iterations,
            iterations_per_second,
            average_latency,
            max_latency,
            min_latency,
        }
    }

    /// 运行内存压力测试
    #[allow(clippy::unused_async)]
    pub async fn run_memory_stress_test(&self, test_name: &str) -> StressTestResult {
        let start = Instant::now();
        let mut results = Vec::new();
        // 保持最近 10 个分配以产生真实内存压力
        let mut allocated: Vec<Vec<u8>> = Vec::with_capacity(10);

        for i in 0..self.config.iterations {
            let iteration_start = Instant::now();

            // 尝试分配 1MB 内存，使用 try_reserve 检测分配失败
            let mut data = Vec::new();
            if data.try_reserve(1024 * 1024).is_err() {
                results.push((false, iteration_start.elapsed()));
                if self.config.verbose {
                    println!(
                        "Memory stress test iteration {i}/{}: allocation failed",
                        self.config.iterations
                    );
                }
                continue;
            }
            data.resize(1024 * 1024, 0xAA);

            // 验证内存已正确写入（读取首尾字节）
            let valid = data[0] == 0xAA && data[data.len() - 1] == 0xAA;
            if !valid {
                results.push((false, iteration_start.elapsed()));
                continue;
            }

            // 保持最近 10 个分配以产生真实内存压力
            if allocated.len() >= 10 {
                allocated.remove(0);
            }
            allocated.push(data);

            let iteration_duration = iteration_start.elapsed();
            results.push((true, iteration_duration));

            if self.config.verbose && i % 100 == 0 {
                println!(
                    "Memory stress test iteration {i}/{}, holding {}MB",
                    self.config.iterations,
                    allocated.len()
                );
            }
        }

        let total_duration = start.elapsed();
        let successful_iterations = results.iter().filter(|(success, _)| *success).count();
        let failed_iterations = results.iter().filter(|(success, _)| !*success).count();
        let total_iterations = results.len();

        let latencies: Vec<Duration> = results.iter().map(|(_, duration)| *duration).collect();
        let average_latency = if latencies.is_empty() {
            Duration::ZERO
        } else {
            let total: Duration = latencies.iter().sum();
            total / latencies.len() as u32
        };

        let max_latency = latencies.iter().max().copied().unwrap_or(Duration::ZERO);
        let min_latency = latencies.iter().min().copied().unwrap_or(Duration::ZERO);

        let iterations_per_second = if total_duration.as_secs_f64() > 0.0 {
            total_iterations as f64 / total_duration.as_secs_f64()
        } else {
            0.0
        };

        StressTestResult {
            test_name: test_name.to_string(),
            total_duration,
            successful_iterations,
            failed_iterations,
            total_iterations,
            iterations_per_second,
            average_latency,
            max_latency,
            min_latency,
        }
    }

    /// 运行 CPU 压力测试
    #[allow(clippy::unused_async)]
    pub async fn run_cpu_stress_test(&self, test_name: &str) -> StressTestResult {
        let start = Instant::now();
        let mut results = Vec::new();

        for i in 0..self.config.iterations {
            let iteration_start = Instant::now();

            // CPU 密集型计算：计算 sum(j^2 for j in 0..10000) 并验证结果
            // 公式: (n-1)*n*(2n-1)/6, n=10000 -> 9999*10000*19999/6 = 333283335000
            let n: u64 = 10_000;
            let mut sum: u64 = 0;
            for j in 0..n {
                sum = sum.wrapping_add(j.wrapping_mul(j));
            }
            let expected = (n - 1) * n * (2 * n - 1) / 6;

            let success = sum == expected;
            let iteration_duration = iteration_start.elapsed();
            results.push((success, iteration_duration));

            if self.config.verbose && i % 100 == 0 {
                println!("CPU stress test iteration {i}/{}", self.config.iterations);
            }
        }

        let total_duration = start.elapsed();
        let successful_iterations = results.iter().filter(|(success, _)| *success).count();
        let failed_iterations = results.iter().filter(|(success, _)| !*success).count();
        let total_iterations = results.len();

        let latencies: Vec<Duration> = results.iter().map(|(_, duration)| *duration).collect();
        let average_latency = if latencies.is_empty() {
            Duration::ZERO
        } else {
            let total: Duration = latencies.iter().sum();
            total / latencies.len() as u32
        };

        let max_latency = latencies.iter().max().copied().unwrap_or(Duration::ZERO);
        let min_latency = latencies.iter().min().copied().unwrap_or(Duration::ZERO);

        let iterations_per_second = if total_duration.as_secs_f64() > 0.0 {
            total_iterations as f64 / total_duration.as_secs_f64()
        } else {
            0.0
        };

        StressTestResult {
            test_name: test_name.to_string(),
            total_duration,
            successful_iterations,
            failed_iterations,
            total_iterations,
            iterations_per_second,
            average_latency,
            max_latency,
            min_latency,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_stress_test_runner_concurrent() {
        let config = StressTestConfig {
            concurrency: 5,
            iterations: 10,
            timeout: Duration::from_secs(10),
            verbose: false,
        };

        let runner = StressTestRunner::new(config);
        let result = runner
            .run_concurrent_test("test_concurrent", |_id| async { Ok(()) })
            .await;

        assert_eq!(result.successful_iterations, 50); // 5 * 10
        assert_eq!(result.failed_iterations, 0);
        assert!(result.is_passed());
    }

    #[tokio::test]
    async fn test_stress_test_runner_with_failures() {
        let config = StressTestConfig {
            concurrency: 5,
            iterations: 10,
            timeout: Duration::from_secs(10),
            verbose: false,
        };

        let runner = StressTestRunner::new(config);
        let result = runner
            .run_concurrent_test("test_with_failures", |id| async move {
                if id % 2 == 0 {
                    Ok(())
                } else {
                    Err("test error".to_string())
                }
            })
            .await;

        assert!(result.failed_iterations > 0);
        assert!(result.success_rate() < 100.0);
    }

    #[tokio::test]
    async fn test_stress_test_runner_memory() {
        let config = StressTestConfig {
            concurrency: 1,
            iterations: 10,
            timeout: Duration::from_secs(10),
            verbose: false,
        };

        let runner = StressTestRunner::new(config);
        let result = runner.run_memory_stress_test("test_memory").await;

        assert_eq!(result.total_iterations, 10);
        assert!(result.is_passed());
    }

    #[tokio::test]
    async fn test_stress_test_runner_cpu() {
        let config = StressTestConfig {
            concurrency: 1,
            iterations: 10,
            timeout: Duration::from_secs(10),
            verbose: false,
        };

        let runner = StressTestRunner::new(config);
        let result = runner.run_cpu_stress_test("test_cpu").await;

        assert_eq!(result.total_iterations, 10);
        assert!(result.is_passed());
    }

    #[test]
    fn test_stress_test_config_default() {
        let config = StressTestConfig::default();
        assert_eq!(config.concurrency, 10);
        assert_eq!(config.iterations, 100);
        assert_eq!(config.timeout, Duration::from_secs(30));
        assert!(!config.verbose);
    }

    #[test]
    fn test_stress_test_result_success_rate() {
        let result = StressTestResult {
            test_name: "test".to_string(),
            total_duration: Duration::from_secs(1),
            successful_iterations: 95,
            failed_iterations: 5,
            total_iterations: 100,
            iterations_per_second: 100.0,
            average_latency: Duration::from_millis(10),
            max_latency: Duration::from_millis(50),
            min_latency: Duration::from_millis(1),
        };

        assert!((result.success_rate() - 95.0).abs() < f64::EPSILON);
        assert!(result.is_passed());
    }

    #[test]
    fn test_stress_test_result_is_passed() {
        let result = StressTestResult {
            test_name: "test".to_string(),
            total_duration: Duration::from_secs(1),
            successful_iterations: 100,
            failed_iterations: 0,
            total_iterations: 100,
            iterations_per_second: 100.0,
            average_latency: Duration::from_millis(10),
            max_latency: Duration::from_millis(50),
            min_latency: Duration::from_millis(1),
        };

        assert!(result.is_passed());
    }

    #[test]
    fn test_stress_test_result_is_not_passed_low_success_rate() {
        let result = StressTestResult {
            test_name: "test".to_string(),
            total_duration: Duration::from_secs(1),
            successful_iterations: 90,
            failed_iterations: 10,
            total_iterations: 100,
            iterations_per_second: 100.0,
            average_latency: Duration::from_millis(10),
            max_latency: Duration::from_millis(50),
            min_latency: Duration::from_millis(1),
        };

        assert!(!result.is_passed());
    }

    #[test]
    fn test_stress_test_result_is_not_passed_high_latency() {
        let result = StressTestResult {
            test_name: "test".to_string(),
            total_duration: Duration::from_secs(1),
            successful_iterations: 100,
            failed_iterations: 0,
            total_iterations: 100,
            iterations_per_second: 100.0,
            average_latency: Duration::from_millis(200),
            max_latency: Duration::from_millis(500),
            min_latency: Duration::from_millis(100),
        };

        assert!(!result.is_passed());
    }

    #[test]
    fn test_stress_test_result_zero_iterations() {
        let result = StressTestResult {
            test_name: "test".to_string(),
            total_duration: Duration::from_secs(1),
            successful_iterations: 0,
            failed_iterations: 0,
            total_iterations: 0,
            iterations_per_second: 0.0,
            average_latency: Duration::ZERO,
            max_latency: Duration::ZERO,
            min_latency: Duration::ZERO,
        };

        assert!((result.success_rate() - 0.0).abs() < f64::EPSILON);
        assert!(!result.is_passed());
    }
}
