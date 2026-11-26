//! Multi-agent orchestrator with resource pooling, session isolation, and supervision.
//!
//! # Architecture
//!
//! ```text
//! ┌─────────────────────────────────────────────────────────────┐
//! │                      Orchestrator                            │
//! │  ┌──────────────┐  ┌──────────────┐  ┌──────────────┐       │
//! │  │ Conversation  │  │  Agent Pool  │  │  Supervisor  │       │
//! │  │   Manager     │  │              │  │              │       │
//! │  └──────┬───────┘  └──────┬───────┘  └──────┬───────┘       │
//! │         │                 │                 │                │
//! │  ┌──────▼─────────────────▼─────────────────▼───────┐       │
//! │  │               Shared Resources (Arc)              │       │
//! │  │  Provider · Memory · Tools · CheckpointManager    │       │
//! │  └──────────────────────────────────────────────────┘       │
//! │                          │                                   │
//! │  ┌───────────┐ ┌───────────┐ ┌───────────┐                  │
//! │  │  Agent 0  │ │  Agent 1  │ │  Agent N  │  ← tokio tasks   │
//! │  │  (Actor)  │ │  (Actor)  │ │  (Actor)  │                  │
//! │  └─────┬─────┘ └─────┬─────┘ └─────┬─────┘                  │
//! │        │              │              │                       │
//! │  ┌─────▼──────────────▼──────────────▼─────┐                │
//! │  │         mpsc channels (bounded)          │                │
//! │  └─────────────────────────────────────────┘                │
//! └─────────────────────────────────────────────────────────────┘
//! ```
//!
//! # Design Principles
//!
//! - **Resource pooling**: Shared immutable Provider/Memory/Tools via `Arc`
//!   (zero-copy across all agents).
//! - **Session isolation**: Each conversation has its own SQLite-backed session,
//!   preventing cross-contamination.
//! - **Bounded concurrency**: Semaphore limits concurrent agent operations to
//!   prevent resource exhaustion.
//! - **Supervisor**: Failed operations are retried with exponential backoff.
//! - **Lock-free reads**: `RwLock` allows concurrent status checks while
//!   serializing write operations (chat).

use claw_api::{ClawError, Memory, Provider, Tool};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{RwLock, Semaphore};
use tracing::{error, info, warn};

use crate::agent::{Agent, AgentConfig};
use crate::checkpoint::CheckpointManager;
use crate::graph::GraphRunner;
use crate::session::SessionManager;

// ─── Agent Status ─────────────────────────────────────────────────────────

/// Status of a single agent slot.
#[derive(Debug, Clone)]
pub struct AgentStatus {
    pub agent_id: String,
    pub state: AgentState,
    pub messages_processed: u64,
    pub last_error: Option<String>,
}

/// A completed turn from the legacy, non-durable agent pool.
/// Durable delivery and replay are provided by [`crate::RuntimeFacade`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentPoolResponse {
    pub trace_id: String,
    pub content: String,
}

/// Runtime state of an agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentState {
    Ready,
    Processing,
    Failed,
    Idle,
}

// ─── Agent Pool ───────────────────────────────────────────────────────────

/// Restart policy for failed operations.
#[derive(Debug, Clone)]
pub struct RestartPolicy {
    pub max_retries: u32,
    pub base_delay: Duration,
    pub max_delay: Duration,
}

impl Default for RestartPolicy {
    fn default() -> Self {
        Self {
            max_retries: 3,
            base_delay: Duration::from_millis(100),
            max_delay: Duration::from_secs(30),
        }
    }
}

#[derive(Debug, Clone)]
pub struct PoolConfig {
    pub max_agents: usize,
    pub max_concurrent_ops: usize,
    pub enable_supervision: bool,
    pub restart_policy: RestartPolicy,
}

impl Default for PoolConfig {
    fn default() -> Self {
        Self {
            max_agents: 8,
            max_concurrent_ops: 16,
            enable_supervision: true,
            restart_policy: RestartPolicy::default(),
        }
    }
}

/// Shared immutable resources (Arc for zero-copy sharing).
pub struct SharedResources {
    pub provider: Arc<dyn Provider>,
    pub tools: Vec<Arc<dyn Tool>>,
    pub memory: Option<Arc<dyn Memory>>,
    /// Graph runner paired with `checkpoint_manager`; pool construction verifies
    /// that its store is actually durable.
    pub graph_runner: Option<Arc<GraphRunner>>,
    pub checkpoint_manager: Option<Arc<CheckpointManager>>,
    pub session_manager: Option<Arc<SessionManager>>,
}

