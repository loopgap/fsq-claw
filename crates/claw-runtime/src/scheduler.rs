//! Task scheduler for agent operations with backpressure support
//!
//! **Legacy/experimental compatibility API.** Production request admission is
//! owned by `RuntimeFacade` and its durable run semaphore; this queue is not a
//! second execution path.

use claw_api::error::ClawError;
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::{Mutex, OwnedSemaphorePermit, Semaphore};

/// Default maximum number of tasks that can be queued
const DEFAULT_CAPACITY: usize = 1024;
/// Task type
pub enum Task {
    /// Chat completion task
    Chat(String),
    /// Tool execution task
    Tool(String, serde_json::Value),
    /// Memory operation task
    Memory(String),
}

/// Task scheduler with backpressure support.
///
/// All fields are `Arc`-wrapped so cloning is O(1) and shares the same
/// underlying queue/semaphore across all handles.
#[derive(Clone)]
pub struct Scheduler {
    queue: Arc<Mutex<VecDeque<(Task, OwnedSemaphorePermit)>>>,
    semaphore: Arc<Semaphore>,
    capacity: usize,
    closed: Arc<AtomicBool>,
}
impl Scheduler {
    /// Create a new scheduler with default capacity (1024)
    #[must_use]
    pub fn new() -> Self {
        Self::with_capacity(DEFAULT_CAPACITY)
    }

    /// Create a new scheduler with the specified capacity
    #[must_use]
    pub fn with_capacity(capacity: usize) -> Self {
        let capacity = capacity.max(1);
        Self {
            queue: Arc::new(Mutex::new(VecDeque::new())),
            semaphore: Arc::new(Semaphore::new(capacity)),
            capacity,
            closed: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Add a task to the queue.
    ///
    /// Blocks until capacity is available (backpressure).
    ///
    /// # Errors
    ///
    /// Returns `ClawError::Scheduler` if the scheduler has been shut down.
    pub async fn enqueue(&self, task: Task) -> Result<(), ClawError> {
        if self.closed.load(Ordering::Acquire) {
            return Err(ClawError::Scheduler("Scheduler shut down".into()));
        }
        let permit = self
            .semaphore
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| ClawError::Scheduler("Scheduler shut down".into()))?;
        let mut queue = self.queue.lock().await;
        if self.closed.load(Ordering::Acquire) {
            return Err(ClawError::Scheduler("Scheduler shut down".into()));
        }
        queue.push_back((task, permit));
        Ok(())
    }

    /// Get the next task from the queue.
    ///
    /// Releases the semaphore permit, freeing capacity for enqueuers.
    pub async fn dequeue(&self) -> Option<Task> {
        let mut queue = self.queue.lock().await;
        queue.pop_front().map(|(task, _permit)| {
            // _permit is dropped here, releasing the semaphore permit
            task
        })
    }

    /// Get the queue size
    pub async fn size(&self) -> usize {
        let queue = self.queue.lock().await;
        queue.len()
    }

    /// Check if the queue is empty
    pub async fn is_empty(&self) -> bool {
        let queue = self.queue.lock().await;
        queue.is_empty()
    }

    /// Get the maximum capacity
    #[must_use]
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// 关闭调度器：设置关闭标志，关闭信号量，清空队列，唤醒所有等待者。
    ///
    /// 关闭后 `enqueue` 将返回错误，`dequeue` 将返回 `None`。
    pub async fn shutdown(&self) {
        self.closed.store(true, Ordering::Release);
        // 关闭信号量，唤醒所有阻塞在 acquire_owned() 上的调用者
        self.semaphore.close();
        let mut queue = self.queue.lock().await;
        // 清空队列，drop 所有 OwnedSemaphorePermit 以释放信号量
        queue.clear();
    }

    /// 检查调度器是否已关闭
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }
}

impl Default for Scheduler {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_new_empty() {
        let scheduler = Scheduler::new();
        assert!(scheduler.is_empty().await);
        assert_eq!(scheduler.size().await, 0);
    }

