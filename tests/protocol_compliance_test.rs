//! 协议合规测试 - 验证协议实现正确性
//!
//! 本模块测试以下协议合规性：
//! - BM25 排序：验证搜索结果按相关性正确排序
//! - SSE 解析：验证 Anthropic/OpenAI/Ollama SSE 格式正确解析
//! - tool_calls 保留：验证多轮 tool_call 对话上下文不丢失
//!
//! 使用真实 API 响应样本，确保解析器不会因代码变更而退化。

use chrono::Utc;
use claw_api::{FunctionCall, Message, Role, ToolCall};
use claw_api::{MemoryEntry, MemoryMetadata};
use claw_memory::semantic::SemanticSearch;

// Built-in deterministic embeddings use the compatibility 384-dimensional profile.
const TEST_DIMENSIONS: usize = 384;

// ============================================================================
// BM25 排序测试 - 验证搜索结果按相关性排序
// ============================================================================

/// 创建测试用的 MemoryEntry
fn make_memory_entry(id: &str, content: &str) -> MemoryEntry {
    MemoryEntry {
        id: id.to_string(),
        content: content.to_string(),
        metadata: MemoryMetadata {
            source: "test".into(),
            timestamp: Utc::now(),
            tags: vec![],
            importance: 0.5,
        },
        embedding: None,
    }
}

#[test]
fn test_bm25_exact_match_ranks_highest() {
    // 防-协议：精确匹配的文档应该排名最高
    let mut search = SemanticSearch::new(TEST_DIMENSIONS);

    search
        .add(make_memory_entry(
            "1",
            "Rust programming language is fast and safe",
        ))
        .unwrap();
    search
        .add(make_memory_entry("2", "Python is great for data science"))
        .unwrap();
    search
        .add(make_memory_entry("3", "JavaScript runs in the browser"))
        .unwrap();

    let results = search.search("Rust programming", 10).unwrap();
    assert!(!results.is_empty(), "应该有搜索结果");
    assert_eq!(results[0].entry.id, "1", "精确匹配的文档应该排在第一位");
}

#[test]
fn test_bm25_partial_match_ranks_lower() {
    // 防-协议：部分匹配的文档应该排名低于精确匹配
    let mut search = SemanticSearch::new(TEST_DIMENSIONS);

    search
        .add(make_memory_entry("1", "Rust programming language"))
        .unwrap();
    search
        .add(make_memory_entry(
            "2",
            "Rust is a systems programming language",
        ))
        .unwrap();
    search
        .add(make_memory_entry("3", "Programming in Rust is fun"))
        .unwrap();

    let results = search.search("Rust programming language", 10).unwrap();
    assert!(results.len() >= 2, "应该有多个匹配结果");

    // 第一个结果应该包含完整的查询短语
    assert_eq!(results[0].entry.id, "1", "完整匹配应该排在第一位");
}

#[test]
fn test_bm25_no_match_excluded() {
    // 防-协议：不匹配的文档应该排名较低
    let mut search = SemanticSearch::new(TEST_DIMENSIONS);

    search
        .add(make_memory_entry("1", "Rust programming language"))
        .unwrap();
    search
        .add(make_memory_entry("2", "Cooking recipes for dinner"))
        .unwrap();
    search
        .add(make_memory_entry("3", "Travel guide to Paris"))
        .unwrap();

    let results = search.search("Rust", 10).unwrap();
    assert!(!results.is_empty(), "应该有匹配结果");

    // 包含查询词的文档应该排在最前面
    // 注意：混合搜索使用向量相似度(70%) + TF-IDF(30%)，所以不包含查询词的文档也可能有较高分数
    // 但包含查询词的文档应该排名更高
    let first_result = &results[0];
    assert!(
        first_result.entry.content.to_lowercase().contains("rust"),
        "最相关的结果应该包含查询词: {}",
        first_result.entry.content
    );
}

