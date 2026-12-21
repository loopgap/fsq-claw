//! Integration smoke tests for Claw Kernel System
//!
//! 保留 SqliteMemory 公开 facade 的 FTS 存储/搜索周期锚点；纯消息/请求
//! 序列化往返、工具元数据与 schema、SSRF/参数校验、配置 TOML 往返与
//! 加载错误用例均已由对应 crate 的单元测试覆盖，不再在本套件重复。

use claw_api::Memory;
use claw_memory::SqliteMemory;

/// Verify SqliteMemory can store and retrieve memories via FTS search.
#[tokio::test]
async fn test_memory_store_search_cycle() {
    let temporary_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(".tmp");
    std::fs::create_dir_all(&temporary_root).expect("Create temporary test root");
    let root = tempfile::tempdir_in(temporary_root).expect("Create isolated memory fixture");
    let memory = SqliteMemory::open(&root.path().join("memory.sqlite3"), 1)
        .await
        .expect("Failed to create SqliteMemory");

    // Store multiple memories
    let meta1 = claw_api::MemoryMetadata {
        source: "test".into(),
        timestamp: chrono::Utc::now(),
        tags: vec!["programming".into(), "rust".into()],
        importance: 0.9,
    };
    let id1 = memory
        .store("Rust is a systems programming language".into(), meta1)
        .await
        .expect("Failed to store memory 1");

    let meta2 = claw_api::MemoryMetadata {
        source: "test".into(),
        timestamp: chrono::Utc::now(),
        tags: vec!["cooking".into()],
        importance: 0.5,
    };
    let id2 = memory
        .store("Pasta is an Italian dish".into(), meta2)
        .await
        .expect("Failed to store memory 2");

    let meta3 = claw_api::MemoryMetadata {
        source: "test".into(),
        timestamp: chrono::Utc::now(),
        tags: vec!["programming".into(), "python".into()],
        importance: 0.7,
    };
    let id3 = memory
        .store("Python is a high-level programming language".into(), meta3)
        .await
        .expect("Failed to store memory 3");

    // Verify count
    let count = memory.count().await.expect("Failed to count memories");
    assert_eq!(count, 3, "Should have 3 stored memories");

    // Verify search finds relevant results
    let results = memory
        .search("programming language".into(), 10)
        .await
        .expect("Failed to search memories");
    assert_eq!(results.len(), 2);
    assert!(results.iter().any(|result| result.entry.id == id1));
    assert!(results.iter().any(|result| result.entry.id == id3));

    // Verify search finds specific content
    let results = memory
        .search("Rust systems".into(), 5)
        .await
        .expect("Failed to search for Rust");
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].entry.id, id1);

    // Verify get by ID
    let entry = memory.get(&id1).await.expect("Failed to get memory by id");
    assert!(entry.is_some(), "Memory entry should exist");
    let entry = entry.unwrap();
    assert_eq!(entry.content, "Rust is a systems programming language");
    assert_eq!(entry.metadata.source, "test");
    assert_eq!(entry.metadata.importance, 0.9);
    assert_eq!(entry.metadata.tags.len(), 2);

    memory
        .update(
            &id3,
            "Python ownership prevents data races".into(),
            claw_api::MemoryMetadata {
                source: "updated".into(),
                timestamp: chrono::Utc::now(),
                tags: vec!["concurrency".into()],
                importance: 0.8,
            },
        )
        .await
        .expect("Update stored memory");
    let updated = memory.get(&id3).await.unwrap().unwrap();
    assert_eq!(updated.content, "Python ownership prevents data races");
    assert_eq!(updated.metadata.source, "updated");
    let results = memory.search("ownership".into(), 10).await.unwrap();
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].entry.id, id3);
    assert!(
        memory
            .search("\"high-level\"".into(), 10)
            .await
            .unwrap()
            .is_empty()
    );

    // Verify delete
    memory.delete(&id2).await.expect("Failed to delete memory");
    let count = memory.count().await.expect("Failed to count after delete");
    assert_eq!(count, 2, "Should have 2 memories after delete");

    let deleted = memory
        .get(&id2)
        .await
        .expect("Failed to get deleted memory");
    assert!(deleted.is_none(), "Deleted memory should not be found");

    // Verify clear
    memory.clear().await.expect("Failed to clear memories");
    let count = memory.count().await.expect("Failed to count after clear");
    assert_eq!(count, 0, "Should have 0 memories after clear");
    assert!(
        memory
            .search("ownership".into(), 10)
            .await
            .unwrap()
            .is_empty()
    );

    memory.close().await;
    drop(memory);
    root.close().expect("Remove closed memory fixture");
}
