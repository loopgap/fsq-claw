//! 确定性工具输出剪枝性能基准测试
//!
//! 围绕现存的 `prune_old_tool_outputs` 硬预算投影做最小性能基线：
//! - 预算压力下旧工具输出被占位符替换
//! - 预算宽松时原样返回（不触发剪枝）

use criterion::{BenchmarkId, Criterion, black_box, criterion_group, criterion_main};

use claw_api::{Message, Role};
use claw_memory::compression::{CompressionConfig, prune_old_tool_outputs};

// ============================================================================
// 辅助函数
// ============================================================================

/// 创建包含工具调用的消息序列
fn create_messages_with_tools(count: usize) -> Vec<Message> {
    let mut messages = Vec::with_capacity(count * 3 + 1);

    messages.push(Message {
        role: Role::System,
        content: "You are a helpful assistant with tool access."
            .to_string()
            .into(),
        name: None,
        tool_call_id: None,
        tool_calls: None,
    });

    for i in 0..count {
        // 用户消息
        messages.push(Message {
            role: Role::User,
            content: format!("Please help me with task {}", i).into(),
            name: None,
            tool_call_id: None,
            tool_calls: None,
        });

        // 助手请求工具调用
        messages.push(Message {
            role: Role::Assistant,
            content: String::new().into(),
            name: None,
            tool_call_id: None,
            tool_calls: Some(vec![claw_api::ToolCall {
                id: format!("call_{}", i),
                function: claw_api::FunctionCall {
                    name: "bash".to_string(),
                    arguments: format!("{{\"command\":\"echo {}\"}}", i),
                },
            }]),
        });

        // 工具结果
        messages.push(Message {
            role: Role::Tool,
            content: format!(
                "Tool output for task {} - this is the result of executing the command",
                i
            )
            .into(),
            name: Some("bash".to_string()),
            tool_call_id: Some(format!("call_{}", i)),
            tool_calls: None,
        });
    }

    messages
}

// ============================================================================
// 基准测试
// ============================================================================

fn bench_prune_tool_outputs(c: &mut Criterion) {
    let mut group = c.benchmark_group("prune_tool_outputs");
    group.sample_size(100);

    // 紧预算：触发旧工具输出剪枝
    let config = CompressionConfig {
        max_tokens: 20,
        target_tokens: 10,
        preserve_recent_turns: 1,
    };

    for count in [10, 50, 100, 200] {
        group.bench_with_input(BenchmarkId::new("messages", count), &count, |b, &count| {
            let messages = create_messages_with_tools(count);
            b.iter(|| black_box(prune_old_tool_outputs(&messages, &config)))
        });
    }

    group.finish();
}

fn bench_prune_no_pressure(c: &mut Criterion) {
    let mut group = c.benchmark_group("prune_no_pressure");
    group.sample_size(100);

    // 宽松预算：估算未超 max_tokens，原样返回
    let config = CompressionConfig {
        max_tokens: 100_000,
        target_tokens: 50_000,
        preserve_recent_turns: 2,
    };

    for count in [10, 50, 100] {
        group.bench_with_input(BenchmarkId::new("messages", count), &count, |b, &count| {
            let messages = create_messages_with_tools(count);
            b.iter(|| black_box(prune_old_tool_outputs(&messages, &config)))
        });
    }

    group.finish();
}

criterion_group!(
    compression_benches,
    bench_prune_tool_outputs,
    bench_prune_no_pressure,
);
criterion_main!(compression_benches);
