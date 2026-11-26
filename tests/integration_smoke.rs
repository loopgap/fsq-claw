//! Integration smoke tests for Claw Kernel System
//!
//! Verifies critical integration points work together:
//! 1. Provider chain: Message/ToolCall serde round-trip preserves tool_calls
//! 2. Memory integration: SqliteMemory store/search cycle
//! 3. Tool metadata: ShellTool + FileTool + FetchTool schemas
//! 4. Config loading: TOML → Config round-trip

use claw_api::Tool;
use claw_api::{
    ChatRequest, FunctionCall, FunctionDefinition, Memory, Message, Role, ToolCall, ToolDefinition,
};
use claw_config::Config;
use claw_memory::SqliteMemory;
use claw_tools::{BashTool, FetchTool, FileTool};
use serde_json::json;
use std::path::PathBuf;
use std::sync::Arc;

// ============================================================================
// Test 1: Provider message conversion — serde round-trip preserves all fields
// ============================================================================

/// Verify that a complex conversation with System/User/Assistant/Tool roles
/// and tool_calls survives JSON serialization round-trip.
/// This is the foundation all providers rely on for message format conversion.
#[tokio::test]
async fn test_provider_message_roundtrip_preserves_tool_calls() {
    // Simulate a full agent conversation with tool calls
    let messages = vec![
        Message {
            role: Role::System,
            content: "You are a helpful assistant.".into(),
            name: None,
            tool_call_id: None,
            tool_calls: None,
        },
        Message {
            role: Role::User,
            content: "List files in /tmp".into(),
            name: None,
            tool_call_id: None,
            tool_calls: None,
        },
        Message {
            role: Role::Assistant,
            content: String::new().into(),
            name: None,
            tool_call_id: None,
            tool_calls: Some(vec![
                ToolCall {
                    id: "call_001".into(),
                    function: FunctionCall {
                        name: "bash".into(),
                        arguments: r#"{"command":"ls /tmp"}"#.into(),
                    },
                },
                ToolCall {
                    id: "call_002".into(),
                    function: FunctionCall {
                        name: "file".into(),
                        arguments: r#"{"action":"read","path":"/tmp/test.txt"}"#.into(),
                    },
                },
            ]),
        },
        Message {
            role: Role::Tool,
            content: "file1.txt\nfile2.txt".into(),
            name: Some("bash".into()),
            tool_call_id: Some("call_001".into()),
            tool_calls: None,
        },
        Message {
            role: Role::Tool,
            content: "Hello world".into(),
            name: Some("file".into()),
            tool_call_id: Some("call_002".into()),
            tool_calls: None,
        },
    ];

    // JSON round-trip (simulates what happens when messages are sent to provider APIs)
    let json = serde_json::to_string(&messages).expect("Failed to serialize messages");
    let restored: Vec<Message> =
        serde_json::from_str(&json).expect("Failed to deserialize messages");

    assert_eq!(restored.len(), 5, "Message count should be preserved");

    // Verify System role preserved
    assert_eq!(restored[0].role, Role::System);
    assert_eq!(
        restored[0].content.text_projection(),
        "You are a helpful assistant."
    );
    assert!(restored[0].tool_calls.is_none());

    // Verify User role preserved
    assert_eq!(restored[1].role, Role::User);
    assert_eq!(restored[1].content.text_projection(), "List files in /tmp");

    // Verify Assistant role with multiple tool_calls preserved
    assert_eq!(restored[2].role, Role::Assistant);
    let tool_calls = restored[2]
        .tool_calls
        .as_ref()
        .expect("tool_calls should be present");
    assert_eq!(tool_calls.len(), 2, "Both tool calls should be preserved");
    assert_eq!(tool_calls[0].id, "call_001");
    assert_eq!(tool_calls[0].function.name, "bash");
    assert_eq!(tool_calls[0].function.arguments, r#"{"command":"ls /tmp"}"#);
    assert_eq!(tool_calls[1].id, "call_002");
    assert_eq!(tool_calls[1].function.name, "file");
    assert_eq!(
        tool_calls[1].function.arguments,
        r#"{"action":"read","path":"/tmp/test.txt"}"#
    );

    // Verify Tool role with tool_call_id preserved
    assert_eq!(restored[3].role, Role::Tool);
    assert_eq!(restored[3].tool_call_id.as_deref(), Some("call_001"));
    assert_eq!(restored[3].name.as_deref(), Some("bash"));
    assert_eq!(
        restored[3].content.text_projection(),
        "file1.txt\nfile2.txt"
    );

    assert_eq!(restored[4].role, Role::Tool);
    assert_eq!(restored[4].tool_call_id.as_deref(), Some("call_002"));
    assert_eq!(restored[4].name.as_deref(), Some("file"));
}

/// Verify ChatRequest with tool definitions round-trips correctly,
/// simulating provider-specific request formatting.
#[tokio::test]
async fn test_chat_request_with_tools_roundtrip() {
    let request = ChatRequest {
        model: "claude-3-5-sonnet-20241022".into(),
        messages: vec![
            Message {
                role: Role::System,
                content: "You are a coding assistant.".into(),
                name: None,
                tool_call_id: None,
                tool_calls: None,
            },
            Message {
                role: Role::User,
                content: "Read main.rs".into(),
                name: None,
                tool_call_id: None,
                tool_calls: None,
            },
        ],
        temperature: Some(0.7),
        top_p: None,
        frequency_penalty: None,
        presence_penalty: None,
        stop_sequences: None,
        request_timeout_secs: None,
        max_retries: None,
        max_tokens: Some(4096),
        tools: Some(Arc::new(vec![
            ToolDefinition {
                tool_type: "function".into(),
                function: FunctionDefinition {
                    name: "bash".into(),
                    description: "Execute a bash command".into(),
                    parameters: json!({
                        "type": "object",
                        "properties": {
                            "command": {"type": "string"}
                        },
                        "required": ["command"]
                    }),
                },
            },
            ToolDefinition {
                tool_type: "function".into(),
                function: FunctionDefinition {
                    name: "file".into(),
                    description: "Read, write, or edit files".into(),
                    parameters: json!({
                        "type": "object",
                        "properties": {
                            "action": {"type": "string"},
                            "path": {"type": "string"}
                        },
                        "required": ["action", "path"]
                    }),
                },
            },
        ])),
        stream: Some(false),
        input_parts: None,
    };

    let json = serde_json::to_string(&request).expect("Failed to serialize ChatRequest");
    let restored: ChatRequest =
        serde_json::from_str(&json).expect("Failed to deserialize ChatRequest");

    assert_eq!(restored.model, "claude-3-5-sonnet-20241022");
    assert_eq!(restored.messages.len(), 2);
    assert_eq!(restored.temperature, Some(0.7));
    assert_eq!(restored.max_tokens, Some(4096));
    assert!(restored.stream == Some(false));

    let tools = restored.tools.as_ref().expect("tools should be present");
    assert_eq!(tools.len(), 2);
    assert_eq!(tools[0].function.name, "bash");
    assert_eq!(tools[1].function.name, "file");
    assert_eq!(tools[0].tool_type, "function");
}

// ============================================================================
// Test 2: Memory integration — SqliteMemory store/search cycle
// ============================================================================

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

// ============================================================================
// Test 3: Tool execution — metadata, schemas, and basic operations
// ============================================================================

/// Verify BashTool has correct metadata and valid parameter schema.
#[test]
fn test_bash_tool_metadata_and_schema() {
    let tool = BashTool::new();

    assert_eq!(tool.name(), "bash");
    assert_eq!(tool.description(), "Execute a bash command");
    assert_eq!(tool.category(), "system");
    assert!(
        tool.requires_confirmation(),
        "BashTool should require confirmation"
    );

    let params = tool.parameters();
    assert!(params.is_object(), "Parameters should be a JSON object");
    assert!(
        params["properties"]["command"].is_object(),
        "Should have 'command' property"
    );
    assert_eq!(
        params["required"],
        json!(["command"]),
        "command should be required"
    );
}

/// Verify FileTool has correct metadata and valid parameter schema.
#[test]
fn test_file_tool_metadata_and_schema() {
    let tool = FileTool::new();

    assert_eq!(tool.name(), "file");
    assert_eq!(tool.description(), "Read, write, or edit files");
    assert!(
        tool.requires_confirmation(),
        "FileTool should require confirmation"
    );

    let params = tool.parameters();
    assert!(params.is_object(), "Parameters should be a JSON object");

    // Verify all expected properties exist
    let props = &params["properties"];
    assert!(props["action"].is_object(), "Should have 'action' property");
    assert!(props["path"].is_object(), "Should have 'path' property");
    assert!(
        props["content"].is_object(),
        "Should have 'content' property"
    );
    assert!(
        props["old_string"].is_object(),
        "Should have 'old_string' property"
    );
    assert!(
        props["new_string"].is_object(),
        "Should have 'new_string' property"
    );

    // Verify required fields
    let required = params["required"]
        .as_array()
        .expect("required should be array");
    assert!(
        required.contains(&json!("action")),
        "action should be required"
    );
    assert!(required.contains(&json!("path")), "path should be required");
}

/// Verify FetchTool has correct metadata, valid schema, and SSRF protection.
#[test]
fn test_fetch_tool_metadata_and_schema() {
    let tool = FetchTool::new();

    assert_eq!(tool.name(), "fetch");
    assert_eq!(tool.description(), "Fetch content from a URL");
    assert_eq!(tool.category(), "network");
    assert!(
        tool.requires_confirmation(),
        "FetchTool should require confirmation"
    );

    let params = tool.parameters();
    assert!(params.is_object(), "Parameters should be a JSON object");

    let props = &params["properties"];
    assert!(props["url"].is_object(), "Should have 'url' property");
    assert!(props["method"].is_object(), "Should have 'method' property");

    let required = params["required"]
        .as_array()
        .expect("required should be array");
    assert!(required.contains(&json!("url")), "url should be required");
}

/// Verify FetchTool blocks requests to private/local addresses (SSRF protection).
/// No real HTTP requests are made — validation fails before any network call.
#[tokio::test]
async fn test_fetch_tool_ssrf_protection_blocks_private_ips() {
    let tool = FetchTool::new();

    // All these should be blocked by SSRF protection
    let blocked_urls = vec![
        "http://127.0.0.1",
        "http://localhost",
        "http://localhost:8080",
        "http://10.0.0.1",
        "http://172.16.0.1",
        "http://192.168.1.1",
        "http://169.254.169.254",
        "http://0.0.0.0",
        "http://[::1]",
        "http://[fe80::1]",
        "http://metadata.google.internal",
    ];

    for url in blocked_urls {
        let result = tool.execute(json!({"url": url})).await;
        assert!(result.is_err(), "SSRF should block request to: {url}");
        let err_msg = result.unwrap_err().to_string();
        assert!(
            err_msg.contains("URL validation failed"),
            "Error should mention URL validation for {url}, got: {err_msg}"
        );
    }
}

/// Verify FetchTool rejects invalid URLs and missing parameters.
#[tokio::test]
async fn test_fetch_tool_rejects_invalid_input() {
    let tool = FetchTool::new();

    // Missing url
    let result = tool.execute(json!({})).await;
    assert!(result.is_err(), "Should reject missing url");
    assert!(result.unwrap_err().to_string().contains("Missing url"));

    // Non-string url
    let result = tool.execute(json!({"url": 123})).await;
    assert!(result.is_err(), "Should reject non-string url");

    // Unsupported HTTP method
    let result = tool
        .execute(json!({"url": "http://example.com", "method": "PATCH"}))
        .await;
    assert!(result.is_err(), "Should reject unsupported HTTP method");
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("Unsupported HTTP method"),
        "Should mention unsupported method"
    );

    // Invalid URL scheme
    let result = tool.execute(json!({"url": "ftp://example.com"})).await;
    assert!(result.is_err(), "Should reject non-http scheme");
}