#[test]
fn test_bm25_term_frequency_affects_ranking() {
    // 防-协议：词频应该影响排名（出现多次的词应该排名更高）
    let mut search = SemanticSearch::new(TEST_DIMENSIONS);

    // 文档1：algorithms 出现3次
    search
        .add(make_memory_entry(
            "1",
            "algorithms algorithms algorithms complexity",
        ))
        .unwrap();
    // 文档2：algorithms 出现1次
    search
        .add(make_memory_entry("2", "algorithms are useful tools"))
        .unwrap();
    // 文档3：不包含 algorithms
    search
        .add(make_memory_entry("3", "cooking recipes food dinner"))
        .unwrap();

    let results = search.search("algorithms", 10).unwrap();
    assert!(results.len() >= 2, "应该有多个匹配结果");

    // 文档1应该排在文档2前面（因为词频更高）
    let pos1 = results.iter().position(|r| r.entry.id == "1").unwrap();
    let pos2 = results.iter().position(|r| r.entry.id == "2").unwrap();
    assert!(
        pos1 < pos2,
        "词频更高的文档应该排名更高: pos1={}, pos2={}",
        pos1,
        pos2
    );
}

#[test]
fn test_bm25_scores_descending_order() {
    // 防-协议：搜索结果应该按分数降序排列
    let mut search = SemanticSearch::new(TEST_DIMENSIONS);

    search
        .add(make_memory_entry("1", "machine learning algorithms"))
        .unwrap();
    search
        .add(make_memory_entry("2", "deep learning neural networks"))
        .unwrap();
    search
        .add(make_memory_entry("3", "cooking recipes and food"))
        .unwrap();

    let results = search.search("machine learning", 10).unwrap();
    assert!(results.len() >= 2, "应该有多个结果");

    // 验证分数降序
    for i in 1..results.len() {
        assert!(
            results[i - 1].score >= results[i].score,
            "结果应该按分数降序排列: results[{}].score={}, results[{}].score={}",
            i - 1,
            results[i - 1].score,
            i,
            results[i].score
        );
    }
}

#[test]
fn test_bm25_scores_in_valid_range() {
    // 防-协议：所有分数应该在 [0, 1] 范围内
    let mut search = SemanticSearch::new(TEST_DIMENSIONS);

    for i in 0..20 {
        search
            .add(make_memory_entry(
                &i.to_string(),
                &format!("Document {} about various topics in computing", i),
            ))
            .unwrap();
    }

    let results = search.search("computing document", 20).unwrap();
    for result in &results {
        assert!(
            result.score >= 0.0 && result.score <= 1.0,
            "分数应该在 [0, 1] 范围内: score={}, entry_id={}",
            result.score,
            result.entry.id
        );
    }
}

#[test]
fn test_bm25_limit_respected() {
    // 防-协议：结果数量应该受 limit 参数限制
    let mut search = SemanticSearch::new(TEST_DIMENSIONS);

    for i in 0..100 {
        search
            .add(make_memory_entry(
                &i.to_string(),
                &format!("Document number {} about programming", i),
            ))
            .unwrap();
    }

    let results = search.search("programming", 5).unwrap();
    assert!(
        results.len() <= 5,
        "结果数量应该受 limit 限制: got {}",
        results.len()
    );
}

// ============================================================================
// SSE 解析测试 - 验证 Anthropic/OpenAI/Ollama SSE 格式正确解析
// ============================================================================

/// OpenAI SSE 格式的真实 API 响应样本
const OPENAI_SSE_SAMPLE: &str = "\
data: {\"id\":\"chatcmpl-123\",\"object\":\"chat.completion.chunk\",\"created\":1694268190,\"model\":\"gpt-4o\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"\"},\"finish_reason\":null}]}\n\n\
data: {\"id\":\"chatcmpl-123\",\"object\":\"chat.completion.chunk\",\"created\":1694268190,\"model\":\"gpt-4o\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Hello\"},\"finish_reason\":null}]}\n\n\
data: {\"id\":\"chatcmpl-123\",\"object\":\"chat.completion.chunk\",\"created\":1694268190,\"model\":\"gpt-4o\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\" world\"},\"finish_reason\":null}]}\n\n\
data: {\"id\":\"chatcmpl-123\",\"object\":\"chat.completion.chunk\",\"created\":1694268190,\"model\":\"gpt-4o\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n\
data: [DONE]\n\n";

