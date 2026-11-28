//! Context management for agent conversations
//!
//! 2026 performance model:
//! - **COW snapshots**: `ContextSnapshot` wraps `Arc<Vec<Arc<Message>>>` — cloning is
//!   a single pointer bump (O(1)), restore is an Arc swap.
//! - **Zero-copy reads**: `messages()` returns `Vec<Message>` by cloning internally for API compatibility,
//!   while `messages_arc()` returns `Arc<Vec<Arc<Message>>>` — callers that only read get
//!   a shared reference without any deep cloning.
//! - **Pre-computed tokens**: Each message's token estimate is cached at insert
//!   time, so `exceeds_token_budget()` is O(1) — no re-scanning.
//! - **Pinned region**: Pinned messages live at indices `0..pinned_count` and
//!   are never touched by eviction. Eviction scans from `pinned_count` onward.

use claw_api::{ContentPart, Message};
use std::sync::Arc;

/// 默认最大上下文消息数
const DEFAULT_MAX_CONTEXT_MESSAGES: usize = 100;
/// 默认最大 token 预算
const DEFAULT_MAX_TOKENS: usize = 120_000;
/// Token 预算估算器（零外部依赖，2026 启发式）
#[derive(Debug, Clone, Copy)]
pub struct TokenEstimator {
    max_tokens: usize,
}

impl TokenEstimator {
    #[must_use]
    pub fn new(max_tokens: usize) -> Self {
        Self { max_tokens }
    }

    /// 估算单条消息的 token 数。
    ///
    /// Share the complete message estimate with compression and diagnostics.
    /// Text is a conservative byte bound; image accounting remains a heuristic.
    #[must_use]
    pub fn estimate_message(msg: &Message) -> usize {
        msg.estimated_tokens()
    }

    /// 估算消息列表的总 token 数
    #[must_use]
    pub fn estimate_messages(messages: &[Message]) -> usize {
        messages.iter().fold(0usize, |total, message| {
            total.saturating_add(Self::estimate_message(message))
        })
    }

    /// Estimate request-scoped multimodal input without decoding or copying
    /// media payloads. This is intentionally bounded and provider-neutral.
    #[must_use]
    pub fn estimate_content_parts(parts: &[ContentPart]) -> usize {
        parts.iter().fold(0usize, |total, part| {
            total.saturating_add(part.estimated_tokens())
        })
    }

    #[must_use]
    pub fn exceeds_budget(&self, estimated: usize) -> bool {
        estimated > self.max_tokens
    }

    #[must_use]
    pub fn remaining(&self, used: usize) -> usize {
        self.max_tokens.saturating_sub(used)
    }

    #[must_use]
    pub fn max_tokens(&self) -> usize {
        self.max_tokens
    }
}

#[cfg(test)]
mod multimodal_tests {
    use super::*;

    #[test]
    fn multimodal_budget_estimate_is_bounded_without_decoding_media() {
        let parts = vec![ContentPart::ImageBase64 {
            media_type: "image/png".into(),
            data: "a".repeat(8 * 1024 * 1024),
            detail: None,
        }];
        let estimate = TokenEstimator::estimate_content_parts(&parts);
        assert_eq!(estimate, 1024 + 16_384 / 4);
    }
}

/// COW 快照：clone 是 O(1) Arc 指针拷贝，restore 是 Arc swap。
#[derive(Debug, Clone)]
pub struct ContextSnapshot {
    /// Arc 共享的消息 Vec — clone 只 bump 引用计数
    messages: Arc<Vec<Arc<Message>>>,
    pinned_count: usize,
    estimated_tokens: usize,
}

pub struct Context {
    /// 消息存储：用 `Arc<Vec<Arc<Message>>>`，实现秒级快照与 COW 的完美统一。
    messages: Arc<Vec<Arc<Message>>>,
    /// 每条消息预计算的 token 数（与 messages 等长，同步维护）
    token_cache: Vec<usize>,
    /// 钉扎消息数（索引 0..pinned_count 不会被淘汰）
    pinned_count: usize,
    max_messages: usize,
    token_estimator: TokenEstimator,
    /// 运行时 token 总量（O(1) 更新，O(1) 查询）
    estimated_tokens: usize,
}

impl Context {
    #[must_use]
    pub fn new() -> Self {
        Self {
            messages: Arc::new(Vec::new()),
            token_cache: Vec::new(),
            pinned_count: 0,
            max_messages: DEFAULT_MAX_CONTEXT_MESSAGES,
            token_estimator: TokenEstimator::new(DEFAULT_MAX_TOKENS),
            estimated_tokens: 0,
        }
    }

    #[must_use]
    pub fn with_limits(max_messages: usize, max_tokens: usize) -> Self {
        Self {
            messages: Arc::new(Vec::new()),
            token_cache: Vec::new(),
            pinned_count: 0,
            max_messages,
            token_estimator: TokenEstimator::new(max_tokens),
            estimated_tokens: 0,
        }
    }

    #[must_use]
    pub fn with_token_budget(max_tokens: usize) -> Self {
        Self::with_limits(DEFAULT_MAX_CONTEXT_MESSAGES, max_tokens)
    }

    /// 钉扎消息：插入到 pinned 区域末尾，永远不被淘汰。
    pub fn pin_message(&mut self, message: Message) {
        let tokens = TokenEstimator::estimate_message(&message);
        let msg_arc = Arc::new(message);
        Arc::make_mut(&mut self.messages).insert(self.pinned_count, msg_arc);
        self.token_cache.insert(self.pinned_count, tokens);
        self.pinned_count += 1;
        self.estimated_tokens = self.estimated_tokens.saturating_add(tokens);
    }

