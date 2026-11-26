//! Lightweight bounded priority task pool.
//!
//! **Legacy/experimental compatibility API.** Production requests must enter
//! through `RuntimeFacade`; this pool is retained for older integrations only.
//!
//! Design principles:
//! - Standard library only
//! - Fixed worker count
//! - One shared bounded priority queue
//! - Best-effort cancellation before a task starts
//! - Timeout classification and latency metrics

use std::cmp::Ordering;
use std::collections::{BinaryHeap, VecDeque};
use std::panic::{self, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering as AtomicOrdering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// Unique task identifier.
pub type TaskId = u64;

/// Default number of queued tasks allowed before submission is rejected.
const DEFAULT_QUEUE_CAPACITY: usize = 1024;

/// Number of completed task latencies retained for percentile snapshots.
const LATENCY_WINDOW: usize = 1024;

/// Task priority. Lower rank runs first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Priority {
    /// Critical tasks should run before normal work.
    Critical,
    /// High priority task, retained for compatibility with existing callers.
    High,
    /// Normal foreground work.
    Normal,
    /// Explicit background work.
    Background,
    /// Low priority task, treated as background for compatibility.
    Low,
}

impl Priority {
    fn rank(self) -> u8 {
        match self {
            Self::Critical => 0,
            Self::High => 1,
            Self::Normal => 2,
            Self::Background | Self::Low => 3,
        }
    }
}

impl Ord for Priority {
    fn cmp(&self, other: &Self) -> Ordering {
        other.rank().cmp(&self.rank())
    }
}

impl PartialOrd for Priority {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Task status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskStatus {
    /// Task is queued.
    Pending,
    /// Task is running.
    Running,
    /// Task completed successfully.
    Completed,
    /// Task failed with error.
    Failed(String),
    /// Task was cancelled before it started.
    Cancelled,
    /// Task exceeded its configured timeout.
    TimedOut,
}

/// Task result type.
pub type TaskResult<T> = std::result::Result<T, String>;

/// Metrics snapshot for the task pool.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TaskPoolMetrics {
    /// Tasks waiting in the shared queue.
    pub queued: usize,
    /// Tasks currently running on workers.
    pub active: u64,
    /// Maximum queued task capacity.
    pub capacity: usize,
    /// Successfully completed tasks.
    pub completed: u64,
    /// Failed tasks, including panics.
    pub failed: u64,
    /// Cancelled tasks.
    pub cancelled: u64,
    /// Timed-out tasks.
    pub timed_out: u64,
    /// 50th percentile end-to-end task latency in milliseconds.
    pub p50_latency_ms: u64,
    /// 95th percentile end-to-end task latency in milliseconds.
    pub p95_latency_ms: u64,
    /// 99th percentile end-to-end task latency in milliseconds.
    pub p99_latency_ms: u64,
}

/// Internal task wrapper.
struct PrioritizedTask {
    id: TaskId,
    priority: Priority,
    task: Box<dyn FnOnce() -> TaskResult<()> + Send + 'static>,
    created_at: Instant,
    timeout: Option<Duration>,
    status: Arc<Mutex<TaskStatus>>,
    result: Arc<Mutex<Option<TaskResult<()>>>>,
    completion: Arc<(Mutex<bool>, Condvar)>,
    oneshot_tx: Arc<Mutex<Option<tokio::sync::oneshot::Sender<()>>>>,
    terminal_recorded: Arc<AtomicBool>,
}

impl PartialEq for PrioritizedTask {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl Eq for PrioritizedTask {}

impl PartialOrd for PrioritizedTask {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for PrioritizedTask {
    fn cmp(&self, other: &Self) -> Ordering {
        self.priority
            .cmp(&other.priority)
            .then_with(|| other.created_at.cmp(&self.created_at))
            .then_with(|| other.id.cmp(&self.id))
    }
}

#[derive(Default)]
struct PoolState {
    queue: BinaryHeap<PrioritizedTask>,
    shutdown: bool,
    completed: u64,
    failed: u64,
    cancelled: u64,
    timed_out: u64,
    latencies: VecDeque<Duration>,
}

struct SharedQueue {
    state: Mutex<PoolState>,
    available: Condvar,
    capacity: usize,
}

/// Handle to a submitted task.
pub struct TaskHandle {
    id: TaskId,
    status: Arc<Mutex<TaskStatus>>,
    result: Arc<Mutex<Option<TaskResult<()>>>>,
    completion: Arc<(Mutex<bool>, Condvar)>,
    rx: std::sync::Mutex<Option<tokio::sync::oneshot::Receiver<()>>>,
    oneshot_tx: Arc<Mutex<Option<tokio::sync::oneshot::Sender<()>>>>,
}

impl TaskHandle {
    fn notify_completion(
        completion: &Arc<(Mutex<bool>, Condvar)>,
        oneshot_tx: &Arc<Mutex<Option<tokio::sync::oneshot::Sender<()>>>>,
    ) {
        let (lock, cvar) = &**completion;
        *lock.lock().expect("completion lock poisoned") = true;
        cvar.notify_all();

        if let Ok(mut guard) = oneshot_tx.lock()
            && let Some(tx) = guard.take()
        {
            let _ = tx.send(());
        }
    }

    /// Get task ID.
    #[must_use]
    pub fn id(&self) -> TaskId {
        self.id
    }

    /// Get current task status.
    ///
    /// # Panics
    ///
    /// Panics if the internal status mutex is poisoned.
    #[must_use]
    pub fn status(&self) -> TaskStatus {
        self.status
            .lock()
            .expect("TaskHandle status lock poisoned")
            .clone()
    }

    /// Check if task is done.
    #[must_use]
    pub fn is_done(&self) -> bool {
        matches!(
            self.status(),
            TaskStatus::Completed
                | TaskStatus::Failed(_)
                | TaskStatus::Cancelled
                | TaskStatus::TimedOut
        )
    }