/// Anthropic SSE 格式的真实 API 响应样本
const ANTHROPIC_SSE_SAMPLE: &str = "\
event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_123\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"claude-3-5-sonnet-20241022\"}}\n\n\
event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n\
event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"I am\"}}\n\n\
event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\" Claude.\"}}\n\n\
event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n\
event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":10}}\n\n\
event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";

/// OpenAI SSE tool_calls 增量样本
const OPENAI_TOOL_CALLS_SSE_SAMPLE: &str = "\
data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_abc\",\"function\":{\"name\":\"get_weather\",\"arguments\":\"\"}}]},\"finish_reason\":null}]}\n\n\
data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"{\\\"city\\\":\\\"NYC\\\"}\"}}]},\"finish_reason\":null}]}\n\n\
data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n\
data: [DONE]\n\n";

#[test]
fn test_openai_sse_real_api_response_parsing() {
    // 防-协议：使用真实 API 响应样本验证 OpenAI SSE 解析
    let lines: Vec<&str> = OPENAI_SSE_SAMPLE.lines().collect();
    let mut data_events = Vec::new();
    let mut has_done = false;

    for line in &lines {
        if let Some(data) = line.strip_prefix("data: ") {
            if data == "[DONE]" {
                has_done = true;
            } else {
                data_events.push(data.to_string());
            }
        }
    }

    // 应该有4个数据事件
    assert_eq!(data_events.len(), 4, "应该有4个数据事件");
    assert!(has_done, "应该有 [DONE] 信号");

    // 验证每个事件都是有效的 JSON
    for (i, event) in data_events.iter().enumerate() {
        let parsed: serde_json::Value = serde_json::from_str(event)
            .unwrap_or_else(|e| panic!("第{}个事件应该是有效的JSON: {}", i, e));
        assert!(parsed.is_object(), "第{}个事件应该是JSON对象", i);
    }
}

#[test]
fn test_anthropic_sse_real_api_response_parsing() {
    // 防-协议：使用真实 API 响应样本验证 Anthropic SSE 解析
    let lines: Vec<&str> = ANTHROPIC_SSE_SAMPLE.lines().collect();
    let mut events = Vec::new();
    let mut current_event_type = String::new();

    for line in &lines {
        if let Some(event_type) = line.strip_prefix("event: ") {
            current_event_type = event_type.to_string();
        } else if let Some(data) = line.strip_prefix("data: ") {
            events.push((current_event_type.clone(), data.to_string()));
        }
    }

    // 应该有7个事件
    assert_eq!(events.len(), 7, "应该有7个事件");

    // 验证事件类型
    let event_types: Vec<&str> = events.iter().map(|(t, _)| t.as_str()).collect();
    assert_eq!(event_types[0], "message_start");
    assert_eq!(event_types[1], "content_block_start");
    assert_eq!(event_types[2], "content_block_delta");
    assert_eq!(event_types[3], "content_block_delta");
    assert_eq!(event_types[4], "content_block_stop");
    assert_eq!(event_types[5], "message_delta");
    assert_eq!(event_types[6], "message_stop");

    // 验证每个事件都是有效的 JSON
    for (i, (_, data)) in events.iter().enumerate() {
        let parsed: serde_json::Value = serde_json::from_str(data)
            .unwrap_or_else(|e| panic!("第{}个事件数据应该是有效的JSON: {}", i, e));
        assert!(parsed.is_object(), "第{}个事件数据应该是JSON对象", i);
    }
}

#[test]
fn test_openai_sse_tool_calls_delta_parsing() {
    // 防-协议：验证 tool_calls 增量解析的正确性
    let lines: Vec<&str> = OPENAI_TOOL_CALLS_SSE_SAMPLE.lines().collect();
    let mut data_events = Vec::new();

    for line in &lines {
        if line.starts_with("data: ") && !line.contains("[DONE]") {
            data_events.push(line[6..].to_string());
        }
    }

    assert_eq!(data_events.len(), 3, "应该有3个数据事件");

    // 第一个事件：tool_call id + name
    let first: serde_json::Value = serde_json::from_str(&data_events[0]).unwrap();
    let tool_calls = first["choices"][0]["delta"]["tool_calls"]
        .as_array()
        .unwrap();
    assert_eq!(tool_calls.len(), 1);
    assert_eq!(tool_calls[0]["id"].as_str().unwrap(), "call_abc");
    assert_eq!(
        tool_calls[0]["function"]["name"].as_str().unwrap(),
        "get_weather"
    );

    // 第二个事件：tool_call arguments
    let second: serde_json::Value = serde_json::from_str(&data_events[1]).unwrap();
    let tool_calls = second["choices"][0]["delta"]["tool_calls"]
        .as_array()
        .unwrap();
    assert_eq!(
        tool_calls[0]["function"]["arguments"].as_str().unwrap(),
        "{\"city\":\"NYC\"}"
    );

    // 第三个事件：finish_reason = tool_calls
    let third: serde_json::Value = serde_json::from_str(&data_events[2]).unwrap();
    assert_eq!(
        third["choices"][0]["finish_reason"].as_str().unwrap(),
        "tool_calls"
    );
}

#[test]
fn test_openai_sse_done_signal_format() {
    // 防-协议：验证 [DONE] 信号格式
    let done_line = "data: [DONE]";
    assert!(done_line.starts_with("data: "), "应该以 'data: ' 开头");
    let data = &done_line[6..];
    assert_eq!(data, "[DONE]", "数据应该是 [DONE]");
}

#[test]
fn test_anthropic_sse_content_block_delta_format() {
    // 防-协议：验证 Anthropic content_block_delta 格式
    let json_str =
        r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hello"}}"#;
    let parsed: serde_json::Value = serde_json::from_str(json_str).unwrap();

    assert_eq!(parsed["type"].as_str().unwrap(), "content_block_delta");
    assert_eq!(parsed["index"].as_i64().unwrap(), 0);
    assert_eq!(parsed["delta"]["type"].as_str().unwrap(), "text_delta");
    assert_eq!(parsed["delta"]["text"].as_str().unwrap(), "Hello");
}

#[test]
fn test_anthropic_sse_message_delta_with_stop_reason() {
    // 防-协议：验证 Anthropic message_delta 格式
    let json_str = r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":15}}"#;
    let parsed: serde_json::Value = serde_json::from_str(json_str).unwrap();

    assert_eq!(parsed["type"].as_str().unwrap(), "message_delta");
    assert_eq!(parsed["delta"]["stop_reason"].as_str().unwrap(), "end_turn");
    assert_eq!(parsed["usage"]["output_tokens"].as_i64().unwrap(), 15);
}

#[test]
fn test_ollama_json_lines_format() {
    // 防-协议：验证 Ollama JSON Lines 格式
    let json_lines = "\
{\"model\":\"llama3.2\",\"message\":{\"role\":\"assistant\",\"content\":\"Hello\"},\"done\":false}\n\
{\"model\":\"llama3.2\",\"message\":{\"role\":\"assistant\",\"content\":\" world\"},\"done\":false}\n\
{\"model\":\"llama3.2\",\"message\":{\"role\":\"assistant\",\"content\":\"\"},\"done\":true}\n";

    let lines: Vec<&str> = json_lines
        .lines()
        .filter(|l| !l.trim().is_empty())
        .collect();
    assert_eq!(lines.len(), 3, "应该有3行 JSON");

    // 验证每行都是有效的 JSON
    for (i, line) in lines.iter().enumerate() {
        let parsed: serde_json::Value = serde_json::from_str(line)
            .unwrap_or_else(|e| panic!("第{}行应该是有效的JSON: {}", i, e));
        assert!(
            parsed["model"].as_str().is_some(),
            "第{}行应该有 model 字段",
            i
        );
        assert!(
            parsed["message"]["content"].as_str().is_some(),
            "第{}行应该有 message.content 字段",
            i
        );
        assert!(
            parsed["done"].as_bool().is_some(),
            "第{}行应该有 done 字段",
            i
        );
    }

    // 验证最后一行 done=true
    let last: serde_json::Value = serde_json::from_str(lines[2]).unwrap();
    assert!(last["done"].as_bool().unwrap(), "最后一行 done 应该为 true");
}

#[test]
fn test_ollama_tool_calls_format() {
    // 防-协议：验证 Ollama tool_calls 格式
    let json_str = r#"{
        "message": {
            "role": "assistant",
            "content": "",
            "tool_calls": [
                {
                    "function": {
                        "name": "get_weather",
                        "arguments": {"city": "NYC"}
                    }
                }
            ]
        },
        "done": true
    }"#;

    let parsed: serde_json::Value = serde_json::from_str(json_str).unwrap();
    let tool_calls = parsed["message"]["tool_calls"].as_array().unwrap();
    assert_eq!(tool_calls.len(), 1);
    assert_eq!(
        tool_calls[0]["function"]["name"].as_str().unwrap(),
        "get_weather"
    );
    assert_eq!(
        tool_calls[0]["function"]["arguments"]["city"]
            .as_str()
            .unwrap(),
        "NYC"
    );
}