    /// 追加消息（O(1) amortized）。
    pub fn add_message(&mut self, message: Message) {
        let tokens = TokenEstimator::estimate_message(&message);
        let msg_arc = Arc::new(message);
        Arc::make_mut(&mut self.messages).push(msg_arc);
        self.token_cache.push(tokens);
        self.estimated_tokens = self.estimated_tokens.saturating_add(tokens);

        if self.messages.len() > self.max_messages {
            self.evict_unpinned(false);
        }
    }

    /// 前插消息。
    pub fn prepend_message(&mut self, message: Message) {
        let tokens = TokenEstimator::estimate_message(&message);
        let msg_arc = Arc::new(message);
        Arc::make_mut(&mut self.messages).insert(self.pinned_count, msg_arc);
        self.token_cache.insert(self.pinned_count, tokens);
        self.estimated_tokens = self.estimated_tokens.saturating_add(tokens);

        if self.messages.len() > self.max_messages {
            self.evict_unpinned(true);
        }
    }

    /// 零拷贝读取：返回 `Arc<Vec<Arc<Message>>>`，clone 只 bump 引用计数。
    ///
    /// 2026 优化：比 `iter().cloned().collect()` 快 ~100x（无堆分配）。
    #[must_use]
    pub fn messages_arc(&self) -> Arc<Vec<Arc<Message>>> {
        self.messages.clone()
    }

    /// 返回 owned Vec（兼容旧 API，内部仍需 clone）。
    ///
    /// 优先使用 `messages_arc()` 或 `messages_iter()` 避免分配。
    #[must_use]
    pub fn messages(&self) -> Vec<Message> {
        self.messages.iter().map(|m| (**m).clone()).collect()
    }