struct AgentSlot {
    agent: RwLock<Agent>,
    last_error: Option<String>,
}

/// **Legacy/experimental** pool retained for compatibility integrations.
/// Durable request processing and acknowledgment enter through `RuntimeFacade`.
pub struct AgentPool {
    config: PoolConfig,
    slots: RwLock<HashMap<String, AgentSlot>>,
    resources: Arc<SharedResources>,
    base_config: AgentConfig,
    semaphore: Arc<Semaphore>,
}

impl AgentPool {
    #[must_use]
    pub fn new(config: PoolConfig, resources: SharedResources, base_config: AgentConfig) -> Self {
        let config = PoolConfig {
            max_concurrent_ops: config.max_concurrent_ops.max(1),
            ..config
        };
        Self {
            semaphore: Arc::new(Semaphore::new(config.max_concurrent_ops)),
            config,
            slots: RwLock::new(HashMap::new()),
            resources: Arc::new(resources),
            base_config,
        }
    }

    pub async fn spawn(&self, agent_id: &str) -> Result<(), ClawError> {
        let agent = Self::build_agent(&self.resources, &self.base_config)?;
        let mut slots = self.slots.write().await;
        if slots.len() >= self.config.max_agents {
            return Err(ClawError::ResourceLimit(format!(
                "Pool at capacity ({}/{})",
                slots.len(),
                self.config.max_agents
            )));
        }
        if slots.contains_key(agent_id) {
            return Err(ClawError::Agent(format!(
                "Agent '{agent_id}' already exists"
            )));
        }
        slots.insert(
            agent_id.to_string(),
            AgentSlot {
                agent: RwLock::new(agent),
                last_error: None,
            },
        );
        info!(agent_id = %agent_id, "Agent spawned");
        Ok(())
    }

    pub async fn chat(
        &self,
        agent_id: &str,
        session_id: &str,
        request_id: &str,
        message: &str,
    ) -> Result<AgentPoolResponse, ClawError> {
        self.ensure_non_durable()?;
        if request_id.is_empty() || request_id.len() > 256 {
            return Err(ClawError::Agent(
                "request id must contain 1-256 bytes".to_string(),
            ));
        }
        let _permit = self
            .semaphore
            .acquire()
            .await
            .map_err(|_| ClawError::ResourceLimit("Semaphore closed".into()))?;
        let slots = self.slots.read().await;
        let slot = slots
            .get(agent_id)
            .ok_or_else(|| ClawError::Agent(format!("Agent '{agent_id}' not found")))?;
        let mut agent = slot.agent.write().await;

        // A caller-owned request id makes retries stable while keeping session
        // identity separate from per-turn graph/lease identity.
        let trace_id = Self::checkpoint_trace_id(agent_id, session_id, request_id);
        let result = agent.process_with_trace(&trace_id, message).await;

        if let Some(sm) = &self.resources.session_manager {
            let messages = agent.messages();
            if let Err(error) = sm.save_messages(session_id, &messages).await {
                warn!(agent_id = %agent_id, error = %error, "Failed to persist session");
                if result.is_ok() {
                    return Err(error);
                }
            }
        }

        if let Err(ref e) = result {
            error!(agent_id = %agent_id, error = %e, "Agent processing failed");
        }
        result.map(|content| AgentPoolResponse { trace_id, content })
    }

    /// Reject acknowledgment of durable work in this legacy pool.
    /// Non-durable agents have no completion receipt and return `false`.
    /// Durable requests must be acknowledged through `RuntimeFacade`.
    pub async fn acknowledge_response(
        &self,
        agent_id: &str,
        trace_id: &str,
    ) -> Result<bool, ClawError> {
        self.ensure_non_durable()?;
        let expected_prefix = Self::agent_trace_prefix(agent_id);
        if !trace_id.starts_with(&expected_prefix) {
            return Err(ClawError::Agent(
                "response receipt does not belong to this agent".to_string(),
            ));
        }
        let slots = self.slots.read().await;
        let slot = slots
            .get(agent_id)
            .ok_or_else(|| ClawError::Agent(format!("Agent '{agent_id}' not found")))?;
        let agent = slot.agent.read().await;
        agent.acknowledge_completed(trace_id).await
    }