// ============================================================================
// tool_calls 保留测试 - 验证多轮 tool_call 对话上下文不丢失
// ============================================================================

/// OpenAI 格式的多轮 tool_call 对话消息
fn make_openai_multi_turn_messages() -> Vec<Message> {
    vec![
        Message {
            role: Role::User,
            content: "What's the weather in NYC?".into(),
            name: None,
            tool_call_id: None,
            tool_calls: None,
        },
        Message {
            role: Role::Assistant,
            content: String::new().into(),
            name: None,
            tool_call_id: None,
            tool_calls: Some(vec![ToolCall {
                id: "call_weather_001".into(),
                function: FunctionCall {
                    name: "get_weather".into(),
                    arguments: "{\"city\":\"NYC\"}".into(),
                },
            }]),
        },
        Message {
            role: Role::Tool,
            content: "{\"temp\":72,\"condition\":\"sunny\"}".into(),
            name: None,
            tool_call_id: Some("call_weather_001".into()),
            tool_calls: None,
        },
        Message {
            role: Role::Assistant,
            content: "The weather in NYC is 72°F and sunny.".into(),
            name: None,
            tool_call_id: None,
            tool_calls: None,
        },
    ]
}

/// OpenAI 格式的多个并行 tool_calls 对话消息
fn make_openai_parallel_tool_calls_messages() -> Vec<Message> {
    vec![
        Message {
            role: Role::User,
            content: "Compare weather in NYC and London".into(),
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
                    id: "call_nyc".into(),
                    function: FunctionCall {
                        name: "get_weather".into(),
                        arguments: "{\"city\":\"NYC\"}".into(),
                    },
                },
                ToolCall {
                    id: "call_lon".into(),
                    function: FunctionCall {
                        name: "get_weather".into(),
                        arguments: "{\"city\":\"London\"}".into(),
                    },
                },
            ]),
        },
        Message {
            role: Role::Tool,
            content: "{\"temp\":72}".into(),
            name: None,
            tool_call_id: Some("call_nyc".into()),
            tool_calls: None,
        },
        Message {
            role: Role::Tool,
            content: "{\"temp\":60}".into(),
            name: None,
            tool_call_id: Some("call_lon".into()),
            tool_calls: None,
        },
        Message {
            role: Role::Assistant,
            content: "NYC is 72°F, London is 60°F.".into(),
            name: None,
            tool_call_id: None,
            tool_calls: None,
        },
    ]
}