    /// Best-effort cancellation. Returns true only if the task had not started.
    ///
    /// Also signals the completion Condvar and oneshot receiver so that any thread blocked on
    /// `result()` or `wait_timeout()` is woken immediately.
    ///
    /// # Panics
    ///
    /// Panics if any internal mutex is poisoned.
    #[must_use]
    pub fn cancel(&self) -> bool {
        let mut status = self.status.lock().expect("TaskHandle status lock poisoned");
        if *status != TaskStatus::Pending {
            return false;
        }

        *status = TaskStatus::Cancelled;
        *self.result.lock().expect("TaskHandle result lock poisoned") =
            Some(Err("Task cancelled".to_string()));

        Self::notify_completion(&self.completion, &self.oneshot_tx);
        true
    }

    /// Wait for task completion with timeout.
    ///
    /// # Panics
    ///
    /// Panics if the internal completion mutex or condvar is poisoned.
    #[must_use]
    pub fn wait_timeout(&self, timeout: Duration) -> TaskStatus {
        let (lock, cvar) = &*self.completion;
        let done = lock.lock().expect("completion lock poisoned");
        let _ = cvar
            .wait_timeout_while(done, timeout, |done| !*done)
            .expect("condvar wait timeout poisoned");
        self.status()
    }

    /// Get task result, blocking until done.
    ///
    /// # Panics
    ///
    /// Panics if the internal completion mutex or condvar is poisoned.
    #[must_use]
    pub fn result(&self) -> Option<TaskResult<()>> {
        let (lock, cvar) = &*self.completion;
        let mut done = lock.lock().expect("completion lock poisoned");
        while !*done {
            done = cvar.wait(done).expect("condvar wait poisoned");
        }
        self.result
            .lock()
            .expect("TaskHandle result lock poisoned")
            .take()
    }

    /// Get task result asynchronously, avoiding blocking the calling async runtime.
    ///
    /// This method uses the async oneshot receiver to await completion without blocking any threads.
    ///
    /// # Panics
    ///
    /// Panics if any internal mutex is poisoned.
    pub async fn result_async(&self) -> Option<TaskResult<()>> {
        let rx = {
            let mut rx_opt = self.rx.lock().expect("rx lock poisoned");
            rx_opt.take()
        };

        if let Some(rx) = rx {
            let _ = rx.await;
        }

        self.result
            .lock()
            .expect("TaskHandle result lock poisoned")
            .take()
    }
}

/// Worker thread handle.
struct Worker {
    thread: Option<JoinHandle<()>>,
}

/// Lightweight bounded priority thread pool.
pub struct TaskPool {
    /// Worker threads.
    workers: Vec<Worker>,
    /// Shared bounded priority queue.
    shared: Arc<SharedQueue>,
    /// Task ID counter.
    task_counter: AtomicU64,
    /// Shutdown flag.
    shutdown: Arc<AtomicBool>,
    /// Active task count.
    active_count: Arc<AtomicU64>,
}

impl TaskPool {
    /// Create a new task pool with default queue capacity.
    ///
    /// # Arguments
    /// * `num_threads` - Number of worker threads. Uses available parallelism when 0.
    ///
    /// # Panics
    ///
    /// Panics if thread creation fails. Use [`TaskPool::try_new`] to handle
    /// creation errors without panicking.
    #[must_use]
    pub fn new(num_threads: usize) -> Self {
        Self::try_new(num_threads).expect("Failed to create task pool")
    }

    /// Create a new task pool with a bounded queue capacity.
    ///
    /// # Panics
    ///
    /// Panics if thread creation fails. Use [`TaskPool::try_with_capacity`] to
    /// handle creation errors without panicking.
    #[must_use]
    pub fn with_capacity(num_threads: usize, queue_capacity: usize) -> Self {
        Self::try_with_capacity(num_threads, queue_capacity).expect("Failed to create task pool")
    }

    /// Try to create a new task pool with default queue capacity.
    ///
    /// # Errors
    ///
    /// Returns an error string if worker thread creation fails.
    pub fn try_new(num_threads: usize) -> TaskResult<Self> {
        Self::try_with_capacity(num_threads, DEFAULT_QUEUE_CAPACITY)
    }

    fn abort_worker_startup(shared: &SharedQueue, workers: &mut [Worker]) {
        if let Ok(mut state) = shared.state.lock() {
            state.shutdown = true;
        }
        shared.available.notify_all();
        for worker in workers {
            if let Some(handle) = worker.thread.take() {
                let _ = handle.join();
            }
        }
    }

    /// Try to create a new task pool with a bounded queue capacity.
    ///
    /// # Errors
    ///
    /// Returns an error string if worker thread creation fails.
    pub fn try_with_capacity(num_threads: usize, queue_capacity: usize) -> TaskResult<Self> {
        let num_threads = if num_threads == 0 {
            thread::available_parallelism().map_or(4, std::num::NonZero::get)
        } else {
            num_threads
        };

        let queue_capacity = queue_capacity.max(1);
        let shared = Arc::new(SharedQueue {
            state: Mutex::new(PoolState::default()),
            available: Condvar::new(),
            capacity: queue_capacity,
        });
        let shutdown = Arc::new(AtomicBool::new(false));
        let active_count = Arc::new(AtomicU64::new(0));
        let mut workers: Vec<Worker> = Vec::with_capacity(num_threads);

        for i in 0..num_threads {
            let worker_shared = Arc::clone(&shared);
            let shared_shutdown = Arc::clone(&shared);
            let active_count = Arc::clone(&active_count);
            let handle = thread::Builder::new()
                .name(format!("claw-worker-{i}"))
                .spawn(move || {
                    Self::worker_loop(worker_shared, active_count);
                })
                .map_err(|error| {
                    Self::abort_worker_startup(&shared_shutdown, &mut workers);
                    format!("Failed to spawn worker thread {i}: {error}")
                })?;

            workers.push(Worker {
                thread: Some(handle),
            });
        }

        Ok(Self {
            workers,
            shared,
            task_counter: AtomicU64::new(0),
            shutdown,
            active_count,
        })
    }