// ============================================================================
// Test 4: Config loading — TOML round-trip
// ============================================================================

/// Verify Config::default() can be serialized to TOML and deserialized back
/// with all fields preserved.
#[test]
fn test_config_toml_roundtrip() {
    let config = Config::default();

    // Serialize to TOML
    let toml_str = toml::to_string_pretty(&config).expect("Failed to serialize Config to TOML");
    assert!(!toml_str.is_empty(), "TOML output should not be empty");

    // Verify key sections exist
    assert!(
        toml_str.contains("[agent]"),
        "Should contain [agent] section"
    );
    assert!(
        toml_str.contains("[memory]"),
        "Should contain [memory] section"
    );
    assert!(
        toml_str.contains("[security]"),
        "Should contain [security] section"
    );
    assert!(
        toml_str.contains("[workspace]"),
        "Should contain [workspace] section"
    );

    // Deserialize back
    let restored: Config =
        toml::from_str(&toml_str).expect("Failed to deserialize Config from TOML");

    // Verify agent config
    assert_eq!(restored.agent.name, config.agent.name);
    assert_eq!(restored.agent.model, config.agent.model);
    assert_eq!(restored.agent.temperature, config.agent.temperature);
    assert_eq!(restored.agent.max_tokens, config.agent.max_tokens);

    // Verify memory config
    assert_eq!(restored.memory.backend, config.memory.backend);
    assert_eq!(restored.memory.path, config.memory.path);
    assert_eq!(restored.memory.max_entries, config.memory.max_entries);

    // Verify security config
    assert_eq!(
        restored.security.sandbox_enabled,
        config.security.sandbox_enabled
    );
    assert_eq!(
        restored.security.allowed_commands,
        config.security.allowed_commands
    );
    assert_eq!(
        restored.security.blocked_commands,
        config.security.blocked_commands
    );

    // Verify workspace config
    assert_eq!(restored.workspace.root, config.workspace.root);
    assert_eq!(restored.workspace.memory_dir, config.workspace.memory_dir);
    assert_eq!(restored.workspace.logs_dir, config.workspace.logs_dir);
    assert_eq!(restored.workspace.temp_dir, config.workspace.temp_dir);
    assert_eq!(
        restored.workspace.log_retention_days,
        config.workspace.log_retention_days
    );
    assert_eq!(
        restored.workspace.log_cleanup_interval_hours,
        config.workspace.log_cleanup_interval_hours
    );
    assert_eq!(
        restored.workspace.log_queue_capacity,
        config.workspace.log_queue_capacity
    );
}