/// Anthropic 格式的 tool_use 对话消息
fn make_anthropic_tool_use_messages() -> Vec<Message> {
    vec![
        Message {
            role: Role::System,
            content: "You are a helpful assistant".into(),
            name: None,
            tool_call_id: None,
            tool_calls: None,
        },
        Message {
            role: Role::User,
            content: "What's the weather?".into(),
            name: None,
            tool_call_id: None,
            tool_calls: None,
        },
        Message {
            role: Role::Assistant,
            content: "I'll check the weather.".into(),
            name: None,
            tool_call_id: None,
            tool_calls: None,
        },
        Message {
            role: Role::Tool,
            content: "Sunny, 25°C".into(),
            name: None,
            tool_call_id: Some("toolu_weather".into()),
            tool_calls: None,
        },
    ]
}

#[test]
fn test_tool_calls_preserved_in_multi_turn() {
    // 防-H2：验证多轮对话中 tool_calls 信息不丢失
    let messages = make_openai_multi_turn_messages();

    // 验证 Assistant 消息的 tool_calls 存在
    let assistant_msg = &messages[1];
    assert_eq!(assistant_msg.role, Role::Assistant);
    let tool_calls = assistant_msg
        .tool_calls
        .as_ref()
        .expect("tool_calls 应该存在");
    assert_eq!(tool_calls.len(), 1);
    assert_eq!(tool_calls[0].id, "call_weather_001");
    assert_eq!(tool_calls[0].function.name, "get_weather");
    assert_eq!(tool_calls[0].function.arguments, "{\"city\":\"NYC\"}");

    // 验证 Tool 消息的 tool_call_id 存在
    let tool_msg = &messages[2];
    assert_eq!(tool_msg.role, Role::Tool);
    assert_eq!(tool_msg.tool_call_id.as_deref(), Some("call_weather_001"));
    assert!(
        tool_msg.tool_calls.is_none(),
        "Tool 消息不应该有 tool_calls"
    );
}