    #[tokio::test]
    async fn test_enqueue_dequeue_fifo() {
        let scheduler = Scheduler::new();
        scheduler
            .enqueue(Task::Chat("first".to_string()))
            .await
            .unwrap();
        scheduler
            .enqueue(Task::Chat("second".to_string()))
            .await
            .unwrap();

        let task1 = scheduler.dequeue().await;
        assert!(matches!(task1, Some(Task::Chat(msg)) if msg == "first"));

        let task2 = scheduler.dequeue().await;
        assert!(matches!(task2, Some(Task::Chat(msg)) if msg == "second"));

        assert!(scheduler.dequeue().await.is_none());
    }

    #[tokio::test]
    async fn test_size_tracking() {
        let scheduler = Scheduler::new();
        assert_eq!(scheduler.size().await, 0);

        scheduler
            .enqueue(Task::Chat("a".to_string()))
            .await
            .unwrap();
        scheduler
            .enqueue(Task::Chat("b".to_string()))
            .await
            .unwrap();
        scheduler
            .enqueue(Task::Chat("c".to_string()))
            .await
            .unwrap();
        assert_eq!(scheduler.size().await, 3);

        scheduler.dequeue().await;
        assert_eq!(scheduler.size().await, 2);
    }

    #[tokio::test]
    async fn test_is_empty() {
        let scheduler = Scheduler::new();
        assert!(scheduler.is_empty().await);

        scheduler
            .enqueue(Task::Chat("test".to_string()))
            .await
            .unwrap();
        assert!(!scheduler.is_empty().await);

        scheduler.dequeue().await;
        assert!(scheduler.is_empty().await);
    }

    #[test]
    fn test_task_variants() {
        let chat = Task::Chat("hello".to_string());
        let tool = Task::Tool("bash".to_string(), serde_json::json!({"cmd": "ls"}));
        let memory = Task::Memory("store".to_string());

        assert!(matches!(chat, Task::Chat(_)));
        assert!(matches!(tool, Task::Tool(_, _)));
        assert!(matches!(memory, Task::Memory(_)));
    }

    #[tokio::test]
    async fn test_default() {
        let scheduler: Scheduler = Default::default();
        assert!(scheduler.is_empty().await);
    }

    #[tokio::test]
    async fn test_dequeue_empty() {
        let scheduler = Scheduler::new();
        assert!(scheduler.is_empty().await);
        let task = scheduler.dequeue().await;
        assert!(task.is_none());
    }

    #[tokio::test]
    async fn test_multiple_task_types() {
        let scheduler = Scheduler::new();

        scheduler
            .enqueue(Task::Chat("chat msg".to_string()))
            .await
            .unwrap();
        scheduler
            .enqueue(Task::Tool(
                "bash".to_string(),
                serde_json::json!({"cmd": "ls"}),
            ))
            .await
            .unwrap();
        scheduler
            .enqueue(Task::Memory("store".to_string()))
            .await
            .unwrap();

        assert_eq!(scheduler.size().await, 3);

        let task1 = scheduler.dequeue().await;
        assert!(matches!(task1, Some(Task::Chat(msg)) if msg == "chat msg"));

        let task2 = scheduler.dequeue().await;
        assert!(matches!(task2, Some(Task::Tool(name, _)) if name == "bash"));

        let task3 = scheduler.dequeue().await;
        assert!(matches!(task3, Some(Task::Memory(msg)) if msg == "store"));

        assert!(scheduler.is_empty().await);
    }

    #[tokio::test]
    async fn test_concurrent_enqueue_dequeue() {
        let scheduler = Arc::new(Scheduler::new());
        let mut handles = Vec::new();

        // Spawn 10 tasks that enqueue
        for i in 0..10 {
            let scheduler = scheduler.clone();
            handles.push(tokio::spawn(async move {
                scheduler
                    .enqueue(Task::Chat(format!("msg_{}", i)))
                    .await
                    .unwrap();
            }));
        }

        // Wait for all enqueues
        for handle in handles {
            handle.await.unwrap();
        }

        assert_eq!(scheduler.size().await, 10);

        // Dequeue all and verify count
        let mut count = 0;
        while scheduler.dequeue().await.is_some() {
            count += 1;
        }
        assert_eq!(count, 10);
        assert!(scheduler.is_empty().await);
    }