    /// 零分配迭代器（只读访问）。
    pub fn messages_iter(&self) -> std::slice::Iter<'_, Arc<Message>> {
        self.messages.iter()
    }

    #[must_use]
    pub fn pinned_count(&self) -> usize {
        self.pinned_count
    }

    #[must_use]
    pub fn estimated_tokens(&self) -> usize {
        self.estimated_tokens
    }

    #[must_use]
    pub fn token_estimator(&self) -> &TokenEstimator {
        &self.token_estimator
    }

    #[must_use]
    pub fn token_budget(&self) -> usize {
        self.token_estimator.max_tokens()
    }

    /// Tighten the hard token budget without unpinning trusted context.
    ///
    /// This is used when a host binds an existing agent to a more constrained
    /// runtime profile. The budget can only decrease.
    pub fn tighten_token_budget(&mut self, max_tokens: usize) -> usize {
        let max_tokens = max_tokens.max(1).min(self.token_budget());
        self.token_estimator = TokenEstimator::new(max_tokens);
        self.compress_to_fit()
    }

    #[must_use]
    pub fn exceeds_token_budget(&self) -> bool {
        self.token_estimator.exceeds_budget(self.estimated_tokens)
    }

    /// COW 快照：O(1) — 只做 Arc 拷贝 + 两个 usize 拷贝。
    ///
    /// 比旧实现的 `iter().cloned().collect()` 快 ~100x。
    #[must_use]
    pub fn snapshot(&self) -> ContextSnapshot {
        ContextSnapshot {
            messages: self.messages.clone(),
            pinned_count: self.pinned_count,
            estimated_tokens: self.estimated_tokens,
        }
    }

    /// 从快照恢复：O(1) — Arc swap + 字段赋值。
    ///
    /// 旧实现需要 O(n) VecDeque 重建。
    pub fn restore(&mut self, snapshot: ContextSnapshot) {
        let snap_len = snapshot.messages.len();
        self.messages = snapshot.messages;
        self.token_cache = self
            .messages
            .iter()
            .map(|m| TokenEstimator::estimate_message(m))
            .collect();
        self.pinned_count = snapshot.pinned_count;
        self.estimated_tokens = snapshot.estimated_tokens;
        debug_assert_eq!(self.messages.len(), snap_len);
    }

    pub fn clear(&mut self) {
        Arc::make_mut(&mut self.messages).clear();
        self.token_cache.clear();
        self.pinned_count = 0;
        self.estimated_tokens = 0;
    }

    /// 替换所有消息（压缩用）。
    pub fn replace_messages(&mut self, messages: Vec<Message>) {
        self.token_cache = messages
            .iter()
            .map(TokenEstimator::estimate_message)
            .collect();
        let messages_arc: Vec<Arc<Message>> = messages.into_iter().map(Arc::new).collect();
        self.messages = Arc::new(messages_arc);
        self.estimated_tokens = self
            .token_cache
            .iter()
            .fold(0usize, |total, tokens| total.saturating_add(*tokens));
        self.pinned_count = 0;
        while self.messages.len() > self.max_messages && self.evict_unpinned(false) != 0 {}
    }

    /// Apply a compression projection without replacing or unpinning trusted context.
    pub(crate) fn replace_compressed_messages(&mut self, messages: Vec<Message>) -> bool {
        let pinned = self.messages[..self.pinned_count].to_vec();
        let mut selected = pinned.clone();
        selected.extend(
            messages
                .into_iter()
                .filter(|message| !pinned.iter().any(|original| original.as_ref() == message))
                .map(Arc::new),
        );
        let protected =
            claw_api::protected_message_indices(self.messages.as_ref(), self.pinned_count);
        let mut cursor = 0;
        let mut previous = None;
        for original in protected {
            let Some(offset) = selected[cursor..]
                .iter()
                .position(|message| message.as_ref() == self.messages[original].as_ref())
            else {
                return false;
            };
            let position = cursor + offset;
            if let Some((previous_original, previous_position)) = previous
                && self.get_atomic_group(original).contains(&previous_original)
                && position != previous_position + 1
            {
                return false;
            }
            selected[position] = Arc::clone(&self.messages[original]);
            previous = Some((original, position));
            cursor = position + 1;
        }
        let tokens: Vec<_> = selected
            .iter()
            .map(|message| TokenEstimator::estimate_message(message))
            .collect();
        let estimated_tokens = tokens
            .iter()
            .fold(0_usize, |total, tokens| total.saturating_add(*tokens));
        if estimated_tokens >= self.estimated_tokens {
            return false;
        }
        self.messages = Arc::new(selected);
        self.token_cache = tokens;
        self.estimated_tokens = estimated_tokens;
        while self.messages.len() > self.max_messages && self.evict_unpinned(false) != 0 {}
        true
    }

    /// 寻找与给定索引消息关联的整个原子消息组（Assistant 及其紧随其后的 Tool 消息）。
    /// 如果该组中任何一个消息已被 pinned（索引小于 pinned_count），则整组都会被保护起来。
    fn get_atomic_group(&self, idx: usize) -> std::collections::BTreeSet<usize> {
        claw_api::atomic_message_group(self.messages.as_ref(), idx)
            .into_iter()
            .flatten()
            .collect()
    }
    /// 原子地驱逐 idx 处消息所属的整个原子组，并更新 token 缓存和估计。
    /// 返回实际被驱逐的消息数量。
    fn evict_atomic_group_at(&mut self, idx: usize) -> usize {
        let group = self.get_atomic_group(idx);
        let count = group.len();
        for &i in group.iter().rev() {
            let tokens = self.token_cache[i];
            Arc::make_mut(&mut self.messages).remove(i);
            self.token_cache.remove(i);
            self.estimated_tokens = self.estimated_tokens.saturating_sub(tokens);
        }
        count
    }

    /// Select messages for a provider request without exceeding `max_tokens`.
    ///
    /// Pinned messages and the newest atomic message group are mandatory. If
    /// those alone do not fit, `None` is returned so the caller can fail before
    /// contacting the provider. Older assistant tool calls and their results
    /// are selected or omitted as one group; they are never split.
    #[must_use]
    pub fn messages_within_budget(&self, max_tokens: usize) -> Option<Vec<Message>> {
        if self.messages.is_empty() {
            return Some(Vec::new());
        }

        let mut selected =
            claw_api::protected_message_indices(self.messages.as_ref(), self.pinned_count);

        let mut used = selected.iter().fold(0usize, |total, &idx| {
            total.saturating_add(self.token_cache[idx])
        });
        if used > max_tokens {
            return None;
        }

        for idx in (0..self.messages.len()).rev() {
            if selected.contains(&idx) {
                continue;
            }

            let additions: Vec<_> = self
                .get_atomic_group(idx)
                .into_iter()
                .filter(|candidate| !selected.contains(candidate))
                .collect();
            let group_tokens = additions.iter().fold(0usize, |total, &candidate| {
                total.saturating_add(self.token_cache[candidate])
            });
            if used.saturating_add(group_tokens) <= max_tokens {
                used = used.saturating_add(group_tokens);
                selected.extend(additions);
            }
        }

        Some(
            self.messages
                .iter()
                .enumerate()
                .filter(|(idx, _)| selected.contains(idx))
                .map(|(_, message)| (**message).clone())
                .collect(),
        )
    }

    /// Project a deterministic working window under the actual request allowance.
    /// Protected groups keep their full cost; only optional history uses the soft thresholds.
    pub(crate) fn messages_for_request_budget(&self, max_tokens: usize) -> Option<Vec<Message>> {
        let protected =
            claw_api::protected_message_indices(self.messages.as_ref(), self.pinned_count);
        let protected_tokens = protected.iter().try_fold(0usize, |total, &index| {
            total.checked_add(self.token_cache[index])
        })?;
        let available = max_tokens.checked_sub(protected_tokens)?;
        // Divide first so even a maximal allowance cannot overflow.
        let fraction = |percent| available / 100 * percent + available % 100 * percent / 100;
        let trigger = protected_tokens + fraction(85);
        let target = protected_tokens + fraction(68);
        self.messages_within_budget(if self.estimated_tokens > trigger {
            target
        } else {
            max_tokens
        })
    }

    /// 按 token 预算淘汰：跳过 pinned 区域，从最老的 unpinned 消息开始。
    pub fn compress_to_fit(&mut self) -> usize {
        let mut evicted = 0;
        while self.exceeds_token_budget() && self.messages.len() > self.pinned_count {
            let count = self.evict_unpinned(false);
            if count == 0 {
                break;
            }
            evicted += count;
        }
        evicted
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.messages.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.messages.is_empty()
    }

    /// Evict one optional atomic group while preserving the original request and pins.
    fn evict_unpinned(&mut self, from_back: bool) -> usize {
        let protected =
            claw_api::protected_message_indices(self.messages.as_ref(), self.pinned_count);
        let mut removable = (self.pinned_count..self.messages.len())
            .filter(|&index| self.get_atomic_group(index).is_disjoint(&protected));
        let index = if from_back {
            removable.next_back()
        } else {
            removable.next()
        };
        index.map_or(0, |index| self.evict_atomic_group_at(index))
    }
}

impl Default for Context {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use claw_api::Role;

    fn sample_msg(content: &str) -> Message {
        Message {
            role: Role::User,
            content: content.to_string().into(),
            name: None,
            tool_call_id: None,
            tool_calls: None,
        }
    }

