//! Channel trait for communication interfaces

use crate::error::Result;
use async_trait::async_trait;

/// Trait for communication channels
#[async_trait]
pub trait Channel: Send + Sync {
    /// Get the channel name
    fn name(&self) -> &'static str;

    /// Start listening for messages
    async fn start(&self) -> Result<()>;

    /// Stop the channel
    async fn stop(&self) -> Result<()>;

    /// Send a message to the channel
    async fn send(&self, message: &str) -> Result<()>;

    /// Check if the channel is active
    fn is_active(&self) -> bool;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::Result;
    use async_trait::async_trait;

    struct MockChannel {
        channel_name: &'static str,
        active: std::sync::atomic::AtomicBool,
    }

    impl MockChannel {
        fn new(name: &'static str) -> Self {
            Self {
                channel_name: name,
                active: std::sync::atomic::AtomicBool::new(false),
            }
        }
    }

    #[async_trait]
    impl Channel for MockChannel {
        fn name(&self) -> &'static str {
            self.channel_name
        }
        async fn start(&self) -> Result<()> {
            self.active.store(true, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        }
        async fn stop(&self) -> Result<()> {
            self.active
                .store(false, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        }
        async fn send(&self, _message: &str) -> Result<()> {
            Ok(())
        }
        fn is_active(&self) -> bool {
            self.active.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    #[test]
    fn test_channel_name() {
        let ch = MockChannel::new("telegram");
        assert_eq!(ch.name(), "telegram");
    }

    #[test]
    fn test_channel_initially_inactive() {
        let ch = MockChannel::new("test");
        assert!(!ch.is_active());
    }

    #[tokio::test]
    async fn test_channel_start_stop() {
        let ch = MockChannel::new("test");
        ch.start().await.unwrap();
        assert!(ch.is_active());
        ch.stop().await.unwrap();
        assert!(!ch.is_active());
    }

    #[tokio::test]
    async fn test_channel_send() {
        let ch = MockChannel::new("test");
        assert!(ch.send("hello").await.is_ok());
    }
}