    /// Worker thread main loop.
    #[allow(clippy::needless_pass_by_value)]
    fn worker_loop(shared: Arc<SharedQueue>, active_count: Arc<AtomicU64>) {
        loop {
            let task = {
                let mut state = shared
                    .state
                    .lock()
                    .expect("SharedQueue state lock poisoned");
                while state.queue.is_empty() && !state.shutdown {
                    state = shared.available.wait(state).expect("condvar wait poisoned");
                }

                if state.queue.is_empty() && state.shutdown {
                    return;
                }

                state.queue.pop()
            };

            if let Some(task) = task {
                Self::execute_task(task, &shared, &active_count);
            }
        }
    }

    fn execute_task(task: PrioritizedTask, shared: &SharedQueue, active_count: &AtomicU64) {
        {
            let mut status = task.status.lock().expect("task status lock poisoned");
            match *status {
                TaskStatus::Pending => {
                    *status = TaskStatus::Running;
                }
                TaskStatus::Cancelled => {
                    // A caller-side cancellation already published the
                    // terminal result and notified every waiter.  The task
                    // remains in the heap until a worker pops it, so do not
                    // record a second terminal status or overwrite the
                    // result when that happens.
                    let already_completed =
                        *task.completion.0.lock().expect("completion lock poisoned");
                    if already_completed {
                        record_terminal_status_once(
                            &task.terminal_recorded,
                            shared,
                            &TaskStatus::Cancelled,
                            task.created_at.elapsed(),
                        );
                        return;
                    }
                    drop(status);
                    Self::complete_cancelled(
                        &task.result,
                        task.created_at.elapsed(),
                        shared,
                        &task.completion,
                        &task.oneshot_tx,
                        &task.terminal_recorded,
                    );
                    return;
                }
                _ => return,
            }
        }

        if let Some(timeout) = task.timeout
            && task.created_at.elapsed() >= timeout
        {
            Self::complete_task(
                &task.status,
                &task.result,
                TaskStatus::TimedOut,
                Err(format!(
                    "Task timed out before start after {} ms",
                    duration_millis(timeout)
                )),
                task.created_at.elapsed(),
                shared,
                &task.completion,
                &task.oneshot_tx,
                &task.terminal_recorded,
            );
            return;
        }

        active_count.fetch_add(1, AtomicOrdering::Relaxed);
        let result = panic::catch_unwind(AssertUnwindSafe(|| (task.task)()));
        active_count.fetch_sub(1, AtomicOrdering::Relaxed);

        let mut task_result = match result {
            Ok(result) => result,
            Err(_) => Err("Task panicked".to_string()),
        };

        let elapsed = task.created_at.elapsed();
        let status = if let Some(timeout) = task.timeout {
            if elapsed >= timeout {
                task_result = Err(format!(
                    "Task timed out after {} ms",
                    duration_millis(timeout)
                ));
                TaskStatus::TimedOut
            } else {
                match &task_result {
                    Ok(()) => TaskStatus::Completed,
                    Err(error) => TaskStatus::Failed(error.clone()),
                }
            }
        } else {
            match &task_result {
                Ok(()) => TaskStatus::Completed,
                Err(error) => TaskStatus::Failed(error.clone()),
            }
        };

        Self::complete_task(
            &task.status,
            &task.result,
            status,
            task_result,
            elapsed,
            shared,
            &task.completion,
            &task.oneshot_tx,
            &task.terminal_recorded,
        );
    }

    #[allow(clippy::too_many_arguments, clippy::needless_pass_by_value)]
    fn complete_task(
        status_slot: &Arc<Mutex<TaskStatus>>,
        result_slot: &Arc<Mutex<Option<TaskResult<()>>>>,
        status: TaskStatus,
        result: TaskResult<()>,
        latency: Duration,
        shared: &SharedQueue,
        completion: &Arc<(Mutex<bool>, Condvar)>,
        oneshot_tx: &Arc<Mutex<Option<tokio::sync::oneshot::Sender<()>>>>,
        terminal_recorded: &Arc<AtomicBool>,
    ) {
        *status_slot.lock().expect("task status lock poisoned") = status.clone();
        *result_slot.lock().expect("task result lock poisoned") = Some(result);
        record_terminal_status_once(terminal_recorded, shared, &status, latency);
        TaskHandle::notify_completion(completion, oneshot_tx);
    }

    fn complete_cancelled(
        result_slot: &Arc<Mutex<Option<TaskResult<()>>>>,
        latency: Duration,
        shared: &SharedQueue,
        completion: &Arc<(Mutex<bool>, Condvar)>,
        oneshot_tx: &Arc<Mutex<Option<tokio::sync::oneshot::Sender<()>>>>,
        terminal_recorded: &Arc<AtomicBool>,
    ) {
        *result_slot.lock().expect("task result lock poisoned") =
            Some(Err("Task cancelled".to_string()));
        record_terminal_status_once(terminal_recorded, shared, &TaskStatus::Cancelled, latency);
        TaskHandle::notify_completion(completion, oneshot_tx);
    }

    /// Submit a task to the pool.
    pub fn submit<F>(&self, task: F, priority: Priority) -> TaskHandle
    where
        F: FnOnce() -> TaskResult<()> + Send + 'static,
    {
        self.submit_inner(task, priority, None)
    }

    /// Submit a task with a timeout classification deadline.
    ///
    /// The pool does not forcibly kill arbitrary Rust closures. If a task has
    /// not started before the timeout it will be skipped; if it finishes after
    /// the timeout its terminal status is recorded as timed out.
    pub fn submit_with_timeout<F>(
        &self,
        task: F,
        priority: Priority,
        timeout: Duration,
    ) -> TaskHandle
    where
        F: FnOnce() -> TaskResult<()> + Send + 'static,
    {
        self.submit_inner(task, priority, Some(timeout))
    }