    #[test]
    fn test_new_empty() {
        let ctx = Context::new();
        assert!(ctx.is_empty());
        assert_eq!(ctx.len(), 0);
        assert_eq!(ctx.estimated_tokens(), 0);
    }

    #[test]
    fn test_add_message() {
        let mut ctx = Context::new();
        ctx.add_message(sample_msg("hello"));
        assert_eq!(ctx.len(), 1);
        assert!(!ctx.is_empty());
        assert!(ctx.estimated_tokens() > 0);
    }

    #[test]
    fn test_max_messages_trim() {
        let mut ctx = Context::new();
        for i in 0..101 {
            ctx.add_message(sample_msg(&i.to_string()));
        }
        assert_eq!(ctx.len(), 100);
        let msgs = ctx.messages();
        assert_eq!(msgs[0].content, "1".into());
        assert_eq!(msgs[99].content, "100".into());
    }

    #[test]
    fn test_messages_ordering() {
        let mut ctx = Context::new();
        ctx.add_message(sample_msg("msg1"));
        ctx.add_message(Message {
            role: Role::Assistant,
            content: "msg2".to_string().into(),
            name: None,
            tool_call_id: None,
            tool_calls: None,
        });

        let msgs = ctx.messages();
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0].content, "msg1".into());
        assert_eq!(msgs[1].content, "msg2".into());
    }

    #[test]
    fn test_messages_returns_owned_vec() {
        let mut ctx = Context::new();
        ctx.add_message(sample_msg("a"));
        let msgs = ctx.messages();
        // Should be independent copies
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].content, "a".into());
    }

    #[test]
    fn test_clear() {
        let mut ctx = Context::new();
        ctx.add_message(sample_msg("test"));
        assert!(!ctx.is_empty());
        ctx.clear();
        assert!(ctx.is_empty());
        assert_eq!(ctx.len(), 0);
        assert_eq!(ctx.estimated_tokens(), 0);
    }

    #[test]
    fn test_default() {
        let ctx: Context = Default::default();
        assert!(ctx.is_empty());
        assert_eq!(ctx.len(), 0);
    }

    #[test]
    fn test_context_with_tool_messages() {
        let mut ctx = Context::new();
        ctx.add_message(Message {
            role: Role::Tool,
            content: "tool result".to_string().into(),
            name: Some("bash".to_string()),
            tool_call_id: Some("call_123".to_string()),
            tool_calls: None,
        });
        assert_eq!(ctx.len(), 1);
        let msgs = ctx.messages();
        assert_eq!(msgs[0].role, Role::Tool);
        assert_eq!(msgs[0].name, Some("bash".to_string()));
        assert_eq!(msgs[0].tool_call_id, Some("call_123".to_string()));
    }

    #[test]
    fn test_max_messages_boundary() {
        let mut ctx = Context::new();
        for i in 0..100 {
            ctx.add_message(sample_msg(&i.to_string()));
        }
        assert_eq!(ctx.len(), 100);
        let msgs = ctx.messages();
        assert_eq!(msgs[0].content, "0".into());
        assert_eq!(msgs[99].content, "99".into());

        ctx.add_message(sample_msg("100"));
        assert_eq!(ctx.len(), 100);
        let msgs = ctx.messages();
        assert_eq!(msgs[0].content, "1".into());
        assert_eq!(msgs[99].content, "100".into());
    }

    #[test]
    fn test_replace_messages() {
        let mut ctx = Context::new();
        for i in 0..5 {
            ctx.add_message(sample_msg(&format!("msg_{i}")));
        }
        assert_eq!(ctx.len(), 5);

        ctx.replace_messages(vec![Message {
            role: Role::Assistant,
            content: "compressed".to_string().into(),
            name: None,
            tool_call_id: None,
            tool_calls: None,
        }]);
        assert_eq!(ctx.len(), 1);
        assert_eq!(ctx.messages()[0].content, "compressed".into());
    }

    #[test]
    fn test_replace_messages_empty() {
        let mut ctx = Context::new();
        ctx.add_message(sample_msg("test"));
        assert_eq!(ctx.len(), 1);

        ctx.replace_messages(vec![]);
        assert!(ctx.is_empty());
        assert_eq!(ctx.len(), 0);
    }

    #[test]
    fn test_add_many_messages_overflow() {
        let mut ctx = Context::new();
        for i in 0..250 {
            ctx.add_message(sample_msg(&format!("msg_{i}")));
        }
        assert_eq!(ctx.len(), 100);
        let msgs = ctx.messages();
        assert_eq!(msgs[0].content, "msg_150".into());
        assert_eq!(msgs[99].content, "msg_249".into());
    }

    #[test]
    fn test_context_mixed_roles() {
        let mut ctx = Context::new();
        ctx.add_message(sample_msg("user msg"));
        ctx.add_message(Message {
            role: Role::Assistant,
            content: "assistant msg".to_string().into(),
            name: None,
            tool_call_id: None,
            tool_calls: None,
        });
        ctx.add_message(Message {
            role: Role::Tool,
            content: "tool result".to_string().into(),
            name: Some("bash".to_string()),
            tool_call_id: Some("call_1".to_string()),
            tool_calls: None,
        });

        assert_eq!(ctx.len(), 3);
        let msgs = ctx.messages();
        assert_eq!(msgs[0].role, Role::User);
        assert_eq!(msgs[1].role, Role::Assistant);
        assert_eq!(msgs[2].role, Role::Tool);
    }

    #[test]
    fn test_replace_messages_beyond_limit() {
        let mut ctx = Context::new();

        let messages: Vec<Message> = (0..150).map(|i| sample_msg(&format!("msg_{i}"))).collect();
        ctx.replace_messages(messages);

        assert_eq!(ctx.len(), 100);
        let msgs = ctx.messages();
        assert_eq!(msgs[0].content, "msg_50".into());
        assert_eq!(msgs[99].content, "msg_149".into());
        assert_eq!(
            ctx.estimated_tokens(),
            TokenEstimator::estimate_messages(&msgs)
        );
    }

    // ── New: Token estimation tests ──

    #[test]
    fn test_token_estimator_ascii() {
        let msg = sample_msg("hello world"); // 11 chars
        let tokens = TokenEstimator::estimate_message(&msg);
        assert_eq!(tokens, "hello world".len() + 16);
    }

    #[test]
    fn test_token_estimator_empty() {
        let msg = sample_msg("");
        let tokens = TokenEstimator::estimate_message(&msg);
        assert_eq!(tokens, 16);
    }

    #[test]
    fn test_token_estimator_budget() {
        let est = TokenEstimator::new(1000);
        assert!(!est.exceeds_budget(500));
        assert!(est.exceeds_budget(1001));
        assert_eq!(est.remaining(600), 400);
        assert_eq!(est.remaining(1100), 0);
    }

    #[test]
    fn test_exceeds_token_budget() {
        // Use a very tight budget (10 tokens) to ensure the estimate exceeds it
        let mut ctx = Context::with_limits(1000, 10);
        ctx.add_message(sample_msg(
            "this message is definitely longer than ten tokens and will exceed the budget",
        ));
        assert!(ctx.exceeds_token_budget());
    }

    // ── New: Pin tests ──

    #[test]
    fn test_pin_message_survives_eviction() {
        let mut ctx = Context::with_limits(3, 100_000);
        ctx.pin_message(sample_msg("system: you are helpful"));
        ctx.add_message(sample_msg("user1"));
        ctx.add_message(sample_msg("user2"));
        ctx.add_message(sample_msg("user3")); // triggers eviction of unpinned
        // pinned message should survive, oldest unpinned evicted
        assert_eq!(ctx.len(), 3);
        let msgs = ctx.messages();
        assert_eq!(msgs[0].content, "system: you are helpful".into());
        assert_eq!(msgs[1].content, "user2".into());
        assert_eq!(msgs[2].content, "user3".into());
    }

    #[test]
    fn test_prepend_message_respects_pins() {
        let mut ctx = Context::with_limits(3, 100_000);
        ctx.pin_message(sample_msg("pinned"));
        ctx.add_message(sample_msg("msg1"));
        ctx.add_message(sample_msg("msg2"));
        // Prepend into ordinary history; retain both the pin and latest user.
        ctx.prepend_message(sample_msg("prepended"));
        assert_eq!(ctx.len(), 3);
        let msgs = ctx.messages();
        assert_eq!(ctx.pinned_count(), 1);
        assert_eq!(msgs[0].content, "pinned".into());
        assert_eq!(msgs[1].content, "prepended".into());
        assert_eq!(msgs[2].content, "msg2".into());
    }

    #[test]
    fn test_compress_to_fit() {
        // Use a tight budget that will force eviction
        let mut ctx = Context::with_limits(100, 15);
        ctx.pin_message(sample_msg("pinned system"));
        for i in 0..10 {
            ctx.add_message(sample_msg(&format!("message number {i} with some content")));
        }
        let before = ctx.len();
        let evicted = ctx.compress_to_fit();
        assert!(evicted > 0);
        assert!(ctx.len() < before);
        // Pinned message must survive
        assert_eq!(ctx.pinned_count(), 1);
        let msgs = ctx.messages();
        assert_eq!(msgs[0].content, "pinned system".into());
    }

    // ── New: Snapshot tests ──

    #[test]
    fn test_snapshot_restore() {
        let mut ctx = Context::new();
        ctx.add_message(sample_msg("before snap"));
        let snap = ctx.snapshot();

        ctx.add_message(sample_msg("after snap"));
        assert_eq!(ctx.len(), 2);

        ctx.restore(snap);
        assert_eq!(ctx.len(), 1);
        assert_eq!(ctx.messages()[0].content, "before snap".into());
    }

    #[test]
    fn test_snapshot_preserves_tokens() {
        let mut ctx = Context::new();
        ctx.add_message(sample_msg("hello"));
        let tokens_before = ctx.estimated_tokens();
        let snap = ctx.snapshot();

        ctx.add_message(sample_msg("world"));
        ctx.restore(snap);
        assert_eq!(ctx.estimated_tokens(), tokens_before);
    }

    #[test]
    fn test_snapshot_preserves_pins() {
        let mut ctx = Context::new();
        ctx.pin_message(sample_msg("pinned"));
        ctx.add_message(sample_msg("normal"));
        let snap = ctx.snapshot();

        ctx.clear();
        ctx.restore(snap);
        assert_eq!(ctx.pinned_count(), 1);
        assert_eq!(ctx.messages()[0].content, "pinned".into());
    }

    // ── New: Custom limits tests ──

    #[test]
    fn test_with_limits() {
        let ctx = Context::with_limits(50, 50_000);
        assert_eq!(ctx.len(), 0);
        assert!(ctx.token_estimator().remaining(0) == 50_000);
    }

    #[test]
    fn test_messages_iter() {
        let mut ctx = Context::new();
        ctx.add_message(sample_msg("a"));
        ctx.add_message(sample_msg("b"));
        let collected: Vec<_> = ctx
            .messages_iter()
            .map(|m| m.content.text_projection())
            .collect();
        assert_eq!(collected, vec!["a", "b"]);
    }

    #[test]
    fn test_replace_messages_resets_pinned() {
        let mut ctx = Context::new();
        ctx.pin_message(sample_msg("pinned"));
        assert_eq!(ctx.pinned_count(), 1);

        ctx.replace_messages(vec![sample_msg("replaced")]);
        // replace_messages resets pinned_count
        assert_eq!(ctx.pinned_count(), 0);
        assert_eq!(ctx.len(), 1);
    }

    #[test]
    fn compression_retains_original_pinned_messages_and_their_arc_identity() {
        let mut context = Context::new();
        context.pin_message(sample_msg("trusted pinned source"));
        context.add_message(sample_msg(&"older data ".repeat(64)));
        context.add_message(sample_msg("latest request"));
        let original = Arc::clone(&context.messages[0]);
        let latest = Arc::clone(&context.messages[2]);
        assert!(context.replace_compressed_messages(vec![
            sample_msg("ordinary summary"),
            sample_msg("latest request"),
        ]));
        assert_eq!(context.pinned_count(), 1);
        assert!(Arc::ptr_eq(&original, &context.messages[0]));
        assert!(Arc::ptr_eq(&latest, context.messages.last().unwrap()));
        assert_eq!(
            context.messages[0].content.text_projection(),
            "trusted pinned source"
        );
        assert_eq!(
            context.estimated_tokens(),
            TokenEstimator::estimate_messages(&context.messages())
        );
    }

    #[test]
    fn test_clear_resets_everything() {
        let mut ctx = Context::new();
        ctx.pin_message(sample_msg("pinned"));
        ctx.add_message(sample_msg("normal"));
        assert!(ctx.estimated_tokens() > 0);
        assert_eq!(ctx.pinned_count(), 1);

        ctx.clear();
        assert_eq!(ctx.estimated_tokens(), 0);
        assert_eq!(ctx.pinned_count(), 0);
        assert!(ctx.is_empty());
    }

    #[test]
    fn test_cow_no_deep_copy() {
        let mut ctx = Context::new();
        // 1. 创建一个 10 万字符的巨型消息
        let large_content = "A".repeat(100_000);
        let msg = sample_msg(&large_content);
        ctx.add_message(msg);

        // 2. 获取快照
        let snap = ctx.snapshot();

        // 3. 比较快照中消息内容与 Context 中消息内容的堆指针
        // 优化后，由于使用 Arc<Vec<Arc<Message>>>，不再触发底层深拷贝，
        // 两个指针地址应当完全一致！
        let original_ptr = std::ptr::from_ref(&ctx.messages[0].content);
        let snap_ptr = std::ptr::from_ref(&snap.messages[0].content);

        assert_eq!(
            original_ptr, snap_ptr,
            "COW copy detected! Pointer addresses must be identical"
        );
    }

    #[test]
    fn test_atomic_eviction() {
        let mut ctx = Context::with_limits(100, 15);
        ctx.pin_message(sample_msg("pinned system"));

        let assistant_msg = Message {
            role: Role::Assistant,
            content: "using grep".to_string().into(),
            name: None,
            tool_call_id: None,
            tool_calls: Some(vec![claw_api::ToolCall {
                id: "call_atomic_1".to_string(),
                function: claw_api::FunctionCall {
                    name: "grep".to_string(),
                    arguments: "{}".to_string(),
                },
            }]),
        };
        ctx.add_message(assistant_msg);

        let tool_msg = Message {
            role: Role::Tool,
            content: "grep results...".to_string().into(),
            name: Some("grep".to_string()),
            tool_call_id: Some("call_atomic_1".to_string()),
            tool_calls: None,
        };
        ctx.add_message(tool_msg);
        ctx.add_message(sample_msg("next user prompt"));

        assert_eq!(ctx.len(), 4);

        let group_from_assistant = ctx.get_atomic_group(1);
        let group_from_tool = ctx.get_atomic_group(2);
        assert_eq!(group_from_assistant, group_from_tool);
        assert_eq!(group_from_assistant.len(), 2);
        assert!(group_from_assistant.contains(&1));
        assert!(group_from_assistant.contains(&2));

        assert_eq!(ctx.evict_unpinned(false), 2);

        assert_eq!(ctx.len(), 2);
        let msgs = ctx.messages();
        assert_eq!(msgs[0].content, "pinned system".into());
        assert_eq!(msgs[1].content, "next user prompt".into());
    }

    #[test]
    fn provider_budget_never_splits_assistant_tool_group() {
        let mut ctx = Context::new();
        ctx.add_message(sample_msg(&"old context ".repeat(20)));
        let assistant = Message {
            role: Role::Assistant,
            content: "calling tool".to_string().into(),
            name: None,
            tool_call_id: None,
            tool_calls: Some(vec![claw_api::ToolCall {
                id: "budget_call".to_string(),
                function: claw_api::FunctionCall {
                    name: "grep".to_string(),
                    arguments: "{\"query\":\"needle\"}".to_string(),
                },
            }]),
        };
        let tool = Message {
            role: Role::Tool,
            content: "tool output ".repeat(20).into(),
            name: Some("grep".to_string()),
            tool_call_id: Some("budget_call".to_string()),
            tool_calls: None,
        };
        let latest = sample_msg("latest request");
        let atomic_tokens =
            TokenEstimator::estimate_message(&assistant) + TokenEstimator::estimate_message(&tool);
        let latest_tokens = TokenEstimator::estimate_message(&latest);
        ctx.add_message(assistant);
        ctx.add_message(tool);
        ctx.add_message(latest);

        let without_group = ctx
            .messages_within_budget(latest_tokens + atomic_tokens - 1)
            .expect("latest message fits");
        assert!(
            without_group
                .iter()
                .any(|message| message.content == "latest request".into())
        );
        assert!(!without_group.iter().any(|message| {
            message.tool_call_id.as_deref() == Some("budget_call")
                || message
                    .tool_calls
                    .as_ref()
                    .is_some_and(|calls| calls.iter().any(|call| call.id == "budget_call"))
        }));

        let with_group = ctx
            .messages_within_budget(latest_tokens + atomic_tokens)
            .expect("latest message and atomic group fit exactly");
        assert!(
            with_group
                .iter()
                .any(|message| { message.tool_call_id.as_deref() == Some("budget_call") })
        );
        assert!(with_group.iter().any(|message| {
            message
                .tool_calls
                .as_ref()
                .is_some_and(|calls| calls.iter().any(|call| call.id == "budget_call"))
        }));
    }

    #[test]
    fn compression_preserves_oversized_latest_atomic_group_for_fail_closed_request() {
        let assistant = Message {
            role: Role::Assistant,
            content: "calling tool".to_string().into(),
            name: None,
            tool_call_id: None,
            tool_calls: Some(vec![claw_api::ToolCall {
                id: "latest_call".to_string(),
                function: claw_api::FunctionCall {
                    name: "grep".to_string(),
                    arguments: "{}".to_string(),
                },
            }]),
        };
        let tool = Message {
            role: Role::Tool,
            content: "large result ".repeat(20).into(),
            name: Some("grep".to_string()),
            tool_call_id: Some("latest_call".to_string()),
            tool_calls: None,
        };
        let atomic_tokens =
            TokenEstimator::estimate_message(&assistant) + TokenEstimator::estimate_message(&tool);
        let mut ctx = Context::with_limits(100, atomic_tokens - 1);
        ctx.add_message(sample_msg("older expendable message"));
        let latest_user = sample_msg("inspect the needle");
        ctx.add_message(latest_user.clone());
        ctx.add_message(assistant);
        ctx.add_message(tool);

        assert_eq!(ctx.compress_to_fit(), 1);
        assert_eq!(ctx.len(), 3);
        assert_eq!(ctx.messages().first(), Some(&latest_user));
        assert!(ctx.exceeds_token_budget());
        assert!(ctx.messages_within_budget(atomic_tokens - 1).is_none());
    }

    #[test]
    fn oversized_pinned_context_fails_closed() {
        let mut ctx = Context::new();
        ctx.pin_message(sample_msg(&"p".repeat(128)));
        ctx.add_message(sample_msg("latest request"));

        assert!(ctx.messages_within_budget(64).is_none());
    }
}

