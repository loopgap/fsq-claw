//! 记忆搜索延迟基准测试
//!
//! 测试 SemanticSearch 和 VectorIndex 的性能：
//! - 向量搜索延迟
//! - 混合语义搜索延迟
//! - 不同数据集大小的影响

use criterion::{BenchmarkId, Criterion, black_box, criterion_group, criterion_main};

use chrono::Utc;
use claw_api::{MemoryEntry, MemoryMetadata};
use claw_memory::semantic::SemanticSearch;
use claw_memory::vector::{VectorIndex, generate_embedding};

// ============================================================================
// 辅助函数
// ============================================================================

fn make_entry(id: &str, content: &str) -> MemoryEntry {
    MemoryEntry {
        id: id.to_string(),
        content: content.to_string(),
        metadata: MemoryMetadata {
            source: "bench".into(),
            timestamp: Utc::now(),
            tags: vec![],
            importance: 0.5,
        },
        embedding: None,
    }
}

fn deterministic_vector(seed: &str, dimensions: usize) -> Vec<f32> {
    let mut state = seed
        .bytes()
        .fold(0x811c_9dc5_u32, |acc, byte| acc ^ u32::from(byte));
    let mut vector = Vec::with_capacity(dimensions);
    for _ in 0..dimensions {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        vector.push((state as f32 / u32::MAX as f32) - 0.5);
    }
    vector
}

/// 生成指定数量的测试条目
fn populate_search(search: &mut SemanticSearch, count: usize) {
    let topics = [
        "Rust programming language systems",
        "Python data science machine learning",
        "JavaScript web development frontend",
        "Database optimization indexing",
        "Network security encryption",
        "Cloud computing scalability",
        "Algorithm complexity analysis",
        "Memory management garbage collection",
        "Concurrency parallel processing",
        "API design REST GraphQL",
    ];

    for i in 0..count {
        let topic = topics[i % topics.len()];
        let content = format!("{} - entry number {}", topic, i);
        search.add(make_entry(&i.to_string(), &content)).unwrap();
    }
}

/// 生成指定数量的向量到索引
fn populate_vector_index(index: &mut VectorIndex, count: usize, dimensions: usize) {
    for i in 0..count {
        let text = format!("vector embedding document number {}", i);
        let embedding = deterministic_vector(&text, dimensions);
        index.add(&i.to_string(), &embedding).unwrap();
    }
}

// ============================================================================
// 基准测试
// ============================================================================

fn bench_vector_search(c: &mut Criterion) {
    let mut group = c.benchmark_group("vector_search");
    group.sample_size(100);

    let dimensions = 128;

    for count in [100, 500, 1000, 5000] {
        group.bench_with_input(BenchmarkId::new("entries", count), &count, |b, &count| {
            let mut index = VectorIndex::new(dimensions);
            populate_vector_index(&mut index, count, dimensions);
            let query = deterministic_vector("search query test", dimensions);

            b.iter(|| black_box(index.search(&query, 10).unwrap()))
        });
    }

    group.finish();
}

fn bench_semantic_search(c: &mut Criterion) {
    let mut group = c.benchmark_group("semantic_search");
    group.sample_size(100);

    let dimensions = 128;

    for count in [100, 500, 1000, 5000] {
        group.bench_with_input(BenchmarkId::new("entries", count), &count, |b, &count| {
            let mut search = SemanticSearch::new(dimensions);
            populate_search(&mut search, count);

            b.iter(|| black_box(search.search("Rust programming", 10).unwrap()))
        });
    }

    group.finish();
}

fn bench_semantic_search_with_limit(c: &mut Criterion) {
    let mut group = c.benchmark_group("semantic_search_limit");
    group.sample_size(100);

    let dimensions = 128;
    let count = 1000;

    for limit in [1, 10, 50, 100] {
        group.bench_with_input(BenchmarkId::new("limit", limit), &limit, |b, &limit| {
            let mut search = SemanticSearch::new(dimensions);
            populate_search(&mut search, count);

            b.iter(|| black_box(search.search("Rust programming", limit).unwrap()))
        });
    }

    group.finish();
}

fn bench_generate_embedding(c: &mut Criterion) {
    let mut group = c.benchmark_group("generate_embedding");

    for dimensions in [64, 128, 256, 512] {
        group.bench_with_input(
            BenchmarkId::new("dimensions", dimensions),
            &dimensions,
            |b, &dimensions| {
                let text = "This is a sample text for embedding generation benchmark";
                b.iter(|| black_box(generate_embedding(text, dimensions)))
            },
        );
    }

    group.finish();
}

fn bench_cosine_similarity(c: &mut Criterion) {
    let mut group = c.benchmark_group("cosine_similarity");

    let dim = 128;
    let a = deterministic_vector("vector a", dim);
    let b_vec = deterministic_vector("vector b", dim);

    group.bench_function("dim_128", |bench| {
        bench.iter(|| {
            let dot: f32 = a.iter().zip(b_vec.iter()).map(|(x, y)| x * y).sum();
            let norm_a: f32 = a.iter().map(|x| x * x).sum::<f32>().sqrt();
            let norm_b: f32 = b_vec.iter().map(|x| x * x).sum::<f32>().sqrt();
            black_box(dot / (norm_a * norm_b))
        })
    });

    group.finish();
}

criterion_group!(
    memory_benches,
    bench_vector_search,
    bench_semantic_search,
    bench_semantic_search_with_limit,
    bench_generate_embedding,
    bench_cosine_similarity,
);
criterion_main!(memory_benches);