    fn submit_inner<F>(&self, task: F, priority: Priority, timeout: Option<Duration>) -> TaskHandle
    where
        F: FnOnce() -> TaskResult<()> + Send + 'static,
    {
        let id = self.task_counter.fetch_add(1, AtomicOrdering::Relaxed);
        let status = Arc::new(Mutex::new(TaskStatus::Pending));
        let result = Arc::new(Mutex::new(None));
        let completion = Arc::new((Mutex::new(false), Condvar::new()));
        let terminal_recorded = Arc::new(AtomicBool::new(false));

        let (oneshot_tx_raw, oneshot_rx) = tokio::sync::oneshot::channel();
        let oneshot_tx = Arc::new(Mutex::new(Some(oneshot_tx_raw)));

        let mut state = self
            .shared
            .state
            .lock()
            .expect("SharedQueue state lock poisoned");
        if state.shutdown || self.shutdown.load(AtomicOrdering::Relaxed) {
            *status.lock().expect("task status lock poisoned") =
                TaskStatus::Failed("Task pool is shut down".to_string());
            *result.lock().expect("task result lock poisoned") =
                Some(Err("Task pool is shut down".to_string()));
            state.failed += 1;

            TaskHandle::notify_completion(&completion, &oneshot_tx);

            return TaskHandle {
                id,
                status,
                result,
                completion,
                rx: std::sync::Mutex::new(Some(oneshot_rx)),
                oneshot_tx,
            };
        }

        if state.queue.len() >= self.shared.capacity {
            *status.lock().expect("task status lock poisoned") =
                TaskStatus::Failed("Task queue is full".to_string());
            *result.lock().expect("task result lock poisoned") =
                Some(Err("Task queue is full".to_string()));
            state.failed += 1;

            TaskHandle::notify_completion(&completion, &oneshot_tx);

            return TaskHandle {
                id,
                status,
                result,
                completion,
                rx: std::sync::Mutex::new(Some(oneshot_rx)),
                oneshot_tx,
            };
        }

        state.queue.push(PrioritizedTask {
            id,
            priority,
            task: Box::new(task),
            created_at: Instant::now(),
            timeout,
            status: Arc::clone(&status),
            result: Arc::clone(&result),
            completion: Arc::clone(&completion),
            oneshot_tx: Arc::clone(&oneshot_tx),
            terminal_recorded: Arc::clone(&terminal_recorded),
        });
        self.shared.available.notify_one();

        TaskHandle {
            id,
            status,
            result,
            completion,
            rx: std::sync::Mutex::new(Some(oneshot_rx)),
            oneshot_tx,
        }
    }

    /// Submit a critical task.
    pub fn submit_critical<F>(&self, task: F) -> TaskHandle
    where
        F: FnOnce() -> TaskResult<()> + Send + 'static,
    {
        self.submit(task, Priority::Critical)
    }

    /// Submit a high-priority task.
    pub fn submit_high<F>(&self, task: F) -> TaskHandle
    where
        F: FnOnce() -> TaskResult<()> + Send + 'static,
    {
        self.submit(task, Priority::High)
    }

    /// Submit a low-priority background task.
    pub fn submit_background<F>(&self, task: F) -> TaskHandle
    where
        F: FnOnce() -> TaskResult<()> + Send + 'static,
    {
        self.submit(task, Priority::Background)
    }

    /// Get the number of active tasks.
    #[must_use]
    pub fn active_count(&self) -> u64 {
        self.active_count.load(AtomicOrdering::Relaxed)
    }

    /// Get the number of queued tasks.
    ///
    /// # Panics
    ///
    /// Panics if the internal state mutex is poisoned.
    #[must_use]
    pub fn queued_count(&self) -> usize {
        self.shared
            .state
            .lock()
            .expect("SharedQueue state lock poisoned")
            .queue
            .len()
    }

    /// Get the number of pending tasks.
    #[must_use]
    pub fn pending_count(&self) -> usize {
        self.queued_count()
    }

    /// Check if the pool is idle.
    #[must_use]
    pub fn is_idle(&self) -> bool {
        self.active_count() == 0 && self.queued_count() == 0
    }

    /// Get number of worker threads.
    #[must_use]
    pub fn thread_count(&self) -> usize {
        self.workers.len()
    }

    /// Get queue capacity.
    #[must_use]
    pub fn queue_capacity(&self) -> usize {
        self.shared.capacity
    }

    /// Get task pool metrics.
    ///
    /// # Panics
    ///
    /// Panics if the internal state mutex is poisoned.
    #[must_use]
    pub fn metrics(&self) -> TaskPoolMetrics {
        let state = self
            .shared
            .state
            .lock()
            .expect("SharedQueue state lock poisoned");
        let mut latencies: Vec<Duration> = state.latencies.iter().copied().collect();
        latencies.sort();

        TaskPoolMetrics {
            queued: state.queue.len(),
            active: self.active_count(),
            capacity: self.shared.capacity,
            completed: state.completed,
            failed: state.failed,
            cancelled: state.cancelled,
            timed_out: state.timed_out,
            p50_latency_ms: duration_millis(percentile(&latencies, 50)),
            p95_latency_ms: duration_millis(percentile(&latencies, 95)),
            p99_latency_ms: duration_millis(percentile(&latencies, 99)),
        }
    }

    /// Shutdown the pool gracefully after queued tasks are drained.
    ///
    /// # Panics
    ///
    /// Panics if the internal state mutex is poisoned.
    pub fn shutdown(&self) {
        self.shutdown.store(true, AtomicOrdering::Relaxed);
        let mut state = self
            .shared
            .state
            .lock()
            .expect("SharedQueue state lock poisoned");
        state.shutdown = true;
        self.shared.available.notify_all();
    }

    /// Shutdown the pool immediately, cancelling queued tasks and waiting for workers.
    ///
    /// # Panics
    ///
    /// Panics if the internal state mutex is poisoned or a worker thread panics.
    pub fn shutdown_now(mut self) {
        self.shutdown.store(true, AtomicOrdering::Relaxed);
        {
            let mut state = self
                .shared
                .state
                .lock()
                .expect("SharedQueue state lock poisoned");
            state.shutdown = true;
            while let Some(task) = state.queue.pop() {
                *task.status.lock().expect("task status lock poisoned") = TaskStatus::Cancelled;
                *task.result.lock().expect("task result lock poisoned") =
                    Some(Err("Task cancelled".to_string()));
                if !task.terminal_recorded.swap(true, AtomicOrdering::AcqRel) {
                    state.cancelled += 1;
                    push_latency(&mut state.latencies, task.created_at.elapsed());
                }
                TaskHandle::notify_completion(&task.completion, &task.oneshot_tx);
            }
        }
        self.shared.available.notify_all();

        self.join_workers();
    }