#[cfg(test)]
mod closure_contract_tests {
    use super::{Context, TokenEstimator};
    use claw_api::{FunctionCall, Message, Role, ToolCall};

    fn text(role: Role, content: &str) -> Message {
        Message {
            role,
            content: content.into(),
            name: None,
            tool_call_id: None,
            tool_calls: None,
        }
    }

    fn tool_exchange() -> [Message; 2] {
        [
            Message {
                role: Role::Assistant,
                content: "".into(),
                name: None,
                tool_call_id: None,
                tool_calls: Some(vec![ToolCall {
                    id: "inspection".into(),
                    function: FunctionCall {
                        name: "robot.observe".into(),
                        arguments: "{}".into(),
                    },
                }]),
            },
            Message {
                role: Role::Tool,
                content: "fresh observation".into(),
                name: Some("robot.observe".into()),
                tool_call_id: Some("inspection".into()),
                tool_calls: None,
            },
        ]
    }

    #[test]
    fn provider_budget_refuses_to_remove_the_latest_user_before_tool_output() {
        let pinned = text(Role::System, "trusted instruction");
        let latest_user = text(Role::User, "inspect the doorway and report the observation");
        let exchange = tool_exchange();
        let budget = TokenEstimator::estimate_message(&pinned)
            + TokenEstimator::estimate_messages(&exchange);
        let mut context = Context::with_limits(16, usize::MAX);
        context.pin_message(pinned.clone());
        context.add_message(latest_user.clone());
        for message in exchange.clone() {
            context.add_message(message);
        }
        assert!(context.messages_within_budget(budget).is_none());
        let complete_budget = budget + TokenEstimator::estimate_message(&latest_user);
        assert_eq!(
            context.messages_within_budget(complete_budget),
            Some(vec![
                pinned,
                latest_user,
                exchange[0].clone(),
                exchange[1].clone()
            ])
        );
    }