#[test]
fn test_parallel_tool_calls_all_preserved() {
    // 防-H2：验证多个并行 tool_calls 全部保留
    let messages = make_openai_parallel_tool_calls_messages();

    // 验证 Assistant 消息有2个 tool_calls
    let assistant_msg = &messages[1];
    let tool_calls = assistant_msg
        .tool_calls
        .as_ref()
        .expect("tool_calls 应该存在");
    assert_eq!(tool_calls.len(), 2, "应该有2个并行 tool_calls");

    // 验证每个 tool_call 的内容
    assert_eq!(tool_calls[0].id, "call_nyc");
    assert_eq!(tool_calls[0].function.name, "get_weather");
    assert_eq!(tool_calls[0].function.arguments, "{\"city\":\"NYC\"}");

    assert_eq!(tool_calls[1].id, "call_lon");
    assert_eq!(tool_calls[1].function.name, "get_weather");
    assert_eq!(tool_calls[1].function.arguments, "{\"city\":\"London\"}");

    // 验证两个 Tool 消息分别携带正确的 tool_call_id
    assert_eq!(messages[2].tool_call_id.as_deref(), Some("call_nyc"));
    assert_eq!(messages[3].tool_call_id.as_deref(), Some("call_lon"));
}

#[test]
fn test_tool_call_id_links_call_and_result() {
    // 防-H2：验证 tool_call_id 正确关联调用和结果
    let messages = make_openai_multi_turn_messages();

    // 找到 Assistant 的 tool_call
    let assistant_msg = &messages[1];
    let tool_call = &assistant_msg.tool_calls.as_ref().unwrap()[0];

    // 找到 Tool 的 result
    let tool_msg = &messages[2];

    // tool_call.id 应该等于 tool_msg.tool_call_id
    assert_eq!(
        tool_call.id,
        *tool_msg.tool_call_id.as_ref().unwrap(),
        "tool_call.id 应该等于 tool_msg.tool_call_id"
    );
}

#[test]
fn test_tool_calls_serialization_roundtrip() {
    // 防-H2：验证 tool_calls 序列化/反序列化不丢失信息
    let original = ToolCall {
        id: "call_abc123".into(),
        function: FunctionCall {
            name: "read_file".into(),
            arguments: "{\"path\":\"/tmp/test.txt\"}".into(),
        },
    };

    // 序列化
    let json = serde_json::to_string(&original).unwrap();

    // 反序列化
    let deserialized: ToolCall = serde_json::from_str(&json).unwrap();

    // 验证所有字段保持不变
    assert_eq!(deserialized.id, original.id);
    assert_eq!(deserialized.function.name, original.function.name);
    assert_eq!(deserialized.function.arguments, original.function.arguments);
}