    fn join_workers(&mut self) {
        for worker in &mut self.workers {
            if let Some(handle) = worker.thread.take() {
                let _ = handle.join();
            }
        }
    }
}

impl Drop for TaskPool {
    fn drop(&mut self) {
        if !self.shutdown.load(AtomicOrdering::Relaxed) {
            self.shutdown.store(true, AtomicOrdering::Relaxed);
            if let Ok(mut state) = self.shared.state.lock() {
                state.shutdown = true;
                self.shared.available.notify_all();
            }
        }

        self.join_workers();
    }
}

fn record_terminal_status_once(
    terminal_recorded: &AtomicBool,
    shared: &SharedQueue,
    status: &TaskStatus,
    latency: Duration,
) {
    if terminal_recorded.swap(true, AtomicOrdering::AcqRel) {
        return;
    }
    let mut state = shared
        .state
        .lock()
        .expect("SharedQueue state lock poisoned");
    match status {
        TaskStatus::Completed => state.completed += 1,
        TaskStatus::Failed(_) => state.failed += 1,
        TaskStatus::Cancelled => state.cancelled += 1,
        TaskStatus::TimedOut => state.timed_out += 1,
        TaskStatus::Pending | TaskStatus::Running => {}
    }
    push_latency(&mut state.latencies, latency);
}

fn push_latency(latencies: &mut VecDeque<Duration>, latency: Duration) {
    if latencies.len() == LATENCY_WINDOW {
        latencies.pop_front();
    }
    latencies.push_back(latency);
}

fn percentile(sorted: &[Duration], percentile: usize) -> Duration {
    if sorted.is_empty() {
        return Duration::ZERO;
    }

    let index = (sorted.len() - 1) * percentile / 100;
    sorted[index]
}

fn duration_millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

/// Global task pool singleton.
static GLOBAL_POOL: std::sync::LazyLock<TaskPool> = std::sync::LazyLock::new(|| TaskPool::new(0));

/// Get the global task pool.
///
/// # Panics
///
/// Panics if the global pool fails to initialize (thread creation failure).
#[must_use]
pub fn global_pool() -> &'static TaskPool {
    &GLOBAL_POOL
}

/// Submit a task to the global pool.
pub fn spawn_task<F>(task: F) -> TaskHandle
where
    F: FnOnce() -> TaskResult<()> + Send + 'static,
{
    global_pool().submit(task, Priority::Normal)
}

/// Submit a critical task to the global pool.
pub fn spawn_critical<F>(task: F) -> TaskHandle
where
    F: FnOnce() -> TaskResult<()> + Send + 'static,
{
    global_pool().submit_critical(task)
}

/// Submit a high-priority task to the global pool.
pub fn spawn_high_priority<F>(task: F) -> TaskHandle
where
    F: FnOnce() -> TaskResult<()> + Send + 'static,
{
    global_pool().submit_high(task)
}

/// Submit a background task to the global pool.
pub fn spawn_background<F>(task: F) -> TaskHandle
where
    F: FnOnce() -> TaskResult<()> + Send + 'static,
{
    global_pool().submit_background(task)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn test_task_pool_creation() {
        let pool = TaskPool::new(2);
        assert_eq!(pool.thread_count(), 2);
        assert_eq!(pool.active_count(), 0);
        assert_eq!(pool.queue_capacity(), DEFAULT_QUEUE_CAPACITY);
        assert!(pool.is_idle());
    }

    #[test]
    fn test_try_task_pool_creation() {
        let pool = TaskPool::try_with_capacity(1, 0).expect("task pool should start");
        assert_eq!(pool.thread_count(), 1);
        assert_eq!(pool.queue_capacity(), 1);
        assert!(pool.is_idle());
    }

    #[test]
    fn test_submit_and_complete() {
        let pool = TaskPool::new(2);
        let counter = Arc::new(AtomicUsize::new(0));
        let counter_clone = Arc::clone(&counter);

        let handle = pool.submit(
            move || {
                counter_clone.fetch_add(1, AtomicOrdering::Relaxed);
                Ok(())
            },
            Priority::Normal,
        );

        let status = handle.wait_timeout(Duration::from_secs(5));
        assert_eq!(status, TaskStatus::Completed);
        assert_eq!(counter.load(AtomicOrdering::Relaxed), 1);
    }

    #[test]
    fn test_priority_ordering() {
        let pool = TaskPool::new(1);
        let order = Arc::new(Mutex::new(Vec::new()));
        let gate = Arc::new(AtomicBool::new(false));

        let gate_clone = Arc::clone(&gate);
        let blocker = pool.submit(
            move || {
                while !gate_clone.load(AtomicOrdering::Relaxed) {
                    thread::sleep(Duration::from_millis(1));
                }
                Ok(())
            },
            Priority::Critical,
        );

        thread::sleep(Duration::from_millis(20));

        let order_clone = Arc::clone(&order);
        let low = pool.submit(
            move || {
                order_clone.lock().unwrap().push("background");
                Ok(())
            },
            Priority::Background,
        );

        let order_clone = Arc::clone(&order);
        let normal = pool.submit(
            move || {
                order_clone.lock().unwrap().push("normal");
                Ok(())
            },
            Priority::Normal,
        );

        let order_clone = Arc::clone(&order);
        let critical = pool.submit(
            move || {
                order_clone.lock().unwrap().push("critical");
                Ok(())
            },
            Priority::Critical,
        );

        gate.store(true, AtomicOrdering::Relaxed);
        assert_eq!(
            blocker.wait_timeout(Duration::from_secs(5)),
            TaskStatus::Completed
        );
        assert_eq!(
            low.wait_timeout(Duration::from_secs(5)),
            TaskStatus::Completed
        );
        assert_eq!(
            normal.wait_timeout(Duration::from_secs(5)),
            TaskStatus::Completed
        );
        assert_eq!(
            critical.wait_timeout(Duration::from_secs(5)),
            TaskStatus::Completed
        );

        assert_eq!(
            *order.lock().unwrap(),
            vec!["critical", "normal", "background"]
        );
    }

    #[test]
    fn test_task_failure() {
        let pool = TaskPool::new(2);

        let handle = pool.submit(|| Err("test error".to_string()), Priority::Normal);

        let status = handle.wait_timeout(Duration::from_secs(5));
        assert!(matches!(status, TaskStatus::Failed(_)));
    }

    #[test]
    fn test_multiple_tasks() {
        let pool = TaskPool::new(4);
        let counter = Arc::new(AtomicUsize::new(0));
        let mut handles = Vec::new();

        for _ in 0..10 {
            let counter_clone = Arc::clone(&counter);
            handles.push(pool.submit(
                move || {
                    counter_clone.fetch_add(1, AtomicOrdering::Relaxed);
                    Ok(())
                },
                Priority::Normal,
            ));
        }

        for handle in handles {
            let status = handle.wait_timeout(Duration::from_secs(5));
            assert_eq!(status, TaskStatus::Completed);
        }

        assert_eq!(counter.load(AtomicOrdering::Relaxed), 10);
    }

    #[test]
    fn test_concurrent_submission() {
        let pool = Arc::new(TaskPool::new(4));
        let counter = Arc::new(AtomicUsize::new(0));
        let mut handles = Vec::new();

        for _ in 0..5 {
            let pool = Arc::clone(&pool);
            let counter = Arc::clone(&counter);
            handles.push(thread::spawn(move || {
                for _ in 0..10 {
                    let counter_clone = Arc::clone(&counter);
                    pool.submit(
                        move || {
                            counter_clone.fetch_add(1, AtomicOrdering::Relaxed);
                            Ok(())
                        },
                        Priority::Normal,
                    );
                }
            }));
        }

        for handle in handles {
            handle.join().unwrap();
        }

        let start = Instant::now();
        while counter.load(AtomicOrdering::Relaxed) < 50 && start.elapsed() < Duration::from_secs(5)
        {
            thread::sleep(Duration::from_millis(10));
        }

        assert_eq!(counter.load(AtomicOrdering::Relaxed), 50);
    }

    #[test]
    fn test_bounded_queue_rejects_overflow() {
        let pool = TaskPool::with_capacity(1, 1);
        let gate = Arc::new(AtomicBool::new(false));
        let gate_clone = Arc::clone(&gate);

        let blocker = pool.submit(
            move || {
                while !gate_clone.load(AtomicOrdering::Relaxed) {
                    thread::sleep(Duration::from_millis(1));
                }
                Ok(())
            },
            Priority::Critical,
        );

        let start = Instant::now();
        while blocker.status() != TaskStatus::Running && start.elapsed() < Duration::from_secs(5) {
            thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(blocker.status(), TaskStatus::Running);

        let queued = pool.submit(|| Ok(()), Priority::Normal);
        let overflow = pool.submit(|| Ok(()), Priority::Normal);

        assert!(matches!(overflow.status(), TaskStatus::Failed(_)));

        gate.store(true, AtomicOrdering::Relaxed);
        assert_eq!(
            blocker.wait_timeout(Duration::from_secs(5)),
            TaskStatus::Completed
        );
        assert_eq!(
            queued.wait_timeout(Duration::from_secs(5)),
            TaskStatus::Completed
        );
    }

    #[test]
    fn test_cancel_pending_task() {
        let pool = TaskPool::new(1);
        let gate = Arc::new(AtomicBool::new(false));
        let gate_clone = Arc::clone(&gate);
        let ran = Arc::new(AtomicBool::new(false));

        let blocker = pool.submit(
            move || {
                while !gate_clone.load(AtomicOrdering::Relaxed) {
                    thread::sleep(Duration::from_millis(1));
                }
                Ok(())
            },
            Priority::Critical,
        );

        thread::sleep(Duration::from_millis(20));
        let ran_clone = Arc::clone(&ran);
        let handle = pool.submit(
            move || {
                ran_clone.store(true, AtomicOrdering::Relaxed);
                Ok(())
            },
            Priority::Normal,
        );

        assert!(handle.cancel());
        gate.store(true, AtomicOrdering::Relaxed);

        assert_eq!(
            blocker.wait_timeout(Duration::from_secs(5)),
            TaskStatus::Completed
        );
        assert_eq!(
            handle.wait_timeout(Duration::from_secs(5)),
            TaskStatus::Cancelled
        );
        assert!(!ran.load(AtomicOrdering::Relaxed));
    }

    #[test]
    fn test_task_timeout_before_start() {
        let pool = TaskPool::new(1);
        let gate = Arc::new(AtomicBool::new(false));
        let gate_clone = Arc::clone(&gate);
        let ran = Arc::new(AtomicBool::new(false));

        let blocker = pool.submit(
            move || {
                while !gate_clone.load(AtomicOrdering::Relaxed) {
                    thread::sleep(Duration::from_millis(1));
                }
                Ok(())
            },
            Priority::Critical,
        );

        thread::sleep(Duration::from_millis(20));
        let ran_clone = Arc::clone(&ran);
        let handle = pool.submit_with_timeout(
            move || {
                ran_clone.store(true, AtomicOrdering::Relaxed);
                Ok(())
            },
            Priority::Normal,
            Duration::from_millis(10),
        );

        thread::sleep(Duration::from_millis(30));
        gate.store(true, AtomicOrdering::Relaxed);

        assert_eq!(
            blocker.wait_timeout(Duration::from_secs(5)),
            TaskStatus::Completed
        );
        assert_eq!(
            handle.wait_timeout(Duration::from_secs(5)),
            TaskStatus::TimedOut
        );
        assert!(!ran.load(AtomicOrdering::Relaxed));
    }

    #[test]
    fn test_metrics_collect_latency_percentiles() {
        let pool = TaskPool::new(2);
        let handles: Vec<_> = (0..8)
            .map(|_| {
                pool.submit(
                    || {
                        thread::sleep(Duration::from_millis(1));
                        Ok(())
                    },
                    Priority::Normal,
                )
            })
            .collect();

        for handle in handles {
            assert_eq!(
                handle.wait_timeout(Duration::from_secs(5)),
                TaskStatus::Completed
            );
        }

        let metrics = pool.metrics();
        assert_eq!(metrics.completed, 8);
        assert!(metrics.p95_latency_ms >= metrics.p50_latency_ms);
        assert!(metrics.p99_latency_ms >= metrics.p95_latency_ms);
    }

    #[test]
    fn test_shutdown() {
        let pool = TaskPool::new(2);

        for _ in 0..5 {
            pool.submit(|| Ok(()), Priority::Normal);
        }

        pool.shutdown();

        assert!(pool.shutdown.load(AtomicOrdering::Relaxed));
    }

    #[test]
    fn test_background_task() {
        let pool = TaskPool::new(2);
        let handle = pool.submit_background(|| Ok(()));

        let status = handle.wait_timeout(Duration::from_secs(5));
        assert_eq!(status, TaskStatus::Completed);
    }

    #[test]
    fn test_task_handle_id() {
        let pool = TaskPool::new(2);
        let handle1 = pool.submit(|| Ok(()), Priority::Normal);
        let handle2 = pool.submit(|| Ok(()), Priority::Normal);

        assert_ne!(handle1.id(), handle2.id());
    }

    #[test]
    fn test_global_pool() {
        let handle = spawn_task(|| Ok(()));
        let status = handle.wait_timeout(Duration::from_secs(5));
        assert_eq!(status, TaskStatus::Completed);
    }

    #[test]
    fn test_critical_spawn() {
        let handle = spawn_critical(|| Ok(()));
        let status = handle.wait_timeout(Duration::from_secs(5));
        assert_eq!(status, TaskStatus::Completed);
    }

    #[test]
    fn test_high_priority_spawn() {
        let handle = spawn_high_priority(|| Ok(()));
        let status = handle.wait_timeout(Duration::from_secs(5));
        assert_eq!(status, TaskStatus::Completed);
    }

    #[test]
    fn test_background_spawn() {
        let handle = spawn_background(|| Ok(()));
        let status = handle.wait_timeout(Duration::from_secs(5));
        assert_eq!(status, TaskStatus::Completed);
    }

    #[test]
    fn test_result_waits_without_spin() {
        let pool = TaskPool::new(1);
        let handle = pool.submit(
            || {
                thread::sleep(Duration::from_millis(50));
                Ok(())
            },
            Priority::Normal,
        );

        let start = Instant::now();
        let result = handle.result();
        let elapsed = start.elapsed();

        assert!(result.is_some());
        assert!(result.unwrap().is_ok());
        // Should complete close to 50ms, not 50ms + N*1ms spin overhead
        assert!(elapsed < Duration::from_millis(200));
    }

    #[test]
    fn test_result_returns_immediately_when_already_done() {
        let pool = TaskPool::new(2);
        let handle = pool.submit(|| Ok(()), Priority::Normal);

        // Wait for task to complete
        assert_eq!(
            handle.wait_timeout(Duration::from_secs(5)),
            TaskStatus::Completed
        );

        // result() should return immediately without spinning
        let start = Instant::now();
        let result = handle.result();
        let elapsed = start.elapsed();

        assert!(result.is_some());
        assert!(result.unwrap().is_ok());
        assert!(elapsed < Duration::from_millis(10));
    }

    #[tokio::test]
    async fn test_result_async_does_not_block_tokio_runtime() {
        let pool = TaskPool::new(1);
        let counter = Arc::new(AtomicUsize::new(0));

        // Submit a slow task that holds the only worker thread
        let counter_clone = Arc::clone(&counter);
        let slow_handle = pool.submit(
            move || {
                thread::sleep(Duration::from_millis(200));
                counter_clone.fetch_add(1, AtomicOrdering::Relaxed);
                Ok(())
            },
            Priority::Normal,
        );

        // Submit a fast task that queues behind the slow one
        let counter_clone = Arc::clone(&counter);
        let fast_handle = pool.submit(
            move || {
                counter_clone.fetch_add(10, AtomicOrdering::Relaxed);
                Ok(())
            },
            Priority::Normal,
        );

        // result_async() should NOT block the tokio runtime.
        // Spawn concurrent futures to prove the runtime stays responsive.
        let spawn_counter = Arc::new(AtomicUsize::new(0));
        let spawn_counter_clone = Arc::clone(&spawn_counter);
        let concurrent = tokio::spawn(async move {
            // This runs on the tokio runtime while slow_handle blocks.
            spawn_counter_clone.fetch_add(100, AtomicOrdering::Relaxed);
        });

        // Await results — slow_handle waits ~200ms, but tokio is NOT blocked
        let slow_result = slow_handle.result_async().await;
        let fast_result = fast_handle.result_async().await;

        assert!(slow_result.unwrap().is_ok());
        assert!(fast_result.unwrap().is_ok());
        assert_eq!(counter.load(AtomicOrdering::Relaxed), 11);

        // The concurrent tokio task must have completed without starvation
        concurrent.await.unwrap();
        assert_eq!(spawn_counter.load(AtomicOrdering::Relaxed), 100);
    }

    #[tokio::test]
    async fn shutdown_now_wakes_async_waiters_for_queued_tasks() {
        let pool = TaskPool::new(1);
        let shared = Arc::clone(&pool.shared);
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let running = pool.submit(
            move || {
                started_tx.send(()).map_err(|error| error.to_string())?;
                release_rx
                    .recv_timeout(Duration::from_secs(5))
                    .map_err(|error| error.to_string())
            },
            Priority::Critical,
        );
        started_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("worker must start before its queue is filled");
        let queued_calls = Arc::new(AtomicUsize::new(0));
        let calls = Arc::clone(&queued_calls);
        let queued = pool.submit(
            move || {
                calls.fetch_add(1, AtomicOrdering::Relaxed);
                Ok(())
            },
            Priority::Normal,
        );

        let shutdown = thread::spawn(move || pool.shutdown_now());
        let result = tokio::time::timeout(Duration::from_secs(1), queued.result_async()).await;
        let active_status = running.status();
        release_tx
            .send(())
            .expect("running worker must remain owned");
        shutdown.join().expect("shutdown thread should finish");
        assert!(
            result
                .expect("shutdown_now must wake async waiters")
                .expect("cancelled task must publish a result")
                .is_err()
        );
        assert_eq!(active_status, TaskStatus::Running);
        assert_eq!(running.status(), TaskStatus::Completed);
        assert_eq!(queued_calls.load(AtomicOrdering::Relaxed), 0);
        assert_eq!(
            shared
                .state
                .lock()
                .expect("shared queue state lock should not poison")
                .cancelled,
            1,
            "shutdown-now must account for each cancelled task exactly once"
        );
    }

    #[test]
    fn cancellation_wins_over_timeout_before_a_queued_task_starts() {
        let pool = TaskPool::new(1);
        let gate = Arc::new(AtomicBool::new(false));
        let started = Arc::new(AtomicBool::new(false));
        let gate_clone = Arc::clone(&gate);
        let started_clone = Arc::clone(&started);
        let blocker = pool.submit(
            move || {
                started_clone.store(true, AtomicOrdering::Release);
                while !gate_clone.load(AtomicOrdering::Relaxed) {
                    thread::yield_now();
                }
                Ok(())
            },
            Priority::Critical,
        );
        let start_deadline = Instant::now() + Duration::from_secs(1);
        while !started.load(AtomicOrdering::Acquire) && Instant::now() < start_deadline {
            thread::yield_now();
        }
        assert!(started.load(AtomicOrdering::Acquire));
        let queued =
            pool.submit_with_timeout(|| Ok(()), Priority::Normal, Duration::from_millis(10));

        thread::sleep(Duration::from_millis(25));
        assert!(queued.cancel());
        gate.store(true, AtomicOrdering::Relaxed);

        assert_eq!(
            blocker.wait_timeout(Duration::from_secs(1)),
            TaskStatus::Completed
        );
        assert_eq!(
            queued.wait_timeout(Duration::from_secs(1)),
            TaskStatus::Cancelled
        );
        let metrics_deadline = Instant::now() + Duration::from_secs(1);
        while pool.metrics().cancelled != 1 && Instant::now() < metrics_deadline {
            thread::yield_now();
        }
        let metrics = pool.metrics();
        assert_eq!(metrics.cancelled, 1);
        assert_eq!(metrics.timed_out, 0);
    }

    #[test]
    fn cancelled_task_is_counted_once() {
        let pool = TaskPool::new(1);
        let gate = Arc::new(AtomicBool::new(false));
        let gate_clone = Arc::clone(&gate);
        let blocker = pool.submit(
            move || {
                while !gate_clone.load(AtomicOrdering::Relaxed) {
                    thread::yield_now();
                }
                Ok(())
            },
            Priority::Critical,
        );
        let handle = pool.submit(|| Ok(()), Priority::Normal);

        assert!(handle.cancel());
        gate.store(true, AtomicOrdering::Relaxed);
        assert_eq!(
            blocker.wait_timeout(Duration::from_secs(1)),
            TaskStatus::Completed
        );
        assert_eq!(
            handle.wait_timeout(Duration::from_secs(1)),
            TaskStatus::Cancelled
        );
        let metrics_deadline = Instant::now() + Duration::from_secs(1);
        while pool.metrics().cancelled != 1 && Instant::now() < metrics_deadline {
            thread::yield_now();
        }
        assert_eq!(pool.metrics().cancelled, 1);
    }

    // ── Grey-box boundary tests ──────────────────────────────────────

    #[test]
    fn test_boundary_single_thread_pool() {
        let pool = TaskPool::new(1);
        assert_eq!(pool.thread_count(), 1);
        let handle = pool.submit(|| Ok(()), Priority::Normal);
        let status = handle.wait_timeout(Duration::from_secs(5));
        assert_eq!(status, TaskStatus::Completed);
        pool.shutdown();
    }

    #[test]
    fn test_boundary_submit_after_shutdown() {
        let pool = TaskPool::new(1);
        pool.shutdown();
        let result = pool.submit(|| Ok(()), Priority::Normal);
        // Should still return a handle (task queued but may not execute)
        let status = result.wait_timeout(Duration::from_millis(100));
        // After shutdown, task may be rejected or queued
        assert!(matches!(
            status,
            TaskStatus::Completed | TaskStatus::Failed(_) | TaskStatus::Cancelled
        ));
    }

    #[test]
    fn test_boundary_metrics_empty_pool() {
        let pool = TaskPool::new(1);
        let m = pool.metrics();
        assert_eq!(m.active, 0);
        assert_eq!(m.queued, 0);
        assert_eq!(m.completed, 0);
        assert_eq!(m.failed, 0);
        pool.shutdown();
    }

    #[test]
    fn test_boundary_concurrent_submit_and_drain() {
        let pool = Arc::new(TaskPool::new(2));
        let counter = Arc::new(AtomicUsize::new(0));
        let mut handles = Vec::new();
        for _ in 0..50 {
            let c = counter.clone();
            handles.push(pool.submit(
                move || {
                    c.fetch_add(1, AtomicOrdering::Relaxed);
                    Ok(())
                },
                Priority::Normal,
            ));
        }
        for h in handles {
            assert_eq!(
                h.wait_timeout(Duration::from_secs(10)),
                TaskStatus::Completed
            );
        }
        assert_eq!(counter.load(AtomicOrdering::Relaxed), 50);
        pool.shutdown();
    }
}
