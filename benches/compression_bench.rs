//! 压缩性能基准测试
//!
//! 测试 Compressor 的性能：
//! - 不同压缩策略
//! - 不同消息数量
//! - 不同消息长度

use criterion::{BenchmarkId, Criterion, black_box, criterion_group, criterion_main};

use claw_api::{Message, Role};
use claw_memory::compression::{CompressionConfig, CompressionStrategy, Compressor};

// ============================================================================
// 辅助函数
// ============================================================================

/// 创建指定数量的测试消息
fn create_messages(count: usize) -> Vec<Message> {
    let mut messages = Vec::with_capacity(count + 1);

    // 添加系统消息
    messages.push(Message {
        role: Role::System,
        content: "You are a helpful assistant.".to_string().into(),
        name: None,
        tool_call_id: None,
        tool_calls: None,
    });

    for i in 0..count {
        messages.push(Message {
            role: Role::User,
            content: format!(
                "User message number {} with some content to make it realistic. \
                 This message contains enough text to simulate a real conversation turn.",
                i
            )
            .into(),
            name: None,
            tool_call_id: None,
            tool_calls: None,
        });
        messages.push(Message {
            role: Role::Assistant,
            content: format!(
                "Assistant response number {} with detailed explanation. \
                 This response simulates a typical LLM output with reasonable length.",
                i
            )
            .into(),
            name: None,
            tool_call_id: None,
            tool_calls: None,
        });
    }

    messages
}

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

fn bench_compress_prune(c: &mut Criterion) {
    let mut group = c.benchmark_group("compress_prune");
    group.sample_size(100);

    let config = CompressionConfig {
        max_tokens: 500,
        target_tokens: 200,
        preserve_recent_turns: 2,
        strategy: CompressionStrategy::Prune,
    };
    let compressor = Compressor::new(config);

    for count in [10, 50, 100, 200] {
        group.bench_with_input(BenchmarkId::new("messages", count), &count, |b, &count| {
            let messages = create_messages(count);
            b.iter(|| black_box(compressor.compress(&messages)))
        });
    }

    group.finish();
}

fn bench_compress_compact(c: &mut Criterion) {
    let mut group = c.benchmark_group("compress_compact");
    group.sample_size(100);

    let config = CompressionConfig {
        max_tokens: 500,
        target_tokens: 200,
        preserve_recent_turns: 2,
        strategy: CompressionStrategy::Compact,
    };
    let compressor = Compressor::new(config);

    for count in [10, 50, 100, 200] {
        group.bench_with_input(BenchmarkId::new("messages", count), &count, |b, &count| {
            let messages = create_messages(count);
            b.iter(|| black_box(compressor.compress(&messages)))
        });
    }

    group.finish();
}

fn bench_compress_hybrid(c: &mut Criterion) {
    let mut group = c.benchmark_group("compress_hybrid");
    group.sample_size(100);

    let config = CompressionConfig {
        max_tokens: 500,
        target_tokens: 200,
        preserve_recent_turns: 2,
        strategy: CompressionStrategy::Hybrid,
    };
    let compressor = Compressor::new(config);

    for count in [10, 50, 100, 200] {
        group.bench_with_input(BenchmarkId::new("messages", count), &count, |b, &count| {
            let messages = create_messages(count);
            b.iter(|| black_box(compressor.compress(&messages)))
        });
    }

    group.finish();
}

fn bench_compress_with_tools(c: &mut Criterion) {
    let mut group = c.benchmark_group("compress_tools");
    group.sample_size(100);

    for strategy in [
        CompressionStrategy::Prune,
        CompressionStrategy::Compact,
        CompressionStrategy::Hybrid,
    ] {
        let strategy_name = format!("{:?}", strategy);
        let config = CompressionConfig {
            max_tokens: 1000,
            target_tokens: 500,
            preserve_recent_turns: 2,
            strategy: strategy.clone(),
        };
        let compressor = Compressor::new(config);

        group.bench_with_input(
            BenchmarkId::new("strategy", &strategy_name),
            &strategy,
            |b, _| {
                let messages = create_messages_with_tools(50);
                b.iter(|| black_box(compressor.compress(&messages)))
            },
        );
    }

    group.finish();
}

fn bench_compression_stats(c: &mut Criterion) {
    let mut group = c.benchmark_group("compression_stats");

    let config = CompressionConfig::default();
    let compressor = Compressor::new(config);

    let original = create_messages(100);
    let compressed = compressor.compress(&create_messages(100));

    group.bench_function("stats", |b| {
        b.iter(|| black_box(compressor.stats(&original, &compressed)))
    });

    group.finish();
}

fn bench_no_compression_needed(c: &mut Criterion) {
    let mut group = c.benchmark_group("no_compression");
    group.sample_size(100);

    // 高 max_tokens，不需要压缩
    let config = CompressionConfig {
        max_tokens: 100_000,
        target_tokens: 50_000,
        preserve_recent_turns: 2,
        strategy: CompressionStrategy::Hybrid,
    };
    let compressor = Compressor::new(config);

    for count in [10, 50, 100] {
        group.bench_with_input(BenchmarkId::new("messages", count), &count, |b, &count| {
            let messages = create_messages(count);
            b.iter(|| black_box(compressor.compress(&messages)))
        });
    }

    group.finish();
}

criterion_group!(
    compression_benches,
    bench_compress_prune,
    bench_compress_compact,
    bench_compress_hybrid,
    bench_compress_with_tools,
    bench_compression_stats,
    bench_no_compression_needed,
);
criterion_main!(compression_benches);