    #[tokio::test]
    async fn test_scheduler_clone() {
        // Arc<Mutex> 共享验证：克隆 Scheduler 共享同一底层队列
        let scheduler = Scheduler::new();
        scheduler
            .enqueue(Task::Chat("shared".to_string()))
            .await
            .unwrap();
        assert_eq!(scheduler.size().await, 1);

        // 手动通过 Arc::clone 模拟跨任务共享
        let queue_ref = Arc::clone(&scheduler.queue);
        let semaphore_ref = Arc::clone(&scheduler.semaphore);
        let scheduler2 = Scheduler {
            queue: queue_ref,
            semaphore: semaphore_ref,
            capacity: scheduler.capacity,
            closed: Arc::clone(&scheduler.closed),
        };

        // 通过 scheduler2 dequeue 应该能取出 scheduler1 入队的任务
        let task = scheduler2.dequeue().await;
        assert!(matches!(task, Some(Task::Chat(msg)) if msg == "shared"));

        // scheduler1 的 size 也应变为 0
        assert_eq!(scheduler.size().await, 0);
        assert!(scheduler.is_empty().await);

        // 反向操作：通过 scheduler2 入队，scheduler1 出队
        scheduler2
            .enqueue(Task::Memory("reverse".to_string()))
            .await
            .unwrap();
        let task = scheduler.dequeue().await;
        assert!(matches!(task, Some(Task::Memory(msg)) if msg == "reverse"));
    }

    #[tokio::test]
    async fn test_concurrent_mixed_operations() {
        let scheduler = Arc::new(Scheduler::new());
        let mut handles = Vec::new();

        // Spawn enqueue tasks
        for i in 0..5 {
            let scheduler = scheduler.clone();
            handles.push(tokio::spawn(async move {
                scheduler
                    .enqueue(Task::Chat(format!("msg_{}", i)))
                    .await
                    .unwrap();
            }));
        }

        // Spawn dequeue tasks (some will return None)
        for _ in 0..3 {
            let scheduler = scheduler.clone();
            handles.push(tokio::spawn(async move {
                // Small delay to let enqueues happen first
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                scheduler.dequeue().await;
            }));
        }

        // Spawn size check tasks
        for _ in 0..2 {
            let scheduler = scheduler.clone();
            handles.push(tokio::spawn(async move {
                let _size = scheduler.size().await;
                let _empty = scheduler.is_empty().await;
            }));
        }

        for handle in handles {
            handle.await.unwrap();
        }

        // Remaining tasks should be consistent
        let remaining = scheduler.size().await;
        assert!(
            remaining <= 5,
            "Expected at most 5 remaining tasks, got {}",
            remaining
        );
    }

    #[test]
    fn test_with_capacity() {
        let scheduler = Scheduler::with_capacity(64);
        assert_eq!(scheduler.capacity(), 64);
    }

    #[tokio::test]
    async fn zero_capacity_is_clamped_instead_of_blocking_forever() {
        let scheduler = Scheduler::with_capacity(0);
        assert_eq!(scheduler.capacity(), 1);
        tokio::time::timeout(
            std::time::Duration::from_secs(1),
            scheduler.enqueue(Task::Chat("not blocked".to_string())),
        )
        .await
        .expect("zero-capacity scheduler must remain usable")
        .unwrap();
    }

    #[test]
    fn test_default_capacity() {
        let scheduler = Scheduler::new();
        assert_eq!(scheduler.capacity(), DEFAULT_CAPACITY);
    }

    #[tokio::test]
    async fn test_enqueue_dequeue_releases_capacity() {
        let scheduler = Scheduler::with_capacity(2);

        // Fill to capacity
        scheduler
            .enqueue(Task::Chat("a".to_string()))
            .await
            .unwrap();
        scheduler
            .enqueue(Task::Chat("b".to_string()))
            .await
            .unwrap();

        assert_eq!(scheduler.size().await, 2);

        // Dequeue one — frees a permit
        scheduler.dequeue().await;
        assert_eq!(scheduler.size().await, 1);

        // Can enqueue again now
        scheduler
            .enqueue(Task::Chat("c".to_string()))
            .await
            .unwrap();
        assert_eq!(scheduler.size().await, 2);
    }