    pub async fn status(&self, agent_id: &str) -> Result<AgentStatus, ClawError> {
        let slots = self.slots.read().await;
        let slot = slots
            .get(agent_id)
            .ok_or_else(|| ClawError::Agent(format!("Agent '{agent_id}' not found")))?;
        let agent = slot.agent.read().await;
        Ok(AgentStatus {
            agent_id: agent_id.to_string(),
            state: if agent.messages().is_empty() {
                AgentState::Idle
            } else {
                AgentState::Ready
            },
            messages_processed: agent.messages().len() as u64,
            last_error: slot.last_error.clone(),
        })
    }

    pub async fn remove(&self, agent_id: &str) -> Result<(), ClawError> {
        if self.slots.write().await.remove(agent_id).is_some() {
            info!(agent_id = %agent_id, "Agent removed");
            Ok(())
        } else {
            Err(ClawError::Agent(format!("Agent '{agent_id}' not found")))
        }
    }

    pub async fn list(&self) -> Vec<String> {
        self.slots.read().await.keys().cloned().collect()
    }
    pub async fn active_count(&self) -> usize {
        self.slots.read().await.len()
    }

    pub async fn shutdown_all(&self) {
        let mut slots = self.slots.write().await;
        let count = slots.len();
        slots.clear();
        info!(count = count, "All agents shut down");
    }

    fn ensure_non_durable(&self) -> Result<(), ClawError> {
        if self.resources.graph_runner.is_some() || self.resources.checkpoint_manager.is_some() {
            return Err(ClawError::Execution(
                "legacy AgentPool cannot execute or acknowledge durable requests; use RuntimeFacade"
                    .to_string(),
            ));
        }
        Ok(())
    }

    fn build_agent(resources: &SharedResources, config: &AgentConfig) -> Result<Agent, ClawError> {
        let mut agent = Agent::new(
            Arc::clone(&resources.provider),
            resources.tools.clone(),
            config.clone(),
        );
        if let Some(mem) = &resources.memory {
            agent = agent.with_memory(Arc::clone(mem));
        }
        match (&resources.graph_runner, &resources.checkpoint_manager) {
            (Some(graph_runner), Some(checkpoint_manager)) => {
                agent = agent.with_durable_runtime(
                    Arc::clone(graph_runner),
                    Arc::clone(checkpoint_manager),
                )?;
            }
            (None, None) if resources.tools.is_empty() => {}
            (None, None) => {
                return Err(ClawError::Agent(
                    "agent pools with tools require a durable graph runner and checkpoint manager"
                        .to_string(),
                ));
            }
            _ => {
                return Err(ClawError::Agent(
                    "graph runner and checkpoint manager must be configured together".to_string(),
                ));
            }
        }
        Ok(agent)
    }

    fn agent_trace_prefix(agent_id: &str) -> String {
        let digest = format!("{:x}", Sha256::digest(agent_id.as_bytes()));
        format!("pool-{}-", &digest[..16])
    }

    fn checkpoint_trace_id(agent_id: &str, session_id: &str, request_id: &str) -> String {
        let request_key = format!("{agent_id}\0{session_id}\0{request_id}");
        let digest = format!("{:x}", Sha256::digest(request_key.as_bytes()));
        format!("{}{digest}", Self::agent_trace_prefix(agent_id))
    }
}

// ─── Conversation Manager ─────────────────────────────────────────────────

/// Manages multiple conversations with SQLite session isolation.
pub struct ConversationManager {
    session_manager: Arc<SessionManager>,
    conversations: RwLock<HashMap<String, String>>,
}

impl ConversationManager {
    pub async fn new(db_url: &str) -> Result<Self, ClawError> {
        Ok(Self {
            session_manager: Arc::new(SessionManager::new(db_url).await?),
            conversations: RwLock::new(HashMap::new()),
        })
    }

    pub async fn create_conversation(&self, name: &str) -> Result<String, ClawError> {
        let session = self.session_manager.create(name).await?;
        let cid = uuid::Uuid::new_v4().to_string();
        self.conversations
            .write()
            .await
            .insert(cid.clone(), session.id.clone());
        info!(conversation_id = %cid, name = %name, "Conversation created");
        Ok(cid)
    }

