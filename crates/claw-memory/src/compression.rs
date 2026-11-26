//! Context compression implementation

use claw_api::Message;
use serde::{Deserialize, Serialize};

/// Compression strategy
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum CompressionStrategy {
    /// Prune: Remove old tool outputs
    Prune,
    /// Compact: Summarize conversation
    Compact,
    /// Hybrid: Prune first, then compact if needed
    Hybrid,
}

/// 默认最大 token 数
const DEFAULT_MAX_TOKENS: usize = 4000;
/// 默认目标 token 数
const DEFAULT_TARGET_TOKENS: usize = 2000;
/// 默认保留最近轮数
const DEFAULT_PRESERVE_RECENT_TURNS: usize = 2;
/// Compression configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompressionConfig {
    /// Maximum tokens before compression
    pub max_tokens: usize,
    /// Tokens to keep after compression
    pub target_tokens: usize,
    /// Number of recent turns to preserve
    pub preserve_recent_turns: usize,
    /// Strategy to use
    pub strategy: CompressionStrategy,
}

impl Default for CompressionConfig {
    fn default() -> Self {
        Self {
            max_tokens: DEFAULT_MAX_TOKENS,
            target_tokens: DEFAULT_TARGET_TOKENS,
            preserve_recent_turns: DEFAULT_PRESERVE_RECENT_TURNS,
            strategy: CompressionStrategy::Hybrid,
        }
    }
}

/// Context compressor
pub struct Compressor {
    config: CompressionConfig,
}

impl Compressor {
    /// Create a new compressor
    #[must_use]
    pub fn new(config: CompressionConfig) -> Self {
        Self { config }
    }

    /// Compress messages
    #[must_use]
    pub fn compress(&self, messages: &[Message]) -> Vec<Message> {
        let total_tokens = Self::estimate_tokens(messages);

        if total_tokens <= self.config.max_tokens {
            return messages.to_vec();
        }

        let compressed = match self.config.strategy {
            CompressionStrategy::Prune => self.prune(messages),
            CompressionStrategy::Compact => self.compact(messages),
            CompressionStrategy::Hybrid => {
                let pruned = self.prune(messages);
                let pruned_tokens = Self::estimate_tokens(&pruned);

                if pruned_tokens <= self.config.target_tokens {
                    pruned
                } else {
                    self.compact(&pruned)
                }
            }
        };
        if Self::estimate_tokens(&compressed) < total_tokens {
            compressed
        } else {
            messages.to_vec()
        }
    }

    /// Prune old tool outputs and their associated `tool_calls` metadata
    fn prune(&self, messages: &[Message]) -> Vec<Message> {
        let mut retained = vec![true; messages.len()];
        let protected = claw_api::protected_message_indices(messages, 0);
        let mut recent = self.config.preserve_recent_turns;
        let mut index = messages.len();
        while index > 0 {
            let Some(group) = claw_api::atomic_message_group(messages, index - 1) else {
                break;
            };
            let tools = messages[group.clone()]
                .iter()
                .filter(|message| message.role == claw_api::Role::Tool)
                .count();
            if tools != 0 {
                if recent == 0 && group.clone().all(|index| !protected.contains(&index)) {
                    retained[group.clone()].fill(false);
                } else {
                    recent = recent.saturating_sub(1);
                }
            }
            index = group.start;
        }
        messages
            .iter()
            .zip(retained)
            .filter(|(_, keep)| *keep)
            .map(|(message, _)| message.clone())
            .collect()
    }
    /// Compact conversation by summarizing
    fn compact(&self, messages: &[Message]) -> Vec<Message> {
        let mut result = Vec::new();

        // Keep system message
        if let Some(system_msg) = messages.first()
            && system_msg.role == claw_api::Role::System
        {
            result.push(system_msg.clone());
        }

        // Keep recent messages
        let recent_count = self.config.preserve_recent_turns.saturating_mul(3);
        let proposed_start = messages.len().saturating_sub(recent_count);
        let mut start_idx = claw_api::atomic_message_group(messages, proposed_start)
            .map_or(proposed_start, |group| group.start);
        if let Some(index) = claw_api::latest_user_message_index(messages) {
            start_idx = start_idx.min(index);
        }
        if let Some(index) = messages.len().checked_sub(1)
            && let Some(group) = claw_api::atomic_message_group(messages, index)
        {
            start_idx = start_idx.min(group.start);
        }

        // Add summary of older messages
        if start_idx > 0 {
            let summary = Self::summarize_messages(&messages[..start_idx]);
            result.push(Message {
                role: claw_api::Role::Assistant,
                content: summary.into(),
                name: Some("context_summary".into()),
                tool_call_id: None,
                tool_calls: None,
            });
        }

        // Add recent messages
        for (index, msg) in messages.iter().enumerate().skip(start_idx) {
            if index != 0 || msg.role != claw_api::Role::System {
                result.push(msg.clone());
            }
        }

        result
    }

