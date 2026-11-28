//! Agent context compression

use tracing::info;

use super::Agent;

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
            let before = self.context.estimated_tokens();
            if self.compress_for_provider().is_ok() {
                changed = self.context.estimated_tokens() < before;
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