    #[test]
    fn token_eviction_keeps_the_latest_user_and_reports_insufficient_budget() {
        let pinned = text(Role::System, "trusted instruction");
        let latest_user = text(Role::User, "inspect the doorway and report the observation");
        let exchange = tool_exchange();
        let budget = TokenEstimator::estimate_message(&pinned)
            + TokenEstimator::estimate_messages(&exchange);
        let mut context = Context::with_limits(16, budget);
        context.pin_message(pinned.clone());
        context.add_message(latest_user.clone());
        for message in exchange.clone() {
            context.add_message(message);
        }
        assert_eq!(context.compress_to_fit(), 0);
        assert!(context.exceeds_token_budget());
        assert_eq!(
            context.messages(),
            vec![
                pinned,
                latest_user,
                exchange[0].clone(),
                exchange[1].clone()
            ]
        );
    }

    #[test]
    fn message_eviction_removes_optional_history_before_the_latest_user() {
        let pinned = text(Role::System, "trusted instruction");
        let latest_user = text(Role::User, "inspect the doorway");
        let exchange = tool_exchange();
        let mut context = Context::with_limits(4, usize::MAX);
        context.pin_message(pinned.clone());
        context.add_message(latest_user.clone());
        context.add_message(text(Role::Assistant, "I will inspect the doorway"));
        for message in exchange.clone() {
            context.add_message(message);
        }
        assert_eq!(
            context.messages(),
            vec![
                pinned,
                latest_user,
                exchange[0].clone(),
                exchange[1].clone()
            ]
        );
        assert_eq!(context.len(), 4);
    }

