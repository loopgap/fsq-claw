//! Agent context compression: deterministic tool-output pruning over the
//! working projection, followed by hard-budget eviction.

use tracing::info;

use super::Agent;
use claw_memory::compression::prune_old_tool_outputs;

impl Agent {
    /// Project the working context for a provider request.
    ///
    /// Older tool outputs are replaced by bounded placeholders that keep the
    /// original byte count and a SHA-256 pointer; pinned messages, the latest
    /// original request and the trailing atomic group are preserved, and atomic
    /// groups are never split. The durable run history is not deleted here.
    /// After the projection, the oldest unpinned groups are evicted until the
    /// hard token budget holds.
    pub fn maybe_compress(&mut self) -> bool {
        let mut changed = false;

        let messages = self.context.messages();
        let pruned = prune_old_tool_outputs(&messages, &self.compression);
        if self.context.replace_compressed_messages(pruned) {
            info!(
                "Pruning tool outputs: {} -> {} messages",
                messages.len(),
                self.context.len()
            );
            changed = true;
        }

        let before = self.context.estimated_tokens();
        if self.compress_for_provider().is_ok() && self.context.estimated_tokens() < before {
            changed = true;
        }

        let evicted = self.context.compress_to_fit();
        if evicted > 0 {
            info!("Token budget eviction: {} messages removed", evicted);
            changed = true;
        }
        changed
    }
}
