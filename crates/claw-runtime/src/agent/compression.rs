//! Agent context compression

use tracing::info;

use super::Agent;
use crate::intelligence::{AdaptiveCompressionPolicy, ModelCapabilities};

impl Agent {
    /// Maybe compress the conversation context if compressor is configured.
    ///
    /// Preserves the original pinned messages and their identity while replacing ordinary context.
    pub fn maybe_compress(&mut self) -> bool {
        let mut changed = false;
        if let Some(compressor) = &self.compressor {
            let messages = self.context.messages();
            let compressed = compressor.compress(&messages);
            if self.context.replace_compressed_messages(compressed) {
                info!(
                    "Compressing context: {} -> {} messages",
                    messages.len(),
                    self.context.len()
                );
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
                if self.context.replace_compressed_messages(compressed) {
                    info!(
                        "Adaptive compression: {} -> {} messages",
                        messages.len(),
                        self.context.len()
                    );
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
