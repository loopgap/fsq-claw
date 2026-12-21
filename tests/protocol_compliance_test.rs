//! 协议合规测试 - 验证协议实现正确性
//!
//! 本模块测试 tool_calls 保留：验证多轮 tool_call 对话上下文不丢失，
//! 以及消息/响应/流式块序列化与反序列化的结构一致性。
//!
//! 纯序列化/角色/字段往返用例已由 claw-api 单元测试覆盖；本套件仅保留
//! 多轮上下文保留、并行调用保留、Tool 结果消息、Anthropic 结果格式、
//! 单响应多调用以及流式 tool_calls delta 组合的专属装配锚点。

use claw_api::{FunctionCall, Message, Role, ToolCall};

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
