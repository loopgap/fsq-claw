//! 端到端集成测试
//!
//! 模拟完整的 Claw 系统流程，验证各组件之间的协作。
//! 所有测试均使用 Mock 实现，不依赖外部 API。

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use claw_api::{
    ChatRequest, FunctionCall, Memory, MemoryEntry, MemoryMetadata, Provider, Response, Role,
    SearchResult, Tool, ToolCall,
    error::{ClawError, Result as ClawResult},
};
use claw_config::config::Config;
use claw_memory::compression::{CompressionConfig, CompressionStrategy};
use claw_runtime::agent::{Agent, AgentConfig};

// ============================================================================
// Mock 实现
// ============================================================================

/// Mock LLM Provider - 返回固定文本响应
struct MockProvider {
    response: String,
}

impl MockProvider {
    fn new(response: &str) -> Self {
        Self {
            response: response.to_string(),
        }
    }
}

#[async_trait]
impl Provider for MockProvider {
    fn name(&self) -> &'static str {
        "mock"
    }

    async fn is_available(&self) -> bool {
        true
    }

    async fn chat(&self, _request: &ChatRequest) -> ClawResult<Response> {
        Ok(Response {
            content: Some(self.response.clone()),
            tool_calls: None,
            finish_reason: Some("stop".to_string()),
            usage: None,
        })
    }

    async fn stream_chat(
        &self,
        _request: &ChatRequest,
    ) -> ClawResult<Box<dyn futures::Stream<Item = ClawResult<claw_api::StreamChunk>> + Send + Unpin>>
    {
        Err(ClawError::Provider("not supported".to_string()))
    }

    async fn warmup(&self) -> ClawResult<()> {
        Ok(())
    }

    async fn models(&self) -> ClawResult<Vec<String>> {
        Ok(vec!["mock-model".to_string()])
    }
}

/// Mock Provider - 始终返回工具调用
struct MockToolCallProvider {
    tool_name: String,
}

#[async_trait]
impl Provider for MockToolCallProvider {
    fn name(&self) -> &'static str {
        "mock_tool_call"
    }

    async fn is_available(&self) -> bool {
        true
    }

    async fn chat(&self, _request: &ChatRequest) -> ClawResult<Response> {
        Ok(Response {
            content: None,
            tool_calls: Some(vec![ToolCall {
                id: "call_1".to_string(),
                function: FunctionCall {
                    name: self.tool_name.clone(),
                    arguments: r#"{"input":"test"}"#.to_string(),
                },
            }]),
            finish_reason: Some("tool_calls".to_string()),
            usage: None,
        })
    }

    async fn stream_chat(
        &self,
        _request: &ChatRequest,
    ) -> ClawResult<Box<dyn futures::Stream<Item = ClawResult<claw_api::StreamChunk>> + Send + Unpin>>
    {
        Err(ClawError::Provider("not supported".to_string()))
    }

    async fn warmup(&self) -> ClawResult<()> {
        Ok(())
    }

    async fn models(&self) -> ClawResult<Vec<String>> {
        Ok(vec![])
    }
}

/// Mock Tool - 返回预设结果
struct MockTool {
    result: String,
}

#[async_trait]
impl Tool for MockTool {
    fn name(&self) -> &'static str {
        "mock_tool"
    }

    fn description(&self) -> &'static str {
        "A mock tool for E2E testing"
    }

    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "input": { "type": "string" }
            }
        })
    }

    async fn execute(&self, _arguments: serde_json::Value) -> ClawResult<String> {
        Ok(self.result.clone())
    }

    fn semantics(&self) -> claw_api::ToolSemantics {
        claw_api::ToolSemantics {
            read_only: true,
            idempotent: true,
            destructive: false,
            external_side_effect: false,
            safety_action: false,
        }
    }

    fn recovery_capabilities_for(
        &self,
        _: &serde_json::Value,
    ) -> claw_api::ToolRecoveryCapabilities {
        claw_api::ToolRecoveryCapabilities {
            local_work: claw_api::ToolLocalWorkLifetime::FutureOwnsWork,
            completion: claw_api::ToolCompletionEvidence::ExecutionFinished,
            ..Default::default()
        }
    }
}

