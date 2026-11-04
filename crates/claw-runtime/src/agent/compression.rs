//! Agent context compression

use tracing::info;

use super::Agent;
use crate::intelligence::{AdaptiveCompressionPolicy, ModelCapabilities};

impl Agent {
    /// Maybe compress the conversation context if compressor is configured.
    ///
    /// Respects pinned messages: the compressor operates on the full message
    /// list, but `replace_messages` preserves any messages that were pinned
    /// before compression. After replacement, pinned status is reset, so the
    /// caller should re-pin if needed (this is handled by `recall_memories`
    /// being called before each iteration).
    pub fn maybe_compress(&mut self) -> bool {
        let mut changed = false;
        if let Some(compressor) = &self.compressor {
            let messages = self.context.messages();
            let compressed = compressor.compress(&messages);
            if compressed.len() < messages.len() {
                info!(
                    "Compressing context: {} -> {} messages",
                    messages.len(),
                    compressed.len()
                );
                self.context.replace_messages(compressed);
                changed = true;
            }
        } else {
            // Agents without an explicitly configured compressor still get a
            // bounded, deterministic fallback. This avoids silently relying
            // on eviction alone when a small model approaches its window.
            let capabilities = ModelCapabilities::for_runtime(
                self.context.token_budget(),
                self.config.max_tokens as usize,
                self.config.embedded,
            );
            let policy = AdaptiveCompressionPolicy::for_runtime(capabilities);
            if self.context.estimated_tokens() > policy.trigger_tokens {
                let messages = self.context.messages();
                let compressed =
                    claw_memory::compression::Compressor::new(policy.config).compress(&messages);
                if compressed.len() < messages.len() {
                    info!(
                        "Adaptive compression: {} -> {} messages",
                        messages.len(),
                        compressed.len()
                    );
                    self.context.replace_messages(compressed);
                    changed = true;
                }
            }
        }

        // Token-aware eviction: drop oldest unpinned messages if over budget
        let evicted = self.context.compress_to_fit();
        if evicted > 0 {
            info!("Token budget eviction: {} messages removed", evicted);
            changed = true;
        }
        changed
    }
}