    /// 提取文本中的高频关键词（排除停用词）
    fn extract_keywords(text: &str) -> std::collections::HashMap<String, usize> {
        static STOP_WORDS: std::sync::LazyLock<std::collections::HashSet<&'static str>> =
            std::sync::LazyLock::new(|| {
                [
                    // 英文停用词
                    "the", "a", "an", "is", "are", "was", "were", "be", "been", "being", "have",
                    "has", "had", "do", "does", "did", "will", "would", "could", "should", "may",
                    "might", "shall", "can", "to", "of", "in", "for", "on", "with", "at", "by",
                    "from", "this", "that", "it", "and", "or", "but", "not", "no", "so", "if",
                    "then", "else", "when", "what", "which", "who", "how", "i", "me", "my", "we",
                    "our", "you", "your", "he", "she", "they", "them", "their", "about", "up",
                    "out", "just", "also", // 中文停用词
                    "的", "了", "是", "在", "我", "有", "和", "就", "不", "人", "都", "一", "一个",
                    "上", "也", "很", "到", "说", "要", "去", "你", "会", "着", "没有", "看", "好",
                    "自己", "这", "他", "她", "它", "们", "那", "些", "吗", "吧", "啊",
                ]
                .iter()
                .copied()
                .collect()
            });

        let mut freq = std::collections::HashMap::new();
        for word in text.split_whitespace() {
            let lower = word.to_lowercase();
            let clean: String = lower
                .chars()
                .filter(|c| c.is_alphanumeric() || !c.is_ascii())
                .collect();
            if clean.len() >= 2 && !STOP_WORDS.contains(clean.as_str()) {
                *freq.entry(clean).or_insert(0) += 1;
            }
        }

        freq
    }

    fn top_keywords(text: &str, max_keywords: usize) -> Vec<String> {
        let mut words: Vec<(String, usize)> = Self::extract_keywords(text).into_iter().collect();
        words.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
        words
            .into_iter()
            .take(max_keywords)
            .map(|(w, _)| w)
            .collect()
    }

    /// 从助手消息中提取决策和行动项
    fn extract_action_items(text: &str) -> Vec<String> {
        let patterns = [
            "决定",
            "选择",
            "确认",
            "建议",
            "计划",
            "需要",
            "应当",
            "必须",
            "推荐",
            "考虑",
            "decide",
            "choose",
            "confirm",
            "suggest",
            "plan",
            "need",
            "should",
            "recommend",
            "consider",
            "must",
            "implement",
            "create",
            "fix",
            "update",
            "change",
            "modify",
            "add",
            "remove",
            "refactor",
            "design",
            "build",
            "deploy",
        ];
        let mut items = Vec::new();
        for sentence in text.split(['.', '。', '\n']) {
            let trimmed = sentence.trim();
            if trimmed.is_empty() {
                continue;
            }
            let lower = trimmed.to_lowercase();
            if patterns.iter().any(|p| lower.contains(p)) {
                // 截断过长的句子
                let item = if trimmed.chars().count() > 80 {
                    let truncated: String = trimmed.chars().take(80).collect();
                    format!("{truncated}…")
                } else {
                    trimmed.to_string()
                };
                items.push(item);
            }
        }
        items
    }

