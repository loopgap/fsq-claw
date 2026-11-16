//! In-process per-thread task version clock.
//!
//! Every fresh (non-replay) request claim increments the volatile version of
//! its thread, so a decision made earlier in the thread — such as a skill
//! model call — can detect that a newer request claimed the same thread
//! before its result is consumed. The counter is deliberately volatile: it
//! never touches the database or any schema, and a restart simply starts at
//! zero again, which is safe because a restart also invalidates every
//! in-flight decision that could compare against it.

use std::collections::HashMap;
use std::sync::Mutex;

/// Volatile per-thread version counter shared by the facade's request claim
/// path and the agent's skill model-call wrapper.
#[derive(Default)]
pub(crate) struct TaskVersionClock {
    versions: Mutex<HashMap<String, u64>>,
}

impl TaskVersionClock {
    /// Record one fresh request claim and return the thread's new version.
    pub(crate) fn bump(&self, thread_id: &str) -> u64 {
        let mut versions = self
            .versions
            .lock()
            .expect("task version clock mutex poisoned");
        let next = versions.entry(thread_id.to_string()).or_insert(0);
        *next = next.wrapping_add(1);
        *next
    }

    /// Read the thread's current version; a thread with no claims reads 0.
    pub(crate) fn current(&self, thread_id: &str) -> u64 {
        self.versions
            .lock()
            .expect("task version clock mutex poisoned")
            .get(thread_id)
            .copied()
            .unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bump_returns_monotonic_versions_per_thread_and_reads_zero_for_unknown() {
        let clock = TaskVersionClock::default();
        assert_eq!(clock.current("thread-a"), 0);
        assert_eq!(clock.bump("thread-a"), 1);
        assert_eq!(clock.bump("thread-a"), 2);
        assert_eq!(clock.current("thread-a"), 2);
        assert_eq!(clock.bump("thread-b"), 1, "threads count independently");
        assert_eq!(clock.current("thread-a"), 2);
    }
}
