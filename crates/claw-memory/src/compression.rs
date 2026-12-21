//! Context compression: hard-budget projections and deterministic tool-output
//! pruning.
//!
//! The provider hand-off is a projection over the working context. The durable
//! run history is never deleted by this code; an older tool output is replaced
//! in the projection by a bounded placeholder that keeps its original byte
//! count and a content hash pointer for later retrieval/verification. No model call
//! is made on this path. Provider-native compaction and model self-summary are
//! not wired; the opt-in design is recorded in the consolidation spec §8.3.

use claw_api::{Message, MessageContent, Role, ToolOutput};
use serde::{Deserialize, Serialize};
use std::collections::hash_map::DefaultHasher;
use std::hash::Hasher;

/// 默认最大 token 数（估算上界，非计费口径）
const DEFAULT_MAX_TOKENS: usize = 4000;
/// 默认目标 token 数
const DEFAULT_TARGET_TOKENS: usize = 2000;
/// 默认保留最近轮数
const DEFAULT_PRESERVE_RECENT_TURNS: usize = 2;

/// Compression budget configuration for the working-context projection.
///
/// The durable run history remains the authoritative record; this config only
/// bounds the projection handed to the provider.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompressionConfig {
    /// Maximum estimated tokens before pruning applies.
    pub max_tokens: usize,
    /// Target estimated tokens after pruning.
    pub target_tokens: usize,
    /// Number of most recent tool outputs to keep intact.
    pub preserve_recent_turns: usize,
}

impl Default for CompressionConfig {
    fn default() -> Self {
        Self {
            max_tokens: DEFAULT_MAX_TOKENS,
            target_tokens: DEFAULT_TARGET_TOKENS,
            preserve_recent_turns: DEFAULT_PRESERVE_RECENT_TURNS,
        }
    }
}

/// Deterministic placeholder kept in the projection after an older tool output
/// is pruned. The original payload stays in the durable run history; only the
/// byte count and content hash pointer are retained here.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrunedToolOutputPointer {
    /// Original projection byte count.
    pub original_bytes: usize,
    /// Truncated deterministic hash of the original projection.
    pub content_hash: String,
}

fn content_hash(text: &str) -> String {
    let mut hasher = DefaultHasher::new();
    hasher.write(text.as_bytes());
    format!("{:016x}", hasher.finish())
}

fn placeholder_text(original_bytes: usize, content_hash: &str) -> String {
    format!("[tool output pruned: {original_bytes} bytes; hash:{content_hash}]")
}

/// Estimate the total token cost of a message slice, including tool metadata
/// and protocol framing. This is an admission estimate, not a provider billing
/// measurement.
fn estimate_tokens(messages: &[Message]) -> usize {
    messages.iter().fold(0_usize, |total, message| {
        total.saturating_add(message.estimated_tokens())
    })
}