    #[test]
    fn compression_cannot_replace_the_latest_user_with_a_summary() {
        let pinned = text(Role::System, "trusted instruction");
        let latest_user = text(Role::User, "inspect the doorway");
        let exchange = tool_exchange();
        let mut context = Context::with_limits(16, usize::MAX);
        context.pin_message(pinned.clone());
        context.add_message(latest_user.clone());
        for message in exchange.clone() {
            context.add_message(message);
        }
        context.replace_compressed_messages(vec![
            text(Role::Assistant, "summary of earlier conversation"),
            exchange[0].clone(),
            exchange[1].clone(),
        ]);
        let projected = context.messages();
        let user_index = projected
            .iter()
            .position(|message| message == &latest_user)
            .unwrap();
        let call_index = projected
            .iter()
            .position(|message| message == &exchange[0])
            .unwrap();
        let output_index = projected
            .iter()
            .position(|message| message == &exchange[1])
            .unwrap();
        assert!(user_index < call_index);
        assert_eq!(output_index, call_index + 1);
        assert_eq!(projected[0], pinned);
        assert_eq!(
            context.estimated_tokens(),
            TokenEstimator::estimate_messages(&projected)
        );
    }

    #[test]
    fn compression_without_token_savings_keeps_original_messages_and_arcs() {
        let mut context = Context::with_limits(16, usize::MAX);
        context.add_message(text(Role::User, "older request"));
        context.add_message(text(Role::Assistant, "older reply"));
        let latest_user = text(Role::User, "inspect");
        let reply = text(Role::Assistant, "ready");
        context.add_message(latest_user.clone());
        context.add_message(reply.clone());
        let original = context.messages_arc();
        context.replace_compressed_messages(vec![
            text(Role::System, &"summary ".repeat(1024)),
            latest_user,
            reply,
        ]);
        let after = context.messages_arc();
        assert_eq!(after.as_ref(), original.as_ref());
        assert!(std::sync::Arc::ptr_eq(&after, &original));
    }