    /// 语义压缩：提取主题、决策、行动项生成有意义的摘要
    fn summarize_messages(messages: &[Message]) -> String {
        let user_turns = messages
            .iter()
            .filter(|m| m.role == claw_api::Role::User)
            .count();
        let assistant_turns = messages
            .iter()
            .filter(|m| m.role == claw_api::Role::Assistant)
            .count();
        let tool_calls_count = messages
            .iter()
            .filter(|m| m.role == claw_api::Role::Tool)
            .count();

        // 提取用户消息主题关键词
        let mut user_text = String::new();
        for message in messages.iter().filter(|m| m.role == claw_api::Role::User) {
            if !user_text.is_empty() {
                user_text.push(' ');
            }
            user_text.push_str(&message.content.text_projection());
        }
        let topics = Self::top_keywords(&user_text, 5);

        // 提取助手消息中的决策和行动项
        let mut assistant_text = String::new();
        for message in messages
            .iter()
            .filter(|m| m.role == claw_api::Role::Assistant)
        {
            if !assistant_text.is_empty() {
                assistant_text.push(' ');
            }
            assistant_text.push_str(&message.content.text_projection());
        }
        let action_items = Self::extract_action_items(&assistant_text);

        let mut parts = vec![format!(
            "[Previous conversation summary: {} user, {} assistant, {} tool calls]",
            user_turns, assistant_turns, tool_calls_count
        )];

        if !topics.is_empty() {
            parts.push(format!("Topics: {}", topics.join(", ")));
        }

        if !action_items.is_empty() {
            let display_items: Vec<&str> = action_items
                .iter()
                .take(3)
                .map(std::string::String::as_str)
                .collect();
            parts.push(format!(
                "Key decisions/actions: {}",
                display_items.join("; ")
            ));
        }

        parts.join(". ")
    }

    /// Share the complete message estimate with runtime admission and diagnostics.
    fn estimate_tokens(messages: &[Message]) -> usize {
        messages.iter().fold(0_usize, |total, message| {
            total.saturating_add(message.estimated_tokens())
        })
    }

    /// Get compression stats
    #[must_use]
    pub fn stats(&self, original: &[Message], compressed: &[Message]) -> CompressionStats {
        let original_tokens = Self::estimate_tokens(original);
        let compressed_tokens = Self::estimate_tokens(compressed);

        CompressionStats {
            original_messages: original.len(),
            compressed_messages: compressed.len(),
            original_tokens,
            compressed_tokens,
            compression_ratio: if original_tokens > 0 {
                f64::from(u32::try_from(compressed_tokens).unwrap_or(u32::MAX))
                    / f64::from(u32::try_from(original_tokens).unwrap_or(u32::MAX))
            } else {
                1.0
            },
        }
    }
}

/// Compression statistics
#[derive(Debug)]
pub struct CompressionStats {
    /// Number of messages in the original conversation.
    pub original_messages: usize,
    /// Number of messages after compression.
    pub compressed_messages: usize,
    /// Estimated token count of the original conversation.
    pub original_tokens: usize,
    /// Estimated token count after compression.
    pub compressed_tokens: usize,
    /// Ratio of compressed tokens to original tokens (lower is better).
    pub compression_ratio: f64,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn create_test_messages(count: usize) -> Vec<Message> {
        let mut messages = Vec::new();

        messages.push(Message {
            role: claw_api::Role::System,
            content: "You are a helpful assistant.".to_string().into(),
            name: None,
            tool_call_id: None,
            tool_calls: None,
        });

        for i in 0..count {
            messages.push(Message {
                role: claw_api::Role::User,
                content: format!("User message {}", i).into(),
                name: None,
                tool_call_id: None,
                tool_calls: None,
            });

            messages.push(Message {
                role: claw_api::Role::Assistant,
                content: format!("Assistant response {}", i).into(),
                name: None,
                tool_call_id: None,
                tool_calls: None,
            });
        }

        messages
    }

    #[test]
    fn test_compression_not_needed() {
        let config = CompressionConfig {
            max_tokens: 10000,
            ..Default::default()
        };
        let compressor = Compressor::new(config);
        let messages = create_test_messages(5);

        let compressed = compressor.compress(&messages);
        assert_eq!(compressed.len(), messages.len());
    }

    #[test]
    fn test_prune_strategy() {
        let config = CompressionConfig {
            max_tokens: 100,
            target_tokens: 50,
            strategy: CompressionStrategy::Prune,
            ..Default::default()
        };
        let compressor = Compressor::new(config);
        let messages = create_test_messages(10);

        let compressed = compressor.compress(&messages);
        assert!(compressed.len() <= messages.len());
    }

    #[test]
    fn test_compression_stats() {
        let config = CompressionConfig::default();
        let compressor = Compressor::new(config);

        let original = create_test_messages(10);
        let compressed = create_test_messages(5);

        let stats = compressor.stats(&original, &compressed);
        assert_eq!(stats.original_messages, 21); // 1 system + 10 * 2
        assert_eq!(stats.compressed_messages, 11); // 1 system + 5 * 2
    }