/// Deterministic tool-output pruning.
///
/// Older tool outputs are replaced with a bounded placeholder carrying the
/// original byte count and a content hash pointer. Protected messages (pinned, the
/// latest original user request, the trailing atomic group) and their atomic
/// groups are kept intact; the most recent `preserve_recent_turns` tool outputs
/// are kept intact. Atomic groups are never split. No model call is made.
///
/// When the estimated cost is already within `max_tokens`, the messages are
/// returned unchanged.
#[must_use]
pub fn prune_old_tool_outputs(messages: &[Message], config: &CompressionConfig) -> Vec<Message> {
    if estimate_tokens(messages) <= config.max_tokens {
        return messages.to_vec();
    }

    let protected = claw_api::protected_message_indices(messages, 0);

    // Mark the most recent tool outputs for preservation, counting from the tail.
    let mut keep_recent = std::collections::BTreeSet::new();
    let mut recent = config.preserve_recent_turns;
    for (index, message) in messages.iter().enumerate().rev() {
        if message.role == Role::Tool && recent > 0 {
            keep_recent.insert(index);
            recent -= 1;
        }
    }

    messages
        .iter()
        .enumerate()
        .map(|(index, message)| {
            let is_tool = message.role == Role::Tool;
            if protected.contains(&index) || (is_tool && keep_recent.contains(&index)) {
                return message.clone();
            }
            if !is_tool {
                return message.clone();
            }

            let original = message.content.text_projection();
            let original_bytes = original.len();
            let content_hash = content_hash(&original);
            let mut placeholder = message.clone();
            placeholder.content = MessageContent::Tool(ToolOutput::text(placeholder_text(
                original_bytes,
                &content_hash,
            )));
            placeholder
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use claw_api::{ContentPart, FunctionCall, MessageContent, ToolCall};

    fn user(text: &str) -> Message {
        Message {
            role: Role::User,
            content: text.to_string().into(),
            name: None,
            tool_call_id: None,
            tool_calls: None,
        }
    }

    fn assistant_call(call_id: &str) -> Message {
        Message {
            role: Role::Assistant,
            content: "".into(),
            name: None,
            tool_call_id: None,
            tool_calls: Some(vec![ToolCall {
                id: call_id.into(),
                function: FunctionCall {
                    name: "grep".into(),
                    arguments: "{}".into(),
                },
            }]),
        }
    }

    fn tool_output(call_id: &str, text: &str) -> Message {
        Message {
            role: Role::Tool,
            content: text.to_string().into(),
            name: Some("grep".into()),
            tool_call_id: Some(call_id.into()),
            tool_calls: None,
        }
    }

    fn tight_config() -> CompressionConfig {
        CompressionConfig {
            max_tokens: 20,
            target_tokens: 10,
            preserve_recent_turns: 1,
        }
    }

    #[test]
    fn metadata_budget_pressure_triggers_pruning_of_an_old_tool_group() {
        let latest_user = user("report status");
        let messages = vec![
            user("old inspection"),
            assistant_call("inspection"),
            tool_output("inspection", &"observation ".repeat(64)),
            latest_user.clone(),
            assistant_call("inspection-2"),
            tool_output("inspection-2", "recent observation"),
        ];

        let pruned = prune_old_tool_outputs(&messages, &tight_config());
        assert!(pruned.contains(&latest_user));

        let old = pruned
            .iter()
            .find(|message| message.tool_call_id.as_deref() == Some("inspection"))
            .expect("old tool slot must be retained");
        let projection = old.content.text_projection();
        assert!(
            projection.contains("[tool output pruned:"),
            "placeholder: {projection}"
        );
        assert!(
            !projection.contains("observation"),
            "raw payload must not survive"
        );

        let recent = pruned
            .iter()
            .find(|message| message.tool_call_id.as_deref() == Some("inspection-2"))
            .expect("recent tool output must be kept");
        assert_eq!(recent.content.text_projection(), "recent observation");
    }

    #[test]
    fn compaction_keeps_the_latest_user_before_a_long_atomic_tool_group() {
        let latest_user = user("inspect the doorway");
        let mut action = assistant_call("inspection-0");
        action.tool_calls = Some(
            (0..4)
                .map(|index| ToolCall {
                    id: format!("inspection-{index}"),
                    function: FunctionCall {
                        name: "robot.observe".into(),
                        arguments: "{}".into(),
                    },
                })
                .collect(),
        );
        let mut messages = vec![
            Message {
                role: Role::System,
                content: "trusted instruction".into(),
                name: None,
                tool_call_id: None,
                tool_calls: None,
            },
            user("old request"),
            Message {
                role: Role::Assistant,
                content: "old answer".into(),
                name: None,
                tool_call_id: None,
                tool_calls: None,
            },
            latest_user.clone(),
            action,
        ];
        messages.extend(
            (0..4).map(|index| tool_output(&format!("inspection-{index}"), "group observation")),
        );

        let pruned = prune_old_tool_outputs(&messages, &tight_config());

        let user_index = pruned
            .iter()
            .position(|message| message == &latest_user)
            .expect("latest original user must be retained");
        let call_index = pruned
            .iter()
            .position(|message| message.tool_calls.is_some())
            .expect("atomic assistant group must be retained");
        assert!(user_index < call_index);
        assert_eq!(
            pruned
                .iter()
                .filter(|message| message.role == Role::Tool)
                .count(),
            4
        );
    }

    #[test]
    fn compaction_without_actual_token_savings_keeps_the_original_conversation() {
        let messages = vec![
            user("hi"),
            Message {
                role: Role::Assistant,
                content: "ok".into(),
                name: None,
                tool_call_id: None,
                tool_calls: None,
            },
            user("inspect"),
            Message {
                role: Role::Assistant,
                content: "ready".into(),
                name: None,
                tool_call_id: None,
                tool_calls: None,
            },
        ];
        let config = CompressionConfig {
            max_tokens: 10_000,
            target_tokens: 5_000,
            preserve_recent_turns: 2,
        };

        let pruned = prune_old_tool_outputs(&messages, &config);
        assert_eq!(pruned, messages);
    }

    #[test]
    fn compression_statistics_count_metadata_even_without_assistant_text() {
        let call = Message {
            role: Role::Assistant,
            content: "".into(),
            name: None,
            tool_call_id: None,
            tool_calls: Some(vec![ToolCall {
                id: "inspection".into(),
                function: FunctionCall {
                    name: "robot.observe".into(),
                    arguments: serde_json::json!({"description": "x".repeat(2048)}).to_string(),
                },
            }]),
        };
        let estimate = estimate_tokens(&[call]);
        assert!(estimate >= 2048, "metadata estimate: {estimate}");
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
        assert!(estimate_tokens(&[image]) >= 1024);
    }

    #[test]
    fn prune_replaces_old_tool_output_with_bounded_placeholder() {
        let messages = vec![
            user("first request"),
            assistant_call("call_1"),
            tool_output("call_1", &"old result ".repeat(64)),
            user("latest request"),
            assistant_call("call_2"),
            tool_output("call_2", "recent result"),
        ];

        let pruned = prune_old_tool_outputs(&messages, &tight_config());

        let old = pruned
            .iter()
            .find(|message| message.tool_call_id.as_deref() == Some("call_1"))
            .expect("old tool slot must be retained");
        let projection = old.content.text_projection();
        assert!(
            projection.contains("[tool output pruned:"),
            "placeholder: {projection}"
        );
        assert!(projection.contains("bytes; hash:"));
        assert!(
            !projection.contains("old result"),
            "raw payload must not survive"
        );

        let recent = pruned
            .iter()
            .find(|message| message.tool_call_id.as_deref() == Some("call_2"))
            .expect("recent tool output must be kept");
        assert_eq!(recent.content.text_projection(), "recent result");
    }

    #[test]
    fn prune_retains_message_slots_and_call_ids_for_durable_history() {
        let messages = vec![
            user("first request"),
            assistant_call("call_1"),
            tool_output("call_1", &"old result ".repeat(64)),
            user("latest request"),
            assistant_call("call_2"),
            tool_output("call_2", "recent result"),
        ];

        let pruned = prune_old_tool_outputs(&messages, &tight_config());
        assert_eq!(pruned.len(), messages.len());
        for (original, retained) in messages.iter().zip(pruned.iter()) {
            assert_eq!(retained.role, original.role);
            assert_eq!(retained.tool_call_id, original.tool_call_id);
        }
    }

    #[test]
    fn placeholder_hash_is_deterministic() {
        let original = "deterministic payload";
        let first = content_hash(original);
        let second = content_hash(original);
        assert_eq!(first, second);
        assert_eq!(first.len(), 16);
    }
}
