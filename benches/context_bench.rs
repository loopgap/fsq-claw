//! Context 2026 性能基准测试
//!
//! 验证 COW 快照、零拷贝读取、预计算 token 缓存的性能优势。

use claw_api::{Message, Role};
use claw_runtime::context::Context;
use criterion::{BenchmarkId, Criterion, black_box, criterion_group, criterion_main};

fn sample_msg(content: &str) -> Message {
    Message {
        role: Role::User,
        content: content.to_string().into(),
        name: None,
        tool_call_id: None,
        tool_calls: None,
    }
}

fn fill_context(n: usize) -> Context {
    let mut ctx = Context::new();
    for i in 0..n {
        ctx.add_message(sample_msg(&format!(
            "message {i} with some content for benchmarking"
        )));
    }
    ctx
}

fn bench_messages_clone(c: &mut Criterion) {
    let mut group = c.benchmark_group("context/messages");
    for size in [10, 50, 100] {
        let ctx = fill_context(size);

        group.bench_with_input(BenchmarkId::new("messages_vec", size), &ctx, |b, ctx| {
            // Old API: iter().cloned().collect() — O(n) heap allocation
            b.iter(|| {
                let msgs: Vec<Message> = black_box(ctx).messages();
                black_box(&msgs);
            });
        });

        group.bench_with_input(BenchmarkId::new("messages_arc", size), &ctx, |b, ctx| {
            // 2026 API: Arc<[Message]> — O(1) pointer bump
            b.iter(|| {
                let msgs = black_box(ctx).messages_arc();
                black_box(&msgs);
            });
        });

        group.bench_with_input(BenchmarkId::new("messages_iter", size), &ctx, |b, ctx| {
            // Zero-alloc iterator
            b.iter(|| {
                let count = black_box(ctx).messages_iter().count();
                black_box(count);
            });
        });
    }
    group.finish();
}

fn bench_snapshot_restore(c: &mut Criterion) {
    let mut group = c.benchmark_group("context/snapshot");
    for size in [10, 50, 100] {
        let ctx = fill_context(size);

        group.bench_with_input(BenchmarkId::new("snapshot_cow", size), &ctx, |b, ctx| {
            // 2026 COW: O(1) Arc::from
            b.iter(|| {
                let snap = black_box(ctx).snapshot();
                black_box(&snap);
            });
        });

        let snap = ctx.snapshot();
        group.bench_with_input(BenchmarkId::new("restore_cow", size), &snap, |b, snap| {
            b.iter(|| {
                let mut fresh = Context::new();
                fresh.restore(snap.clone());
                black_box(&fresh);
            });
        });
    }
    group.finish();
}

fn bench_token_estimation(c: &mut Criterion) {
    let mut group = c.benchmark_group("context/tokens");

    group.bench_function("estimate_cached_100", |b| {
        let ctx = fill_context(100);
        b.iter(|| {
            // 2026: O(1) — just read the cached field
            black_box(ctx.estimated_tokens());
        });
    });

    group.bench_function("exceeds_budget_100", |b| {
        let ctx = fill_context(100);
        b.iter(|| {
            black_box(ctx.exceeds_token_budget());
        });
    });

    group.bench_function("compress_to_fit_no_evict", |b| {
        let ctx = fill_context(10);
        let mut ctx = ctx;
        b.iter(|| {
            black_box(ctx.compress_to_fit());
        });
    });

    group.finish();
}

fn bench_add_message(c: &mut Criterion) {
    let mut group = c.benchmark_group("context/add_message");
    for size in [10, 50, 100] {
        group.bench_with_input(
            BenchmarkId::new("add_with_cache", size),
            &size,
            |b, &size| {
                b.iter(|| {
                    let mut ctx = Context::new();
                    for i in 0..size {
                        ctx.add_message(sample_msg(&format!("msg {i}")));
                    }
                    black_box(&ctx);
                });
            },
        );
    }
    group.finish();
}

fn bench_pin_message(c: &mut Criterion) {
    let mut group = c.benchmark_group("context/pin");

    group.bench_function("pin_5_into_100", |b| {
        b.iter(|| {
            let mut ctx = fill_context(100);
            for i in 0..5 {
                ctx.pin_message(sample_msg(&format!("pinned {i}")));
            }
            black_box(&ctx);
        });
    });

    group.finish();
}

criterion_group!(
    benches,
    bench_messages_clone,
    bench_snapshot_restore,
    bench_token_estimation,
    bench_add_message,
    bench_pin_message,
);
criterion_main!(benches);