    pub async fn session_id(&self, cid: &str) -> Option<String> {
        self.conversations.read().await.get(cid).cloned()
    }

    pub async fn list(&self) -> Vec<(String, String)> {
        self.conversations
            .read()
            .await
            .iter()
            .map(|(c, s)| (c.clone(), s.clone()))
            .collect()
    }

    pub async fn delete(&self, cid: &str) -> Result<(), ClawError> {
        let map = self.conversations.read().await;
        if let Some(sid) = map.get(cid) {
            let sid = sid.clone();
            drop(map);
            self.session_manager.delete(&sid).await?;
            self.conversations.write().await.remove(cid);
            Ok(())
        } else {
            Err(ClawError::NotFound(cid.to_string()))
        }
    }

    #[must_use]
    pub fn session_manager(&self) -> &Arc<SessionManager> {
        &self.session_manager
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use claw_api::{ChatRequest, Response, Result as ClawResult};
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct MockProvider;
    #[async_trait]
    impl Provider for MockProvider {
        fn name(&self) -> &'static str {
            "mock"
        }
        async fn is_available(&self) -> bool {
            true
        }
        async fn chat(&self, _: &ChatRequest) -> ClawResult<Response> {
            Ok(Response {
                content: Some("mock response".into()),
                tool_calls: None,
                finish_reason: Some("stop".into()),
                usage: None,
            })
        }
        async fn stream_chat(
            &self,
            _: &ChatRequest,
        ) -> ClawResult<
            Box<dyn futures::Stream<Item = ClawResult<claw_api::StreamChunk>> + Send + Unpin>,
        > {
            Err(claw_api::ClawError::Provider(
                "streaming not supported in orchestrator test mock".into(),
            ))
        }
        async fn warmup(&self) -> ClawResult<()> {
            Ok(())
        }
        async fn models(&self) -> ClawResult<Vec<String>> {
            Ok(vec![])
        }
    }

    struct CountingProvider(Arc<AtomicUsize>);

    #[async_trait]
    impl Provider for CountingProvider {
        fn name(&self) -> &'static str {
            "counting"
        }

        async fn is_available(&self) -> bool {
            true
        }