    #[test]
    fn test_estimate_tokens_chinese() {
        let msgs = vec![Message {
            role: claw_api::Role::User,
            content: "你好世界".to_string().into(),
            name: None,
            tool_call_id: None,
            tool_calls: None,
        }];
        let tokens = Compressor::estimate_tokens(&msgs);
        assert_eq!(tokens, "你好世界".len() + 16);
    }

    #[test]
    fn test_estimate_tokens_english() {
        let msgs = vec![Message {
            role: claw_api::Role::User,
            content: "hello world".to_string().into(),
            name: None,
            tool_call_id: None,
            tool_calls: None,
        }];
        let tokens = Compressor::estimate_tokens(&msgs);
        assert_eq!(tokens, "hello world".len() + 16);
    }

    #[test]
    fn test_estimate_tokens_mixed() {
        let msgs = vec![Message {
            role: claw_api::Role::User,
            content: "hello 你好".to_string().into(),
            name: None,
            tool_call_id: None,
            tool_calls: None,
        }];
        let tokens = Compressor::estimate_tokens(&msgs);
        assert_eq!(tokens, "hello 你好".len() + 16);
    }

    #[test]
    fn test_summarize_messages_extracts_topics() {
        let messages = vec![
            Message {
                role: claw_api::Role::User,
                content: "How do I configure the database connection?"
                    .to_string()
                    .into(),
                name: None,
                tool_call_id: None,
                tool_calls: None,
            },
            Message {
                role: claw_api::Role::Assistant,
                content: "You should configure the database connection in config.toml"
                    .to_string()
                    .into(),
                name: None,
                tool_call_id: None,
                tool_calls: None,
            },
            Message {
                role: claw_api::Role::User,
                content: "The database connection is failing with timeout errors"
                    .to_string()
                    .into(),
                name: None,
                tool_call_id: None,
                tool_calls: None,
            },
        ];

        let summary = Compressor::summarize_messages(&messages);
        assert!(summary.contains("Topics:"), "摘要应包含主题: {summary}");
        // "database" 和 "connection" 应该是高频词
        assert!(
            summary.contains("database") || summary.contains("connection"),
            "摘要应包含 'database' 或 'connection': {summary}"
        );
        // 决策提取
        assert!(
            summary.contains("Key decisions"),
            "摘要应包含决策: {summary}"
        );
    }

    #[test]
    fn test_summarize_messages_extracts_action_items() {
        let messages = vec![
            Message {
                role: claw_api::Role::User,
                content: "What should we do next?".to_string().into(),
                name: None,
                tool_call_id: None,
                tool_calls: None,
            },
            Message {
                role: claw_api::Role::Assistant,
                content: "We need to implement the authentication module. Then fix the login bug."
                    .to_string()
                    .into(),
                name: None,
                tool_call_id: None,
                tool_calls: None,
            },
        ];

        let summary = Compressor::summarize_messages(&messages);
        assert!(
            summary.contains("Key decisions"),
            "摘要应包含决策部分: {summary}"
        );
        assert!(
            summary.contains("implement") || summary.contains("fix"),
            "摘要应包含行动项关键词: {summary}"
        );
    }

    #[test]
    fn test_summarize_messages_empty() {
        let summary = Compressor::summarize_messages(&[]);
        assert!(summary.contains("0 user"), "空消息应显示 0: {summary}");
    }

    #[test]
    fn test_extract_keywords_basic() {
        let keywords = Compressor::top_keywords("rust programming language rust compiler rust", 3);
        assert_eq!(keywords[0], "rust", "最高频词应为 rust");
        assert!(
            keywords.contains(&"programming".to_string())
                || keywords.contains(&"compiler".to_string())
        );
    }

    #[test]
    fn test_extract_keywords_filters_stop_words() {
        let keywords = Compressor::top_keywords("the a is are was were be", 5);
        // 所有词都是停用词，应为空
        assert!(keywords.is_empty(), "停用词应被过滤: {keywords:?}");
    }

    #[test]
    fn test_extract_action_items_english() {
        let items =
            Compressor::extract_action_items("We need to fix the login bug. The UI looks fine.");
        assert!(!items.is_empty(), "应提取行动项");
        assert!(items[0].contains("fix"), "行动项应包含 'fix': {items:?}");
    }

