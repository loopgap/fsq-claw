//! Agent 处理延迟基准测试
//!
//! 测试 Agent.process() 在不同场景下的性能：
//! - 纯文本响应
//! - 工具调用场景
//! - 压缩启用/禁用

use criterion::{BenchmarkId, Criterion, black_box, criterion_group, criterion_main};
use std::sync::Arc;

use async_trait::async_trait;
use claw_api::{Provider, Response, Tool, error::Result as ClawResult};
use claw_memory::compression::{CompressionConfig, CompressionStrategy};
use claw_runtime::agent::{Agent, AgentConfig};
use claw_tools::registry::{PolicyGate, ToolProfile, default_registry};

// ============================================================================
// Mock 实现
// ============================================================================

/// 模拟 Provider - 立即返回文本响应
struct MockProvider;

#[async_trait]
impl Provider for MockProvider {
    fn name(&self) -> &'static str {
        "mock"
    }

    async fn is_available(&self) -> bool {
        true
    }

    async fn chat(&self, _request: &claw_api::ChatRequest) -> ClawResult<Response> {
        Ok(Response {
            content: Some("mock response".to_string()),
            tool_calls: None,
            finish_reason: Some("stop".to_string()),
            usage: None,
        })
    }

    async fn stream_chat(
        &self,
        _request: &claw_api::ChatRequest,
    ) -> ClawResult<Box<dyn futures::Stream<Item = ClawResult<claw_api::StreamChunk>> + Send + Unpin>>
    {
        Err(claw_api::ClawError::Provider("not supported".to_string()))
    }

    async fn warmup(&self) -> ClawResult<()> {
        Ok(())
    }

    async fn models(&self) -> ClawResult<Vec<String>> {
        Ok(vec![])
    }
}

/// 模拟 Tool
struct MockTool {
    name: String,
}

#[async_trait]
impl Tool for MockTool {
    fn name(&self) -> &str {
        &self.name
    }

    fn description(&self) -> &'static str {
        "mock benchmark tool"
    }

    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({"type": "object"})
    }

    async fn execute(&self, _arguments: serde_json::Value) -> ClawResult<String> {
        Ok("tool result".to_string())
    }
}

// ============================================================================
// 辅助函数
// ============================================================================

fn create_agent() -> Agent {
    let provider = Arc::new(MockProvider);
    Agent::new(provider, vec![], AgentConfig::default())
}

fn create_agent_with_compressor(strategy: CompressionStrategy) -> Agent {
    let provider = Arc::new(MockProvider);
    let config = CompressionConfig {
        max_tokens: 1000,
        target_tokens: 500,
        preserve_recent_turns: 2,
        strategy,
    };
    Agent::with_compressor(provider, vec![], AgentConfig::default(), config)
}

fn create_agent_with_tools(tool_count: usize) -> Agent {
    let provider = Arc::new(MockProvider);
    let tools: Vec<Arc<dyn Tool>> = (0..tool_count)
        .map(|index| {
            Arc::new(MockTool {
                name: format!("mock_tool_{index}"),
            }) as Arc<dyn Tool>
        })
        .collect();
    Agent::new(provider, tools, AgentConfig::default())
}

/// 通过多次 process 调用构建历史消息
async fn build_history(agent: &mut Agent, rounds: usize) {
    for _ in 0..rounds {
        agent.process("historical message").await.unwrap();
    }
}

// ============================================================================
// 基准测试
// ============================================================================

fn bench_agent_process(c: &mut Criterion) {
    let mut group = c.benchmark_group("agent_process");
    group.sample_size(50);

    // 基础处理 - 纯文本响应
    group.bench_function("text_response", |b| {
        let rt = tokio::runtime::Runtime::new().unwrap();
        b.iter(|| {
            rt.block_on(async {
                let mut agent = create_agent();
                black_box(agent.process("hello").await.unwrap())
            })
        })
    });

    // 多轮对话后处理
    for msg_rounds in [5, 10, 20] {
        group.bench_with_input(
            BenchmarkId::new("after_history", msg_rounds),
            &msg_rounds,
            |b, &msg_rounds| {
                let rt = tokio::runtime::Runtime::new().unwrap();
                b.iter(|| {
                    rt.block_on(async {
                        let mut agent = create_agent();
                        // 通过多次 process 构建历史
                        build_history(&mut agent, msg_rounds).await;
                        black_box(agent.process("new message").await.unwrap())
                    })
                })
            },
        );
    }

    group.finish();
}

fn bench_agent_process_with_compression(c: &mut Criterion) {
    let mut group = c.benchmark_group("agent_compression");
    group.sample_size(50);

    for strategy in [
        CompressionStrategy::Prune,
        CompressionStrategy::Compact,
        CompressionStrategy::Hybrid,
    ] {
        let strategy_name = format!("{:?}", strategy);
        group.bench_with_input(
            BenchmarkId::new("strategy", &strategy_name),
            &strategy,
            |b, strategy| {
                let rt = tokio::runtime::Runtime::new().unwrap();
                b.iter(|| {
                    rt.block_on(async {
                        let mut agent = create_agent_with_compressor(strategy.clone());
                        // 构建足够历史触发压缩
                        build_history(&mut agent, 20).await;
                        black_box(agent.process("new message").await.unwrap())
                    })
                })
            },
        );
    }

    group.finish();
}

fn bench_agent_process_with_tools(c: &mut Criterion) {
    let mut group = c.benchmark_group("agent_tools");
    group.sample_size(50);

    for tool_count in [0, 5, 10, 20] {
        group.bench_with_input(
            BenchmarkId::new("tool_count", tool_count),
            &tool_count,
            |b, &tool_count| {
                let rt = tokio::runtime::Runtime::new().unwrap();
                b.iter(|| {
                    rt.block_on(async {
                        let mut agent = create_agent_with_tools(tool_count);
                        black_box(agent.process("hello").await.unwrap())
                    })
                })
            },
        );
    }

    group.finish();
}

fn bench_policy_gate(c: &mut Criterion) {
    let mut group = c.benchmark_group("policy_gate");
    group.sample_size(100);

    let policy = PolicyGate::default();
    let tool = claw_tools::FileTool::new();
    let args = serde_json::json!({"action": "read", "path": "src/main.rs"});
    let traversal_args = serde_json::json!({"action": "read", "path": "../../../etc/passwd"});

    group.bench_function("evaluate_file_allow", |b| {
        b.iter(|| black_box(policy.evaluate(&tool, &args)))
    });

    group.bench_function("evaluate_file_traversal_deny", |b| {
        b.iter(|| black_box(policy.evaluate(&tool, &traversal_args)))
    });

    group.finish();
}

fn bench_tool_registry(c: &mut Criterion) {
    let mut group = c.benchmark_group("tool_registry");
    group.sample_size(100);

    let registry = default_registry(ToolProfile::PcAgent);

    group.bench_function("lookup_existing", |b| {
        b.iter(|| black_box(registry.get("file")))
    });

    group.bench_function("lookup_missing", |b| {
        b.iter(|| black_box(registry.get("nonexistent_tool")))
    });

    group.bench_function("names", |b| b.iter(|| black_box(registry.names())));

    group.finish();
}

criterion_group!(
    agent_benches,
    bench_agent_process,
    bench_agent_process_with_compression,
    bench_agent_process_with_tools,
    bench_policy_gate,
    bench_tool_registry,
);
criterion_main!(agent_benches);