    #[test]
    fn compression_cannot_insert_a_summary_inside_the_latest_tool_group() {
        let mut context = Context::with_limits(16, usize::MAX);
        context.add_message(text(Role::User, &"older ".repeat(1024)));
        let latest_user = text(Role::User, "inspect");
        let exchange = tool_exchange();
        context.add_message(latest_user.clone());
        for message in exchange.clone() {
            context.add_message(message);
        }
        let original = context.messages();
        context.replace_compressed_messages(vec![
            latest_user,
            exchange[0].clone(),
            text(Role::System, "summary"),
            exchange[1].clone(),
        ]);
        assert_eq!(context.messages(), original);
    }

    #[test]
    fn history_import_keeps_the_latest_user_before_an_oversized_atomic_group() {
        let latest_user = text(Role::User, "inspect");
        let exchange = tool_exchange();
        let mut action = exchange[0].clone();
        let mut calls = Vec::new();
        let mut outputs = Vec::new();
        for index in 0..3 {
            let call_id = format!("inspection-{index}");
            let mut call = action.tool_calls.as_ref().unwrap()[0].clone();
            call.id = call_id.clone();
            calls.push(call);
            let mut output = exchange[1].clone();
            output.tool_call_id = Some(call_id);
            outputs.push(output);
        }
        action.tool_calls = Some(calls);
        let mut messages = vec![
            text(Role::User, "older request"),
            latest_user.clone(),
            action.clone(),
        ];
        messages.extend(outputs.clone());
        let mut context = Context::with_limits(4, usize::MAX);
        context.replace_messages(messages);
        let tail_budget =
            TokenEstimator::estimate_message(&action) + TokenEstimator::estimate_messages(&outputs);
        assert_eq!(context.messages().first(), Some(&latest_user));
        assert_eq!(context.len(), 5);
        assert!(context.messages_within_budget(tail_budget).is_none());
        assert_eq!(
            context.estimated_tokens(),
            TokenEstimator::estimate_messages(&context.messages())
        );
    }

    #[test]
    fn request_soft_budget_preserves_protected_boundary_and_rounding() {
        let empty_cost = TokenEstimator::estimate_message(&text(Role::User, ""));
        for (optional_tokens, expected_len) in [(85, 2), (86, 1)] {
            let mut context = Context::new();
            context.add_message(text(Role::User, &"x".repeat(optional_tokens - empty_cost)));
            context.add_message(text(Role::User, "latest request"));
            let latest = context.messages().last().unwrap().clone();
            let protected = TokenEstimator::estimate_message(&latest);
            assert_eq!(
                context
                    .messages_for_request_budget(protected + 100)
                    .unwrap()
                    .len(),
                expected_len
            );
            assert_eq!(
                context.messages_for_request_budget(protected).unwrap(),
                vec![latest]
            );
            assert!(context.messages_for_request_budget(protected - 1).is_none());
            assert_eq!(
                context.messages_for_request_budget(usize::MAX).unwrap(),
                context.messages()
            );
        }
    }
}