        async fn chat(&self, _: &ChatRequest) -> ClawResult<Response> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(Response {
                content: Some("cached response".into()),
                tool_calls: None,
                finish_reason: Some("stop".into()),
                usage: None,
            })
        }

        async fn stream_chat(
            &self,
            _: &ChatRequest,
        ) -> ClawResult<
            Box<dyn futures::Stream<Item = ClawResult<claw_api::StreamChunk>> + Send + Unpin>,
        > {
            Err(claw_api::ClawError::Provider(
                "streaming not supported in orchestrator test mock".into(),
            ))
        }

        async fn warmup(&self) -> ClawResult<()> {
            Ok(())
        }

        async fn models(&self) -> ClawResult<Vec<String>> {
            Ok(vec![])
        }
    }

    fn mock_res() -> SharedResources {
        SharedResources {
            provider: Arc::new(MockProvider),
            tools: vec![],
            memory: None,
            graph_runner: None,
            checkpoint_manager: None,
            session_manager: None,
        }
    }
    fn pool_cfg() -> PoolConfig {
        PoolConfig {
            max_agents: 4,
            max_concurrent_ops: 8,
            enable_supervision: false,
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn test_spawn_and_list() {
        let pool = AgentPool::new(pool_cfg(), mock_res(), AgentConfig::default());
        pool.spawn("a").await.unwrap();
        pool.spawn("b").await.unwrap();
        assert_eq!(pool.list().await.len(), 2);
    }
    #[tokio::test]
    async fn test_spawn_duplicate() {
        let pool = AgentPool::new(pool_cfg(), mock_res(), AgentConfig::default());
        pool.spawn("a").await.unwrap();
        assert!(pool.spawn("a").await.is_err());
    }
    #[tokio::test]
    async fn test_spawn_rejects_partial_durable_runtime() {
        let mut resources = mock_res();
        let kernel = Arc::new(crate::ExecutionKernel::with_tools(
            Vec::new(),
            claw_tools::PolicyGate::default(),
        ));
        resources.graph_runner = Some(Arc::new(GraphRunner::new(
            kernel,
            Arc::new(crate::MemoryCheckpointStore::default()),
        )));
        let pool = AgentPool::new(pool_cfg(), resources, AgentConfig::default());

        let error = pool
            .spawn("a")
            .await
            .expect_err("partial durable resources must fail closed");
        assert!(error.to_string().contains("must be configured together"));
    }
    #[tokio::test]
    async fn test_spawn_at_capacity() {
        let pool = AgentPool::new(
            PoolConfig {
                max_agents: 2,
                ..pool_cfg()
            },
            mock_res(),
            AgentConfig::default(),
        );
        pool.spawn("a").await.unwrap();
        pool.spawn("b").await.unwrap();
        assert!(pool.spawn("c").await.is_err());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_spawn_reserves_capacity_atomically() {
        let pool = Arc::new(AgentPool::new(
            PoolConfig {
                max_agents: 1,
                ..pool_cfg()
            },
            mock_res(),
            AgentConfig::default(),
        ));
        let barrier = Arc::new(tokio::sync::Barrier::new(9));
        let mut tasks = Vec::new();
        for index in 0..8 {
            let pool = Arc::clone(&pool);
            let barrier = Arc::clone(&barrier);
            tasks.push(tokio::spawn(async move {
                barrier.wait().await;
                pool.spawn(&format!("agent-{index}")).await
            }));
        }
        barrier.wait().await;

        let mut successes = 0;
        for task in tasks {
            if task.await.unwrap().is_ok() {
                successes += 1;
            }
        }
        assert_eq!(successes, 1);
        assert_eq!(pool.active_count().await, 1);
    }
    #[tokio::test]
    async fn test_chat() {
        let pool = AgentPool::new(pool_cfg(), mock_res(), AgentConfig::default());
        pool.spawn("a").await.unwrap();
        assert_eq!(
            pool.chat("a", "s1", "request-1", "hi")
                .await
                .unwrap()
                .content,
            "mock response"
        );
    }
    #[tokio::test]
    async fn test_chat_nonexistent() {
        let pool = AgentPool::new(pool_cfg(), mock_res(), AgentConfig::default());
        assert!(pool.chat("x", "s1", "request-1", "hi").await.is_err());
    }

    #[tokio::test]
    async fn zero_concurrency_budget_is_clamped_instead_of_blocking_chat() {
        let pool = AgentPool::new(
            PoolConfig {
                max_concurrent_ops: 0,
                ..pool_cfg()
            },
            mock_res(),
            AgentConfig::default(),
        );
        pool.spawn("a").await.unwrap();
        let response = tokio::time::timeout(
            Duration::from_secs(1),
            pool.chat("a", "s1", "request-1", "hi"),
        )
        .await
        .expect("zero concurrency budget must not deadlock chat")
        .unwrap();
        assert_eq!(response.content, "mock response");
    }

    #[tokio::test]
    async fn durable_pool_rejects_work_without_changing_existing_records() {
        use crate::CheckpointStore;

        let root = std::env::temp_dir().join(format!("claw-pool-ack-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let database = root.join("pool.db");
        std::fs::File::create(&database).unwrap();
        let url = format!("sqlite://{}", database.to_string_lossy().replace('\\', "/"));
        let checkpoint = Arc::new(crate::CheckpointManager::new(&url).await.unwrap());
        let graph_store = Arc::new(crate::SqliteCheckpointStore::new(&url).await.unwrap());
        let kernel = Arc::new(crate::ExecutionKernel::with_tools(
            Vec::new(),
            claw_tools::PolicyGate::default(),
        ));
        let graph_runner = Arc::new(GraphRunner::new(kernel, graph_store.clone()));
        let calls = Arc::new(AtomicUsize::new(0));
        let resources = SharedResources {
            provider: Arc::new(CountingProvider(Arc::clone(&calls))),
            tools: Vec::new(),
            memory: None,
            graph_runner: Some(graph_runner),
            checkpoint_manager: Some(Arc::clone(&checkpoint)),
            session_manager: None,
        };
        let pool = AgentPool::new(pool_cfg(), resources, AgentConfig::default());
        pool.spawn("agent").await.unwrap();

        let completed_trace = AgentPool::checkpoint_trace_id("agent", "session", "request-1");
        let pending_trace = AgentPool::checkpoint_trace_id("agent", "session", "request-2");
        let completed = crate::checkpoint::AgentCheckpoint {
            tool_call: None,
            skill_invocations: None,
            version: crate::checkpoint::AGENT_CHECKPOINT_VERSION,
            trace_id: completed_trace.clone(),
            user_message: "hello".to_string(),
            input_parts: Vec::new(),
            messages: Vec::new(),
            iteration: 1,
            tool_calls_received: 0,
            phase: crate::checkpoint::AgentCheckpointPhase::Completed,
            pending_tool_calls: Vec::new(),
            final_response: Some("cached response".to_string()),
            saved_at: chrono::Utc::now().to_rfc3339(),
            estimated_tokens: 0,
        };
        let pending = crate::checkpoint::AgentCheckpoint {
            skill_invocations: None,
            trace_id: pending_trace.clone(),
            user_message: "pending work".to_string(),
            phase: crate::checkpoint::AgentCheckpointPhase::ToolsPending,
            tool_calls_received: 1,
            pending_tool_calls: vec![claw_api::ToolCall {
                id: "pending-action".to_string(),
                function: claw_api::FunctionCall {
                    name: "fixture".to_string(),
                    arguments: "{}".to_string(),
                },
            }],
            final_response: None,
            ..completed.clone()
        };
        checkpoint.save(&completed).await.unwrap();
        checkpoint.save(&pending).await.unwrap();

        let now = chrono::Utc::now();
        let graph_run = format!("agent:{pending_trace}:tool:pending-action");
        let graph = crate::GraphCheckpoint {
            graph_version: crate::GRAPH_VERSION,
            run_id: graph_run.clone(),
            thread_id: pending_trace.clone(),
            status: crate::RunStatus::Waiting,
            current_node: crate::NodeId::ExecuteTool,
            sequence: 1,
            state: crate::GraphState {
                skill_plan: None,
                goal: "recover pending work".to_string(),
                action: claw_api::Action::new(
                    "pending-action",
                    claw_api::ActionKind::Custom("fixture".to_string()),
                    "fixture",
                    serde_json::json!({}),
                ),
                parent_namespace: Vec::new(),
                confirmation_granted: false,
                snapshot_fingerprint: None,
                budget: None,
            },
            interrupt: Some(crate::Interrupt::UncertainSideEffect {
                action_id: "pending-action".to_string(),
                tool_name: "fixture".to_string(),
            }),
            updated_at: now,
            owner: None,
            collected: false,
        };
        let step = crate::GraphStep {
            run_id: graph_run.clone(),
            sequence: 1,
            node: crate::NodeId::ExecuteTool,
            status: crate::RunStatus::Waiting,
            action_id: "pending-action".to_string(),
            idempotency_key: format!("{graph_run}:pending-action"),
            committed: false,
            created_at: now,
        };
        graph_store.save(&graph, &step, None).await.unwrap();
        graph_store
            .save_action(&crate::ToolActionRecord {
                result_metadata: None,
                run_id: graph_run.clone(),
                action_id: "pending-action".to_string(),
                tool_name: "fixture".to_string(),
                idempotency_key: format!("{graph_run}:pending-action"),
                semantics: claw_api::ToolSemantics::default(),
                phase: crate::ToolActionPhase::Uncertain,
                output: None,
                error: Some("outcome unknown".into()),
                updated_at: now,
                recovery: None,
            })
            .await
            .unwrap();

        // Rejection precedes admission and slot lookup even when both are busy.
        let permits = Arc::clone(&pool.semaphore)
            .acquire_many_owned(8)
            .await
            .unwrap();
        let slots = pool.slots.write().await;
        let error = tokio::time::timeout(
            Duration::from_secs(1),
            pool.chat("agent", "session", "request-1", "hello"),
        )
        .await
        .expect("legacy durable chat must not wait for admission")
        .unwrap_err();
        assert!(matches!(
            error,
            ClawError::Execution(ref message) if message.contains("RuntimeFacade")
        ));
        for trace in [&completed_trace, &pending_trace] {
            let error = tokio::time::timeout(
                Duration::from_secs(1),
                pool.acknowledge_response("agent", trace),
            )
            .await
            .expect("legacy durable ACK must not wait for a slot")
            .unwrap_err();
            assert!(matches!(
                error,
                ClawError::Execution(ref message) if message.contains("RuntimeFacade")
            ));
        }
        drop(slots);
        drop(permits);

        assert_eq!(calls.load(Ordering::SeqCst), 0);
        let kept = checkpoint.load(&completed_trace).await.unwrap().unwrap();
        assert_eq!(
            kept.phase,
            crate::checkpoint::AgentCheckpointPhase::Completed
        );
        assert_eq!(kept.final_response.as_deref(), Some("cached response"));
        let kept = checkpoint.load(&pending_trace).await.unwrap().unwrap();
        assert_eq!(
            kept.phase,
            crate::checkpoint::AgentCheckpointPhase::ToolsPending
        );
        assert_eq!(kept.pending_tool_calls[0].id, "pending-action");
        assert!(matches!(
            graph_store
                .load(&graph_run)
                .await
                .unwrap()
                .unwrap()
                .interrupt,
            Some(crate::Interrupt::UncertainSideEffect { .. })
        ));
        assert_eq!(
            graph_store
                .load_action(&graph_run, "pending-action")
                .await
                .unwrap()
                .unwrap()
                .phase,
            crate::ToolActionPhase::Uncertain
        );

        pool.shutdown_all().await;
        drop(pool);
        graph_store.close().await;
        checkpoint.close().await;
        drop(graph_store);
        drop(checkpoint);
        std::fs::remove_dir_all(root).ok();
    }
    #[tokio::test]
    async fn test_status() {
        let pool = AgentPool::new(pool_cfg(), mock_res(), AgentConfig::default());
        pool.spawn("a").await.unwrap();
        assert_eq!(pool.status("a").await.unwrap().state, AgentState::Idle);
    }
    #[tokio::test]
    async fn test_remove() {
        let pool = AgentPool::new(pool_cfg(), mock_res(), AgentConfig::default());
        pool.spawn("a").await.unwrap();
        pool.remove("a").await.unwrap();
        assert_eq!(pool.active_count().await, 0);
    }
    #[tokio::test]
    async fn test_shutdown_all() {
        let pool = AgentPool::new(pool_cfg(), mock_res(), AgentConfig::default());
        pool.spawn("a").await.unwrap();
        pool.spawn("b").await.unwrap();
        pool.shutdown_all().await;
        assert_eq!(pool.active_count().await, 0);
    }
    #[tokio::test]
    async fn test_concurrent_chat() {
        let pool = Arc::new(AgentPool::new(
            pool_cfg(),
            mock_res(),
            AgentConfig::default(),
        ));
        pool.spawn("a").await.unwrap();
        pool.spawn("b").await.unwrap();
        let (p1, p2) = (Arc::clone(&pool), Arc::clone(&pool));
        let (r1, r2) = tokio::join!(
            p1.chat("a", "s1", "request-1", "hi"),
            p2.chat("b", "s2", "request-2", "hi")
        );
        assert_eq!(r1.unwrap().content, "mock response");
        assert_eq!(r2.unwrap().content, "mock response");
    }
    #[tokio::test]
    async fn test_conv_create_list() {
        let mgr = ConversationManager::new("sqlite::memory:").await.unwrap();
        mgr.create_conversation("c1").await.unwrap();
        assert_eq!(mgr.list().await.len(), 1);
    }
    #[tokio::test]
    async fn test_conv_delete() {
        let mgr = ConversationManager::new("sqlite::memory:").await.unwrap();
        let cid = mgr.create_conversation("c1").await.unwrap();
        mgr.delete(&cid).await.unwrap();
        assert!(mgr.session_id(&cid).await.is_none());
    }
    #[test]
    fn test_default_configs() {
        let cfg = PoolConfig::default();
        assert_eq!(cfg.max_agents, 8);
        assert_eq!(cfg.max_concurrent_ops, 16);
    }

    #[test]
    fn pool_trace_identity_separates_session_and_request_ids() {
        let first = AgentPool::checkpoint_trace_id("agent", "session", "request-1");
        assert_eq!(
            first,
            AgentPool::checkpoint_trace_id("agent", "session", "request-1")
        );
        assert_ne!(
            first,
            AgentPool::checkpoint_trace_id("agent", "session", "request-2")
        );
        assert_ne!(
            first,
            AgentPool::checkpoint_trace_id("agent", "other-session", "request-1")
        );
    }
}