    #[test]
    fn test_extract_action_items_chinese() {
        let items = Compressor::extract_action_items("决定使用 Rust 重写模块。明天天气不错。");
        assert!(!items.is_empty(), "应提取中文决策项");
        assert!(items[0].contains("决定"), "决策项应包含 '决定': {items:?}");
    }

    #[test]
    fn test_extract_action_items_utf8_safe_truncation() {
        // 构造超过80个中文字符的句子，验证不会 panic
        let long_chinese = format!("{}决定要完成这个任务。", "测试".repeat(50));
        let items = Compressor::extract_action_items(&long_chinese);
        assert!(!items.is_empty(), "应提取中文决策项");
        // 截断后应以 … 结尾
        assert!(
            items[0].ends_with('…'),
            "超长句子应被截断并以 … 结尾: {}",
            &items[0][items[0].len().saturating_sub(20)..]
        );
    }

    #[test]
    fn test_prune_clears_tool_calls_metadata() {
        let config = CompressionConfig {
            max_tokens: 10,
            target_tokens: 5,
            preserve_recent_turns: 1,
            strategy: CompressionStrategy::Prune,
        };
        let compressor = Compressor::new(config);

        let messages = vec![
            // 第1轮: assistant 发出 tool_call, tool 返回结果
            Message {
                role: claw_api::Role::User,
                content: "Search for something".to_string().into(),
                name: None,
                tool_call_id: None,
                tool_calls: None,
            },
            Message {
                role: claw_api::Role::Assistant,
                content: "I'll search for that".to_string().into(),
                name: None,
                tool_call_id: None,
                tool_calls: Some(vec![claw_api::ToolCall {
                    id: "call_1".to_string(),
                    function: claw_api::FunctionCall {
                        name: "grep".to_string(),
                        arguments: "{}".to_string(),
                    },
                }]),
            },
            Message {
                role: claw_api::Role::Tool,
                content: "search result from call_1".to_string().into(),
                name: Some("grep".to_string()),
                tool_call_id: Some("call_1".to_string()),
                tool_calls: None,
            },
            // 第2轮: 同样结构 (recent)
            Message {
                role: claw_api::Role::User,
                content: "Search again".to_string().into(),
                name: None,
                tool_call_id: None,
                tool_calls: None,
            },
            Message {
                role: claw_api::Role::Assistant,
                content: "I'll search again".to_string().into(),
                name: None,
                tool_call_id: None,
                tool_calls: Some(vec![claw_api::ToolCall {
                    id: "call_2".to_string(),
                    function: claw_api::FunctionCall {
                        name: "grep".to_string(),
                        arguments: "{}".to_string(),
                    },
                }]),
            },
            Message {
                role: claw_api::Role::Tool,
                content: "search result from call_2".to_string().into(),
                name: Some("grep".to_string()),
                tool_call_id: Some("call_2".to_string()),
                tool_calls: None,
            },
        ];

        let compressed = compressor.prune(&messages);

        assert!(
            !compressed
                .iter()
                .any(|message| message.tool_call_id.as_deref() == Some("call_1"))
        );
        assert!(!compressed.iter().any(|message| {
            message
                .tool_calls
                .as_ref()
                .is_some_and(|calls| calls.iter().any(|call| call.id == "call_1"))
        }));
        // 第2轮的 tool 消息应保留 (recent)
        let second_tool = compressed
            .iter()
            .find(|m| {
                m.role == claw_api::Role::Tool && m.tool_call_id == Some("call_2".to_string())
            })
            .unwrap();
        assert_eq!(
            second_tool.content.text_projection(),
            "search result from call_2"
        );

        // 第2轮的 assistant 消息应保留 tool_calls
        let second_assistant = compressed
            .iter()
            .find(|m| {
                m.role == claw_api::Role::Assistant
                    && m.content.text_projection() == "I'll search again"
            })
            .unwrap();
        assert!(
            second_assistant.tool_calls.is_some(),
            "未被修剪 tool 对应的 assistant 消息应保留 tool_calls"
        );
    }

