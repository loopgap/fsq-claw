//! ExecutionKernel dispatch latency benchmarks
//!
//! Measures dispatch throughput, session management, and LRU eviction
//! performance under realistic load patterns.

use criterion::{BenchmarkId, Criterion, black_box, criterion_group, criterion_main};
use std::sync::Arc;

use async_trait::async_trait;
use claw_api::{
    Action, ActionKind, ExecutionRequest, ExecutionState, Tool, error::Result as ClawResult,
};
use claw_runtime::execution::ExecutionKernel;
use claw_tools::registry::PolicyGate;

// ============================================================================
// Mock tool
// ============================================================================

struct EchoTool;

#[async_trait]
impl Tool for EchoTool {
    fn name(&self) -> &'static str {
        "echo"
    }

    fn description(&self) -> &'static str {
        "echo benchmark tool"
    }

    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({"type": "object"})
    }

    async fn execute(&self, arguments: serde_json::Value) -> ClawResult<String> {
        Ok(arguments
            .get("text")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("ok")
            .to_string())
    }
}

// ============================================================================
// Helpers
// ============================================================================

fn make_request(trace_id: &str, action_id: &str) -> ExecutionRequest {
    ExecutionRequest::new(
        trace_id,
        "benchmark goal",
        Action::new(
            action_id,
            ActionKind::Custom("echo".to_string()),
            "echo",
            serde_json::json!({"text": "hello"}),
        ),
    )
}

fn create_kernel() -> ExecutionKernel {
    ExecutionKernel::with_tools(vec![Arc::new(EchoTool)], PolicyGate::default())
}

// ============================================================================
// Benchmarks
// ============================================================================

fn bench_dispatch_single(c: &mut Criterion) {
    let mut group = c.benchmark_group("dispatch");
    group.sample_size(100);

    group.bench_function("single_dispatch", |b| {
        let rt = tokio::runtime::Runtime::new().unwrap();
        b.iter(|| {
            rt.block_on(async {
                let kernel = create_kernel();
                let request = make_request("bench-trace", "bench-action");
                let result = kernel.dispatch(request).await;
                assert_eq!(result.state, ExecutionState::Succeeded);
                black_box(result)
            })
        })
    });

    group.finish();
}

fn bench_dispatch_session_reuse(c: &mut Criterion) {
    let mut group = c.benchmark_group("dispatch_session_reuse");
    group.sample_size(100);

    // Benchmark repeated dispatches into the same session (common agent pattern).
    group.bench_function("same_session_10_steps", |b| {
        let rt = tokio::runtime::Runtime::new().unwrap();
        b.iter(|| {
            rt.block_on(async {
                let kernel = create_kernel();
                for i in 0..10 {
                    let request = make_request("reused-trace", &format!("action-{i}"));
                    let result = kernel.dispatch(request).await;
                    assert_eq!(result.state, ExecutionState::Succeeded);
                }
                black_box(kernel.session("reused-trace").await)
            })
        })
    });

    group.finish();
}

fn bench_dispatch_many_sessions(c: &mut Criterion) {
    let mut group = c.benchmark_group("dispatch_many_sessions");
    group.sample_size(50);

    for session_count in [100, 500, 1000] {
        group.bench_with_input(
            BenchmarkId::new("unique_sessions", session_count),
            &session_count,
            |b, &session_count| {
                let rt = tokio::runtime::Runtime::new().unwrap();
                b.iter(|| {
                    rt.block_on(async {
                        let kernel = create_kernel();
                        for i in 0..session_count {
                            let request =
                                make_request(&format!("trace-{i}"), &format!("action-{i}"));
                            let result = kernel.dispatch(request).await;
                            assert_eq!(result.state, ExecutionState::Succeeded);
                        }
                        black_box(kernel.metrics().await)
                    })
                })
            },
        );
    }

    group.finish();
}

fn bench_session_read_operations(c: &mut Criterion) {
    let mut group = c.benchmark_group("session_reads");
    group.sample_size(100);

    // Pre-populate a kernel with sessions.
    let rt = tokio::runtime::Runtime::new().unwrap();
    let kernel = rt.block_on(async {
        let kernel = create_kernel();
        for i in 0..500 {
            let request = make_request(&format!("read-trace-{i}"), &format!("action-{i}"));
            kernel.dispatch(request).await;
        }
        kernel
    });

    group.bench_function("session_lookup_hit", |b| {
        b.iter(|| rt.block_on(async { black_box(kernel.session("read-trace-250").await) }))
    });

    group.bench_function("session_lookup_miss", |b| {
        b.iter(|| rt.block_on(async { black_box(kernel.session("nonexistent").await) }))
    });

    group.bench_function("metrics_snapshot", |b| {
        b.iter(|| rt.block_on(async { black_box(kernel.metrics().await) }))
    });

    group.bench_function("health_snapshot", |b| {
        b.iter(|| rt.block_on(async { black_box(kernel.health().await) }))
    });

    group.finish();
}

criterion_group!(
    dispatch_benches,
    bench_dispatch_single,
    bench_dispatch_session_reuse,
    bench_dispatch_many_sessions,
    bench_session_read_operations,
);
criterion_main!(dispatch_benches);