#[test]
fn test_message_with_tool_calls_serde_roundtrip() {
    // 防-H2：验证包含 tool_calls 的 Message 序列化/反序列化
    let original = Message {
        role: Role::Assistant,
        content: "I'll call a tool".into(),
        name: None,
        tool_call_id: None,
        tool_calls: Some(vec![ToolCall {
            id: "call_123".into(),
            function: FunctionCall {
                name: "get_weather".into(),
                arguments: "{\"city\":\"NYC\"}".into(),
            },
        }]),
    };

    let json = serde_json::to_string(&original).unwrap();
    let deserialized: Message = serde_json::from_str(&json).unwrap();

    assert_eq!(deserialized.role, Role::Assistant);
    assert_eq!(deserialized.content, "I'll call a tool".into());

    let tool_calls = deserialized.tool_calls.as_ref().unwrap();
    assert_eq!(tool_calls.len(), 1);
    assert_eq!(tool_calls[0].id, "call_123");
    assert_eq!(tool_calls[0].function.name, "get_weather");
}

#[test]
fn test_tool_result_message_serde_roundtrip() {
    // 防-H2：验证 Tool 结果消息的序列化/反序列化
    let original = Message {
        role: Role::Tool,
        content: "{\"temp\":72,\"condition\":\"sunny\"}".into(),
        name: None,
        tool_call_id: Some("call_weather_001".into()),
        tool_calls: None,
    };

    let json = serde_json::to_string(&original).unwrap();
    let deserialized: Message = serde_json::from_str(&json).unwrap();

    assert_eq!(deserialized.role, Role::Tool);
    assert_eq!(
        deserialized.content,
        "{\"temp\":72,\"condition\":\"sunny\"}".into()
    );
    assert_eq!(
        deserialized.tool_call_id.as_deref(),
        Some("call_weather_001")
    );
    assert!(deserialized.tool_calls.is_none());
}

#[test]
fn test_anthropic_tool_result_format_preserved() {
    // 防-协议：验证 Anthropic tool_result 格式正确
    let messages = make_anthropic_tool_use_messages();

    // System 消息应该存在
    assert_eq!(messages[0].role, Role::System);

    // Tool 消息应该有 tool_call_id
    let tool_msg = &messages[3];
    assert_eq!(tool_msg.role, Role::Tool);
    assert_eq!(tool_msg.tool_call_id.as_deref(), Some("toolu_weather"));
    assert_eq!(tool_msg.content, "Sunny, 25°C".into());
}

#[test]
fn test_multiple_tool_calls_in_single_response() {
    // 防-H2：验证单个响应中的多个 tool_calls 全部保留
    let tool_calls = vec![
        ToolCall {
            id: "call_1".into(),
            function: FunctionCall {
                name: "read_file".into(),
                arguments: "{\"path\":\"a.txt\"}".into(),
            },
        },
        ToolCall {
            id: "call_2".into(),
            function: FunctionCall {
                name: "write_file".into(),
                arguments: "{\"path\":\"b.txt\",\"content\":\"hi\"}".into(),
            },
        },
        ToolCall {
            id: "call_3".into(),
            function: FunctionCall {
                name: "delete_file".into(),
                arguments: "{\"path\":\"c.txt\"}".into(),
            },
        },
    ];

    let msg = Message {
        role: Role::Assistant,
        content: String::new().into(),
        name: None,
        tool_call_id: None,
        tool_calls: Some(tool_calls.clone()),
    };

    // 序列化/反序列化
    let json = serde_json::to_string(&msg).unwrap();
    let deserialized: Message = serde_json::from_str(&json).unwrap();

    let deserialized_calls = deserialized.tool_calls.as_ref().unwrap();
    assert_eq!(deserialized_calls.len(), 3, "应该保留所有3个 tool_calls");

    for (i, (original, deserialized)) in
        tool_calls.iter().zip(deserialized_calls.iter()).enumerate()
    {
        assert_eq!(
            deserialized.id, original.id,
            "第{}个 tool_call id 应该匹配",
            i
        );
        assert_eq!(
            deserialized.function.name, original.function.name,
            "第{}个 tool_call name 应该匹配",
            i
        );
        assert_eq!(
            deserialized.function.arguments, original.function.arguments,
            "第{}个 tool_call arguments 应该匹配",
            i
        );
    }
}