/// Verify Config::save() and Config::load() round-trip through filesystem.
#[test]
fn test_config_save_and_load_roundtrip() {
    let mut path = std::env::temp_dir();
    path.push(format!(
        "claw_smoke_test_{}_{}.toml",
        std::process::id(),
        line!()
    ));

    // Clean up from any previous failed run
    let _ = std::fs::remove_file(&path);

    let config = Config::default();

    // Save
    config.save(&path).expect("Failed to save config");
    assert!(path.exists(), "Config file should exist after save");

    // Load
    let loaded = Config::load(&path).expect("Failed to load config");

    // Verify key fields survived filesystem round-trip
    assert_eq!(loaded.agent.name, config.agent.name);
    assert_eq!(loaded.agent.model, config.agent.model);
    assert_eq!(loaded.memory.backend, config.memory.backend);
    assert_eq!(loaded.memory.max_entries, config.memory.max_entries);
    assert_eq!(
        loaded.security.sandbox_enabled,
        config.security.sandbox_enabled
    );
    assert_eq!(loaded.workspace.root, config.workspace.root);

    // Verify loaded config can be serialized again (double round-trip)
    let toml_str = toml::to_string_pretty(&loaded).expect("Failed to re-serialize loaded config");
    let re_loaded: Config = toml::from_str(&toml_str).expect("Failed to re-deserialize config");
    assert_eq!(re_loaded.agent.name, config.agent.name);

    // Cleanup
    let _ = std::fs::remove_file(&path);
}

/// Verify Config::load() fails gracefully for invalid input.
#[test]
fn test_config_load_error_handling() {
    // Non-existent file
    let result = Config::load(&PathBuf::from("/nonexistent/path/config.toml"));
    assert!(result.is_err(), "Should fail for non-existent file");

    // Invalid TOML
    let mut path = std::env::temp_dir();
    path.push(format!(
        "claw_smoke_invalid_{}_{}.toml",
        std::process::id(),
        line!()
    ));
    let _ = std::fs::remove_file(&path);

    std::fs::write(&path, "this is not valid toml [[[[]]]]").expect("Failed to write test file");
    let result = Config::load(&path);
    assert!(result.is_err(), "Should fail for invalid TOML");

    // Cleanup
    let _ = std::fs::remove_file(&path);
}