    #[tokio::test]
    async fn test_backpressure_blocks_at_capacity() {
        let scheduler = Arc::new(Scheduler::with_capacity(2));

        // Fill to capacity
        scheduler
            .enqueue(Task::Chat("a".to_string()))
            .await
            .unwrap();
        scheduler
            .enqueue(Task::Chat("b".to_string()))
            .await
            .unwrap();

        // Third enqueue should block — spawn it and verify it doesn't complete
        let s = scheduler.clone();
        let handle = tokio::spawn(async move {
            s.enqueue(Task::Chat("c".to_string())).await.unwrap();
        });

        // Give the task time to run — it should be blocked
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert!(
            !handle.is_finished(),
            "enqueue should be blocked at capacity"
        );

        // Dequeue one to free capacity
        scheduler.dequeue().await;

        // Now the blocked enqueue should complete
        tokio::time::timeout(std::time::Duration::from_secs(1), handle)
            .await
            .expect("enqueue should complete after dequeue")
            .unwrap();

        assert_eq!(scheduler.size().await, 2);
    }

    #[tokio::test]
    async fn test_capacity_size_consistency() {
        let scheduler = Scheduler::with_capacity(5);

        for i in 0..5 {
            scheduler
                .enqueue(Task::Chat(format!("msg_{}", i)))
                .await
                .unwrap();
        }
        assert_eq!(scheduler.size().await, 5);

        // Dequeue all — permits released, size is 0
        for _ in 0..5 {
            scheduler.dequeue().await;
        }
        assert_eq!(scheduler.size().await, 0);
        assert!(scheduler.is_empty().await);

        // Can fill again to capacity
        for i in 0..5 {
            scheduler
                .enqueue(Task::Chat(format!("msg2_{}", i)))
                .await
                .unwrap();
        }
        assert_eq!(scheduler.size().await, 5);
    }

    #[tokio::test]
    async fn test_shutdown_prevents_enqueue() {
        let scheduler = Scheduler::new();
        scheduler
            .enqueue(Task::Chat("a".to_string()))
            .await
            .unwrap();

        scheduler.shutdown().await;
        assert!(scheduler.is_closed());

        // shutdown 后 enqueue 应返回错误
        let result = scheduler.enqueue(Task::Chat("b".to_string())).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_shutdown_clears_queue() {
        let scheduler = Scheduler::new();
        scheduler
            .enqueue(Task::Chat("a".to_string()))
            .await
            .unwrap();
        scheduler
            .enqueue(Task::Chat("b".to_string()))
            .await
            .unwrap();
        assert_eq!(scheduler.size().await, 2);

        scheduler.shutdown().await;
        assert_eq!(scheduler.size().await, 0);
    }

    #[tokio::test]
    async fn enqueue_rechecks_shutdown_after_acquiring_capacity() {
        let scheduler = Arc::new(Scheduler::with_capacity(1));
        let queue_guard = scheduler.queue.lock().await;
        let blocked_scheduler = Arc::clone(&scheduler);
        let enqueue = tokio::spawn(async move {
            blocked_scheduler
                .enqueue(Task::Chat("must-not-enter-after-shutdown".to_string()))
                .await
        });
        tokio::task::yield_now().await;

        let shutdown_scheduler = Arc::clone(&scheduler);
        let shutdown = tokio::spawn(async move { shutdown_scheduler.shutdown().await });
        tokio::task::yield_now().await;
        drop(queue_guard);

        let result = tokio::time::timeout(std::time::Duration::from_secs(1), enqueue)
            .await
            .expect("enqueue should finish after the queue lock is released")
            .expect("enqueue task should not panic");
        assert!(result.is_err());
        shutdown.await.expect("shutdown task should not panic");
        assert_eq!(scheduler.size().await, 0);
    }

    #[tokio::test]
    async fn test_not_closed_initially() {
        let scheduler = Scheduler::new();
        assert!(!scheduler.is_closed());
    }
}