    #[test]
    fn test_prune_preserves_partial_tool_calls() {
        let config = CompressionConfig {
            max_tokens: 10,
            target_tokens: 5,
            preserve_recent_turns: 1,
            strategy: CompressionStrategy::Prune,
        };
        let compressor = Compressor::new(config);

        // assistant 发出2个 tool_calls，只有1个被修剪
        let messages = vec![
            Message {
                role: claw_api::Role::User,
                content: "Do two things".to_string().into(),
                name: None,
                tool_call_id: None,
                tool_calls: None,
            },
            Message {
                role: claw_api::Role::Assistant,
                content: "I'll do both".to_string().into(),
                name: None,
                tool_call_id: None,
                tool_calls: Some(vec![
                    claw_api::ToolCall {
                        id: "call_a".to_string(),
                        function: claw_api::FunctionCall {
                            name: "tool_a".to_string(),
                            arguments: "{}".to_string(),
                        },
                    },
                    claw_api::ToolCall {
                        id: "call_b".to_string(),
                        function: claw_api::FunctionCall {
                            name: "tool_b".to_string(),
                            arguments: "{}".to_string(),
                        },
                    },
                ]),
            },
            Message {
                role: claw_api::Role::Tool,
                content: "result A".to_string().into(),
                name: Some("tool_a".to_string()),
                tool_call_id: Some("call_a".to_string()),
                tool_calls: None,
            },
            Message {
                role: claw_api::Role::Tool,
                content: "result B".to_string().into(),
                name: Some("tool_b".to_string()),
                tool_call_id: Some("call_b".to_string()),
                tool_calls: None,
            },
            // recent 轮次
            Message {
                role: claw_api::Role::User,
                content: "Continue".to_string().into(),
                name: None,
                tool_call_id: None,
                tool_calls: None,
            },
            Message {
                role: claw_api::Role::Assistant,
                content: "Done".to_string().into(),
                name: None,
                tool_call_id: None,
                tool_calls: None,
            },
        ];

        let compressed = compressor.prune(&messages);

        let assistant = compressed
            .iter()
            .find(|message| {
                message.role == claw_api::Role::Assistant
                    && message.content.text_projection() == "I'll do both"
            })
            .unwrap();
        let calls = assistant.tool_calls.as_ref().unwrap();
        assert_eq!(
            calls.len(),
            2,
            "the newest multi-tool group must remain complete"
        );
        for id in ["call_a", "call_b"] {
            assert!(calls.iter().any(|call| call.id == id));
            assert!(
                compressed
                    .iter()
                    .any(|message| message.tool_call_id.as_deref() == Some(id))
            );
        }
    }
    #[test]
    fn test_compact_with_semantic_summary() {
        let config = CompressionConfig {
            max_tokens: 10,
            target_tokens: 5,
            preserve_recent_turns: 1,
            strategy: CompressionStrategy::Compact,
        };
        let compressor = Compressor::new(config);

        let mut messages = vec![Message {
            role: claw_api::Role::System,
            content: "You are helpful".to_string().into(),
            name: None,
            tool_call_id: None,
            tool_calls: None,
        }];

        // 添加多轮对话
        for i in 0..5 {
            messages.push(Message {
                role: claw_api::Role::User,
                content: format!("Help me fix the database connection issue number {}", i).into(),
                name: None,
                tool_call_id: None,
                tool_calls: None,
            });
            messages.push(Message {
                role: claw_api::Role::Assistant,
                content: format!("We need to implement a fix for connection issue {}", i).into(),
                name: None,
                tool_call_id: None,
                tool_calls: None,
            });
        }

        let compressed = compressor.compress(&messages);

        // 应有摘要消息
        let summary_msg = compressed.iter().find(|m| {
            m.role == claw_api::Role::Assistant
                && m.name.as_deref() == Some("context_summary")
                && m.content
                    .text_projection()
                    .contains("Previous conversation summary")
        });
        assert!(summary_msg.is_some(), "应生成摘要消息");

        let summary = summary_msg.unwrap().content.text_projection();
        // 摘要应包含主题
        assert!(
            summary.contains("database") || summary.contains("connection"),
            "摘要应包含主题关键词: {summary}"
        );
        // 摘要应包含行动项
        assert!(
            summary.contains("Key decisions")
                || summary.contains("implement")
                || summary.contains("fix"),
            "摘要应包含行动项: {summary}"
        );
    }
}

#[cfg(test)]
mod closure_contract_tests {
    use super::{CompressionConfig, CompressionStrategy, Compressor};
    use claw_api::{ContentPart, FunctionCall, Message, MessageContent, Role, ToolCall};

    fn text(role: Role, content: &str) -> Message {
        Message {
            role,
            content: content.into(),
            name: None,
            tool_call_id: None,
            tool_calls: None,
        }
    }