/// Mock Memory - 基于 Vec 的内存存储
struct MockMemory {
    entries: Mutex<Vec<MemoryEntry>>,
}

impl MockMemory {
    fn new() -> Self {
        Self {
            entries: Mutex::new(Vec::new()),
        }
    }
}

#[async_trait]
impl Memory for MockMemory {
    async fn store(&self, content: String, metadata: MemoryMetadata) -> ClawResult<String> {
        let id = format!("mem_{}", self.entries.lock().unwrap().len());
        let entry = MemoryEntry {
            id: id.clone(),
            content,
            metadata,
            embedding: None,
        };
        self.entries.lock().unwrap().push(entry);
        Ok(id)
    }

    async fn search(&self, query: String, limit: usize) -> ClawResult<Vec<SearchResult>> {
        let entries = self.entries.lock().unwrap();
        let results: Vec<SearchResult> = entries
            .iter()
            .filter(|e| e.content.contains(&query))
            .take(limit)
            .map(|e| SearchResult {
                entry: e.clone(),
                score: 0.9,
            })
            .collect();
        Ok(results)
    }

    async fn get(&self, id: &str) -> ClawResult<Option<MemoryEntry>> {
        let entries = self.entries.lock().unwrap();
        Ok(entries.iter().find(|e| e.id == id).cloned())
    }

    async fn delete(&self, id: &str) -> ClawResult<()> {
        self.entries.lock().unwrap().retain(|e| e.id != id);
        Ok(())
    }

    async fn update(&self, id: &str, content: String, metadata: MemoryMetadata) -> ClawResult<()> {
        let mut entries = self.entries.lock().unwrap();
        if let Some(entry) = entries.iter_mut().find(|e| e.id == id) {
            entry.content = content;
            entry.metadata = metadata;
        }
        Ok(())
    }

    async fn count(&self) -> ClawResult<usize> {
        Ok(self.entries.lock().unwrap().len())
    }

    async fn clear(&self) -> ClawResult<()> {
        self.entries.lock().unwrap().clear();
        Ok(())
    }
}

// ============================================================================
// 辅助函数
// ============================================================================

fn make_metadata(source: &str) -> MemoryMetadata {
    MemoryMetadata {
        source: source.to_string(),
        timestamp: chrono::Utc::now(),
        tags: vec!["test".to_string()],
        importance: 0.5,
    }
}

fn temp_config_path(suffix: &str) -> PathBuf {
    let mut path = std::env::temp_dir();
    path.push(format!("claw_e2e_test_{}", suffix));
    path.set_extension("toml");
    path
}

// ============================================================================
// E2E 测试
// ============================================================================

/// E2E Chat Flow: 用户输入 → Agent → Provider → 响应
#[tokio::test]
async fn test_e2e_chat_flow() {
    // 1. 创建 Mock Provider，预设响应
    let provider = Arc::new(MockProvider::new("Hello! I'm Claw, your AI assistant."));

    // 2. 创建 Agent（无工具）
    let mut agent = Agent::new(provider, vec![], AgentConfig::default());

    // 3. 发送用户消息
    let response = agent.process("Hello, who are you?").await.unwrap();

    // 4. 验证响应内容
    assert_eq!(response, "Hello! I'm Claw, your AI assistant.");

    // 5. 验证对话历史：user + assistant
    assert_eq!(agent.messages().len(), 2);
    assert_eq!(agent.messages()[0].role, Role::User);
    assert_eq!(agent.messages()[0].content, "Hello, who are you?");
    assert_eq!(agent.messages()[1].role, Role::Assistant);
    assert_eq!(
        agent.messages()[1].content,
        "Hello! I'm Claw, your AI assistant."
    );

    // 6. 继续对话
    let response2 = agent.process("What can you do?").await.unwrap();
    assert_eq!(response2, "Hello! I'm Claw, your AI assistant.");
    // 验证历史增长：user + assistant + user + assistant
    assert_eq!(agent.messages().len(), 4);
}