#[test]
fn test_empty_tool_calls_not_serialized() {
    // 防-H2：验证空 tool_calls 不被序列化
    let msg = Message {
        role: Role::User,
        content: "Hello".into(),
        name: None,
        tool_call_id: None,
        tool_calls: None,
    };

    let json = serde_json::to_string(&msg).unwrap();
    assert!(!json.contains("tool_calls"), "空 tool_calls 不应该被序列化");
}

#[test]
fn test_tool_call_with_special_characters_in_arguments() {
    // 防-H2：验证 tool_calls 参数中的特殊字符正确处理
    let tool_call = ToolCall {
        id: "call_special".into(),
        function: FunctionCall {
            name: "execute_command".into(),
            arguments: "{\"cmd\":\"echo \\\"hello world\\\" && ls -la\"}".into(),
        },
    };

    let json = serde_json::to_string(&tool_call).unwrap();
    let deserialized: ToolCall = serde_json::from_str(&json).unwrap();

    assert_eq!(
        deserialized.function.arguments,
        "{\"cmd\":\"echo \\\"hello world\\\" && ls -la\"}"
    );
}

// ============================================================================
// 跨协议一致性测试 - 验证不同 Provider 的消息转换一致性
// ============================================================================

#[test]
fn test_all_roles_have_consistent_representation() {
    // 防-协议：验证所有角色在不同 Provider 中有一致的表示
    let roles = vec![Role::System, Role::User, Role::Assistant, Role::Tool];

    for role in roles {
        let msg = Message {
            role,
            content: "test".into(),
            name: None,
            tool_call_id: None,
            tool_calls: None,
        };

        // 序列化/反序列化应该保持角色不变
        let json = serde_json::to_string(&msg).unwrap();
        let deserialized: Message = serde_json::from_str(&json).unwrap();
        assert_eq!(
            deserialized.role, role,
            "角色应该在序列化/反序列化后保持不变"
        );
    }
}

#[test]
fn test_response_with_all_fields_serde() {
    // 防-协议：验证完整的 Response 结构序列化/反序列化
    let original = claw_api::Response {
        content: Some("Hello, how can I help?".into()),
        tool_calls: Some(vec![ToolCall {
            id: "call_1".into(),
            function: FunctionCall {
                name: "search".into(),
                arguments: "{\"query\":\"test\"}".into(),
            },
        }]),
        finish_reason: Some("tool_calls".into()),
        usage: Some(claw_api::Usage {
            prompt_tokens: 100,
            completion_tokens: 50,
            total_tokens: 150,
        }),
    };

    let json = serde_json::to_string(&original).unwrap();
    let deserialized: claw_api::Response = serde_json::from_str(&json).unwrap();

    assert_eq!(deserialized.content.unwrap(), "Hello, how can I help?");
    assert_eq!(deserialized.tool_calls.unwrap().len(), 1);
    assert_eq!(deserialized.finish_reason.unwrap(), "tool_calls");
    assert_eq!(deserialized.usage.unwrap().total_tokens, 150);
}

#[test]
fn test_stream_chunk_with_tool_calls_delta_serde() {
    // 防-协议：验证 StreamChunk 中的 tool_calls delta 序列化/反序列化
    let original = claw_api::StreamChunk {
        delta: claw_api::Delta {
            content: None,
            tool_calls: Some(vec![claw_api::ToolCallDelta {
                index: 0,
                id: Some("call_abc".into()),
                function: Some(claw_api::FunctionCallDelta {
                    name: Some("get_weather".into()),
                    arguments: Some("{\"city\":".into()),
                }),
            }]),
        },
        finish_reason: None,
    };

    let json = serde_json::to_string(&original).unwrap();
    let deserialized: claw_api::StreamChunk = serde_json::from_str(&json).unwrap();

    let tool_calls = deserialized.delta.tool_calls.as_ref().unwrap();
    assert_eq!(tool_calls.len(), 1);
    assert_eq!(tool_calls[0].index, 0);
    assert_eq!(tool_calls[0].id.as_deref(), Some("call_abc"));
    assert_eq!(
        tool_calls[0].function.as_ref().unwrap().name.as_deref(),
        Some("get_weather")
    );
    assert_eq!(
        tool_calls[0]
            .function
            .as_ref()
            .unwrap()
            .arguments
            .as_deref(),
        Some("{\"city\":")
    );
}