    fn invocation(call_id: &str) -> ToolCall {
        ToolCall {
            id: call_id.into(),
            function: FunctionCall {
                name: "robot.observe".into(),
                arguments: serde_json::json!({"description": "x".repeat(2048)}).to_string(),
            },
        }
    }

    fn call() -> Message {
        Message {
            role: Role::Assistant,
            content: "".into(),
            name: None,
            tool_call_id: None,
            tool_calls: Some(vec![invocation("inspection")]),
        }
    }

    fn output(call_id: &str) -> Message {
        Message {
            role: Role::Tool,
            content: "observation".into(),
            name: Some("robot.observe".into()),
            tool_call_id: Some(call_id.into()),
            tool_calls: None,
        }
    }

    #[test]
    fn compression_statistics_count_metadata_even_without_assistant_text() {
        let compressor = Compressor::new(CompressionConfig::default());
        let stats = compressor.stats(&[call()], &[]);
        assert!(stats.original_tokens >= 2048);
        assert_eq!(stats.compressed_tokens, 0);
    }

    #[test]
    fn compression_statistics_include_persistent_user_image_parts() {
        let image = Message {
            role: Role::User,
            content: MessageContent::User {
                text: "look".into(),
                parts: vec![ContentPart::ImageBase64 {
                    media_type: "image/png".into(),
                    data: "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVQIHWP4z8DwHwAFgAI/ScLbtAAAAABJRU5ErkJggg==".into(),
                    detail: None,
                }],
            },
            name: None,
            tool_call_id: None,
            tool_calls: None,
        };
        let compressor = Compressor::new(CompressionConfig::default());
        assert!(compressor.stats(&[image], &[]).original_tokens >= 1024);
    }

    #[test]
    fn metadata_budget_pressure_triggers_pruning_of_an_old_tool_group() {
        let latest_user = text(Role::User, "report status");
        let messages = vec![
            text(Role::User, "old inspection"),
            call(),
            output("inspection"),
            latest_user.clone(),
            text(Role::Assistant, "ready"),
        ];
        let compressor = Compressor::new(CompressionConfig {
            max_tokens: 256,
            target_tokens: 128,
            strategy: CompressionStrategy::Prune,
            preserve_recent_turns: 0,
        });
        let compressed = compressor.compress(&messages);
        assert!(compressed.len() < messages.len());
        assert!(compressed.contains(&latest_user));
        assert!(
            !compressed
                .iter()
                .any(|message| message.tool_calls.is_some())
        );
        assert!(!compressed.iter().any(|message| message.role == Role::Tool));
    }

    #[test]
    fn compaction_keeps_the_latest_user_before_a_long_atomic_tool_group() {
        let latest_user = text(Role::User, "inspect the doorway");
        let mut action = call();
        action.tool_calls = Some(
            (0..4)
                .map(|index| invocation(&format!("inspection-{index}")))
                .collect(),
        );
        let mut messages = vec![
            text(Role::System, "trusted instruction"),
            text(Role::User, "old request"),
            text(Role::Assistant, "old answer"),
            latest_user.clone(),
            action,
        ];
        messages.extend((0..4).map(|index| output(&format!("inspection-{index}"))));
        let compressor = Compressor::new(CompressionConfig {
            max_tokens: 1,
            target_tokens: 1,
            strategy: CompressionStrategy::Compact,
            preserve_recent_turns: 1,
        });
        let compressed = compressor.compress(&messages);
        let user_index = compressed
            .iter()
            .position(|message| message == &latest_user)
            .unwrap();
        let call_index = compressed
            .iter()
            .position(|message| message.tool_calls.is_some())
            .unwrap();
        assert!(user_index < call_index);
        assert_eq!(
            compressed
                .iter()
                .filter(|message| message.role == Role::Tool)
                .count(),
            4
        );
    }

    #[test]
    fn compaction_without_actual_token_savings_keeps_the_original_conversation() {
        let messages = vec![
            text(Role::User, "hi"),
            text(Role::Assistant, "ok"),
            text(Role::User, "inspect"),
            text(Role::Assistant, "ready"),
        ];
        let compressor = Compressor::new(CompressionConfig {
            max_tokens: 1,
            target_tokens: 1,
            strategy: CompressionStrategy::Compact,
            preserve_recent_turns: 1,
        });
        assert_eq!(compressor.compress(&messages), messages);
    }
}