/// E2E Config Flow: 默认 → 修改 → 保存 → 加载
#[test]
fn test_e2e_config_flow() {
    let path = temp_config_path("config_flow");
    let _ = std::fs::remove_file(&path);

    // 1. 获取默认配置
    let mut config = Config::default();
    assert_eq!(config.agent.name, "Claw");
    assert_eq!(config.agent.temperature, 0.7);

    // 2. 修改配置
    config.agent.name = "E2E-Agent".to_string();
    config.agent.model = "gpt-4-turbo".to_string();
    config.agent.temperature = 0.3;
    config.agent.max_tokens = 8192;
    config.memory.max_entries = 50000;

    // 3. 保存配置到文件
    config.save(&path).expect("保存配置失败");
    assert!(path.exists());

    // 4. 从文件加载配置
    let loaded = Config::load(&path).expect("加载配置失败");

    // 5. 验证加载的配置与修改后的一致
    assert_eq!(loaded.agent.name, "E2E-Agent");
    assert_eq!(loaded.agent.model, "gpt-4-turbo");
    assert!((loaded.agent.temperature - 0.3).abs() < f32::EPSILON);
    assert_eq!(loaded.agent.max_tokens, 8192);
    assert_eq!(loaded.memory.max_entries, 50000);

    // 6. 验证序列化 round-trip
    let toml_str = toml::to_string_pretty(&loaded).expect("序列化失败");
    assert!(toml_str.contains("[agent]"));
    assert!(toml_str.contains("E2E-Agent"));
    let reparsed: Config = toml::from_str(&toml_str).expect("反序列化失败");
    assert_eq!(reparsed.agent.name, "E2E-Agent");

    // 清理
    let _ = std::fs::remove_file(&path);
}

/// E2E Tool Chain: Agent → Tool → Result → Response
#[tokio::test]
async fn test_e2e_tool_chain() {
    // 1. 创建返回工具调用的 Provider
    let provider = Arc::new(MockToolCallProvider {
        tool_name: "mock_tool".to_string(),
    });

    // 2. 创建 Mock Tool
    let tool = Arc::new(MockTool {
        result: "42".to_string(),
    });

    // 3. 创建带工具的 Agent，设置 max_iterations=1 使工具调用后停止
    let config = AgentConfig {
        max_iterations: 1,
        ..AgentConfig::default()
    };
    let mut agent = Agent::new(provider, vec![tool], config);

    // 4. 发送请求触发工具调用
    let result = agent.process("Calculate something").await;

    // 5. 由于 max_iterations=1 且 Provider 始终返回 tool_calls，
    //    Agent 在执行一次工具后会达到最大迭代次数
    assert!(result.is_err());
    let err_msg = result.unwrap_err().to_string();
    assert!(err_msg.contains("Max iterations"));

    // 6. 验证对话历史中包含工具调用结果
    let messages = agent.messages();
    // 至少有: user msg + tool result
    assert!(messages.len() >= 2);

    // 验证存在 Tool 角色的消息
    let tool_messages: Vec<_> = messages.iter().filter(|m| m.role == Role::Tool).collect();
    assert!(!tool_messages.is_empty());
    assert_eq!(tool_messages[0].content, "42");
    assert_eq!(tool_messages[0].tool_call_id, Some("call_1".to_string()));
}

/// E2E Memory: 存储 → 搜索 → 获取
#[tokio::test]
async fn test_e2e_memory_flow() {
    let memory = MockMemory::new();

    // 1. 存储多条记忆
    let id1 = memory
        .store(
            "Rust is a systems programming language".to_string(),
            make_metadata("docs"),
        )
        .await
        .unwrap();

    let id2 = memory
        .store(
            "Python is great for data science".to_string(),
            make_metadata("docs"),
        )
        .await
        .unwrap();

    let id3 = memory
        .store(
            "Rust memory safety is achieved through ownership".to_string(),
            make_metadata("tutorial"),
        )
        .await
        .unwrap();

    // 2. 验证计数
    assert_eq!(memory.count().await.unwrap(), 3);

    // 3. 搜索包含 "Rust" 的记忆
    let results = memory.search("Rust".to_string(), 10).await.unwrap();
    assert_eq!(results.len(), 2);
    assert!(results.iter().all(|r| r.entry.content.contains("Rust")));

    // 4. 搜索包含 "Python" 的记忆
    let results = memory.search("Python".to_string(), 10).await.unwrap();
    assert_eq!(results.len(), 1);
    assert!(results[0].entry.content.contains("Python"));

    // 5. 根据 ID 获取单条记忆
    let entry = memory.get(&id1).await.unwrap().unwrap();
    assert_eq!(entry.content, "Rust is a systems programming language");
    assert_eq!(entry.metadata.source, "docs");

    let entry = memory.get(&id2).await.unwrap().unwrap();
    assert_eq!(entry.content, "Python is great for data science");

    // 6. 更新记忆
    memory
        .update(
            &id3,
            "Rust ownership prevents data races".to_string(),
            make_metadata("updated"),
        )
        .await
        .unwrap();

    let updated = memory.get(&id3).await.unwrap().unwrap();
    assert_eq!(updated.content, "Rust ownership prevents data races");
    assert_eq!(updated.metadata.source, "updated");

    // 7. 删除记忆
    memory.delete(&id2).await.unwrap();
    assert_eq!(memory.count().await.unwrap(), 2);
    assert!(memory.get(&id2).await.unwrap().is_none());

    // 8. 清空所有记忆
    memory.clear().await.unwrap();
    assert_eq!(memory.count().await.unwrap(), 0);
}

/// E2E Compression: 大量消息 → 压缩 → 继续对话
#[tokio::test]
async fn test_e2e_compression_flow() {
    // 1. 创建压缩器，设置低阈值以触发压缩
    let compression_config = CompressionConfig {
        max_tokens: 200,    // 低阈值：约 800 字符触发
        target_tokens: 100, // 压缩目标
        preserve_recent_turns: 2,
        strategy: CompressionStrategy::Hybrid,
    };

    // 2. 创建启用压缩的 Agent
    let provider = Arc::new(MockProvider::new("compressed response"));
    let config = AgentConfig::default();
    let mut agent = Agent::with_compressor(provider, vec![], config, compression_config);

    // 验证压缩器已启用
    assert!(agent.has_compressor());

    // 3. 发送大量对话以触发压缩
    // 每条消息约 20-30 字符，发送足够多的消息来超过 max_tokens=200 (约800字符)
    for i in 0..20 {
        let msg = format!(
            "This is user message number {} with some extra content to fill up the context window",
            i
        );
        agent.process(&msg).await.unwrap();
    }

    // 4. 验证对话仍在继续工作
    let response = agent
        .process("Final message after compression")
        .await
        .unwrap();
    assert_eq!(response, "compressed response");

    // 5. 验证消息数量被压缩（应该少于 20*2+2=42 条）
    let messages = agent.messages();
    // 由于压缩，消息数量应该被控制
    // 最终消息: 20 轮对话（每轮 user+assistant）+ 1 最终 user + 1 final assistant = 42 无压缩
    // 压缩后应该显著少于 42
    assert!(
        messages.len() < 42,
        "消息应被压缩，实际: {}",
        messages.len()
    );

    // 6. 验证最后的消息仍然是有意义的
    let last_msg = messages.last().unwrap();
    assert_eq!(last_msg.role, Role::Assistant);
    assert_eq!(last_msg.content, "compressed response");
}
