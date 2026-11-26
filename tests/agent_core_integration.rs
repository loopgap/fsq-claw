//! Agent Core Integration Tests
//!
//! End-to-end validation of the full agent stack:
//! Context management → Checkpoint persistence → Orchestrator → Recovery

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use claw_api::{
    ChatRequest, ClawError, Message, Provider, ResourceLimits, Response, Result as ClawResult,
    Role, TaskBudget,
};
use claw_runtime::agent::{Agent, AgentConfig};
use claw_runtime::checkpoint::{
    AGENT_CHECKPOINT_VERSION, AgentCheckpoint, AgentCheckpointPhase, CheckpointManager,
};
use claw_runtime::context::Context;
use claw_runtime::orchestrator::{AgentPool, ConversationManager, PoolConfig, SharedResources};

// ── Mock Provider ──

struct MockProvider {
    response: String,
}

impl MockProvider {
    fn new(response: &str) -> Self {
        Self {
            response: response.to_string(),
        }
    }
}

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
            content: Some(self.response.clone()),
            tool_calls: None,
            finish_reason: Some("stop".into()),
            usage: None,
        })
    }
    async fn stream_chat(
        &self,
        _: &ChatRequest,
    ) -> ClawResult<Box<dyn futures::Stream<Item = ClawResult<claw_api::StreamChunk>> + Send + Unpin>>
    {
        unimplemented!()
    }
    async fn warmup(&self) -> ClawResult<()> {
        Ok(())
    }
    async fn models(&self) -> ClawResult<Vec<String>> {
        Ok(vec![])
    }
}

struct RecordingProvider {
    response: String,
    seen_messages: Arc<Mutex<Vec<Vec<String>>>>,
}

impl RecordingProvider {
    fn new(response: &str, seen_messages: Arc<Mutex<Vec<Vec<String>>>>) -> Self {
        Self {
            response: response.to_string(),
            seen_messages,
        }
    }
}

#[async_trait]
impl Provider for RecordingProvider {
    fn name(&self) -> &'static str {
        "recording"
    }

    async fn is_available(&self) -> bool {
        true
    }

    async fn chat(&self, request: &ChatRequest) -> ClawResult<Response> {
        self.seen_messages.lock().unwrap().push(
            request
                .messages
                .iter()
                .map(|message| message.content.text_projection().into_owned())
                .collect(),
        );
        Ok(Response {
            content: Some(self.response.clone()),
            tool_calls: None,
            finish_reason: Some("stop".into()),
            usage: None,
        })
    }

    async fn stream_chat(
        &self,
        _: &ChatRequest,
    ) -> ClawResult<Box<dyn futures::Stream<Item = ClawResult<claw_api::StreamChunk>> + Send + Unpin>>
    {
        unimplemented!()
    }

    async fn warmup(&self) -> ClawResult<()> {
        Ok(())
    }

    async fn models(&self) -> ClawResult<Vec<String>> {
        Ok(vec![])
    }
}

// ── Context Integration ──

#[test]
fn context_token_awareness_and_pinning() {
    let mut ctx = Context::with_limits(50, 1000);

    // Pin a system message
    ctx.pin_message(Message {
        role: Role::System,
        content: "You are helpful".into(),
        name: None,
        tool_call_id: None,
        tool_calls: None,
    });

    // Add conversation messages
    for i in 0..20 {
        ctx.add_message(Message {
            role: Role::User,
            content: format!("message {i}").into(),
            name: None,
            tool_call_id: None,
            tool_calls: None,
        });
    }

    // Pinned message survives
    assert_eq!(ctx.pinned_count(), 1);
    assert_eq!(ctx.messages()[0].content, "You are helpful".into());

    // Token tracking works
    assert!(ctx.estimated_tokens() > 0);
    assert!(!ctx.exceeds_token_budget()); // 1000 token budget is generous

    // Snapshot and restore
    let snap = ctx.snapshot();
    ctx.add_message(Message {
        role: Role::User,
        content: "extra".into(),
        name: None,
        tool_call_id: None,
        tool_calls: None,
    });
    assert_eq!(ctx.len(), 22);
    ctx.restore(snap);
    assert_eq!(ctx.len(), 21);
    assert_eq!(ctx.pinned_count(), 1);
}

#[test]
fn context_compress_to_fit_preserves_pins() {
    // Very tight budget: force eviction
    let mut ctx = Context::with_limits(100, 20);
    ctx.pin_message(Message {
        role: Role::System,
        content: "pinned".into(),
        name: None,
        tool_call_id: None,
        tool_calls: None,
    });
    for i in 0..10 {
        ctx.add_message(Message {
            role: Role::User,
            content: format!("long message number {i} with extra content to fill tokens").into(),
            name: None,
            tool_call_id: None,
            tool_calls: None,
        });
    }

    let evicted = ctx.compress_to_fit();
    assert!(evicted > 0);
    // Pinned message must survive
    assert_eq!(ctx.messages()[0].content, "pinned".into());
}

// ── Checkpoint Integration ──

#[tokio::test]
async fn checkpoint_save_load_resume_cycle() {
    let mgr = CheckpointManager::new("sqlite::memory:").await.unwrap();

    // Save initial checkpoint
    let cp = AgentCheckpoint {
        skill_invocations: None,
        tool_call: None,
        version: AGENT_CHECKPOINT_VERSION,
        trace_id: "test-trace".into(),
        user_message: "hello".into(),
        input_parts: Vec::new(),
        messages: vec![Message {
            role: Role::User,
            content: "hello".into(),
            name: None,
            tool_call_id: None,
            tool_calls: None,
        }],
        iteration: 0,
        tool_calls_received: 0,
        phase: AgentCheckpointPhase::BeforeProvider,
        pending_tool_calls: Vec::new(),
        final_response: None,
        saved_at: "2026-01-01T00:00:00Z".into(),
        estimated_tokens: 50,
    };
    mgr.save(&cp).await.unwrap();

    // Verify exists
    assert!(mgr.has_checkpoint("test-trace").await.unwrap());

    // Load and verify
    let loaded = mgr.load("test-trace").await.unwrap().unwrap();
    assert_eq!(loaded.iteration, 0);
    assert_eq!(loaded.messages.len(), 1);

    // Update checkpoint (simulate mid-loop progress)
    let mut updated = loaded.clone();
    updated.iteration = 2;
    updated.messages.push(Message {
        role: Role::Assistant,
        content: "response".into(),
        name: None,
        tool_call_id: None,
        tool_calls: None,
    });
    mgr.save(&updated).await.unwrap();

    // Verify update
    let loaded2 = mgr.load("test-trace").await.unwrap().unwrap();
    assert_eq!(loaded2.iteration, 2);
    assert_eq!(loaded2.messages.len(), 2);

    // Clear on completion
    mgr.clear("test-trace").await.unwrap();
    assert!(!mgr.has_checkpoint("test-trace").await.unwrap());
}

#[tokio::test]
async fn agent_process_with_trace_resumes_matching_checkpoint() {
    let mgr = Arc::new(CheckpointManager::new("sqlite::memory:").await.unwrap());
    let trace_id = "agent:agent-1:session:session-a";
    let original_budget = TaskBudget::new(ResourceLimits::default(), std::time::Instant::now())
        .expect("the original task budget should be valid");
    original_budget.charge_provider().unwrap();
    let original_deadline = original_budget.checkpoint().unwrap().deadline_utc;
    mgr.save(&AgentCheckpoint {
        skill_invocations: None,
        tool_call: None,
        version: AGENT_CHECKPOINT_VERSION,
        trace_id: trace_id.into(),
        user_message: "resume this".into(),
        input_parts: Vec::new(),
        messages: vec![
            Message {
                role: Role::User,
                content: "resume this".into(),
                name: None,
                tool_call_id: None,
                tool_calls: None,
            },
            Message {
                role: Role::Assistant,
                content: "checkpoint assistant".into(),
                name: None,
                tool_call_id: None,
                tool_calls: None,
            },
        ],
        iteration: 1,
        tool_calls_received: 0,
        phase: AgentCheckpointPhase::BeforeProvider,
        pending_tool_calls: Vec::new(),
        final_response: None,
        saved_at: chrono::Utc::now().to_rfc3339(),
        estimated_tokens: 100,
    })
    .await
    .unwrap();

    let seen_messages = Arc::new(Mutex::new(Vec::new()));
    let provider = Arc::new(RecordingProvider::new(
        "resumed",
        Arc::clone(&seen_messages),
    ));
    let config = AgentConfig {
        max_iterations: 3,
        ..Default::default()
    };
    let mut missing_budget =
        Agent::new(provider.clone(), vec![], config.clone()).with_checkpoint(Arc::clone(&mgr));
    let error = missing_budget
        .process_with_trace(trace_id, "resume this")
        .await
        .expect_err("an interrupted checkpoint must not invent its original budget");
    assert!(
        error
            .to_string()
            .contains("requires the original task budget")
    );
    assert!(seen_messages.lock().unwrap().is_empty());

    let mut agent = Agent::new(provider, vec![], config)
        .with_checkpoint(Arc::clone(&mgr))
        .with_task_budget(original_budget.clone());

    let response = agent
        .process_with_trace(trace_id, "resume this")
        .await
        .unwrap();
    assert_eq!(response, "resumed");
    let resumed_budget = original_budget.checkpoint().unwrap();
    assert_eq!(resumed_budget.deadline_utc, original_deadline);
    assert_eq!(resumed_budget.usage.provider_calls, 2);

    {
        let request_messages = seen_messages.lock().unwrap();
        assert_eq!(request_messages.len(), 1);
        assert!(request_messages[0].contains(&"checkpoint assistant".to_string()));
    }

    let messages = agent.messages();
    assert_eq!(
        messages
            .iter()
            .filter(|message| message.role == Role::User && message.content == "resume this".into())
            .count(),
        1
    );
    assert_eq!(messages.last().unwrap().content, "resumed".into());
    assert!(mgr.has_checkpoint(trace_id).await.unwrap());
    assert!(agent.acknowledge_completed(trace_id).await.unwrap());
    assert!(!mgr.has_checkpoint(trace_id).await.unwrap());
}

#[tokio::test]
async fn agent_process_with_trace_rejects_mismatched_checkpoint_message() {
    let mgr = Arc::new(CheckpointManager::new("sqlite::memory:").await.unwrap());
    let trace_id = "agent:agent-1:session:mismatch";
    mgr.save(&AgentCheckpoint {
        skill_invocations: None,
        tool_call: None,
        version: AGENT_CHECKPOINT_VERSION,
        trace_id: trace_id.into(),
        user_message: "original request".into(),
        input_parts: Vec::new(),
        messages: vec![Message {
            role: Role::User,
            content: "original request".into(),
            name: None,
            tool_call_id: None,
            tool_calls: None,
        }],
        iteration: 0,
        tool_calls_received: 0,
        phase: AgentCheckpointPhase::BeforeProvider,
        pending_tool_calls: Vec::new(),
        final_response: None,
        saved_at: "2026-01-01T00:00:00Z".into(),
        estimated_tokens: 20,
    })
    .await
    .unwrap();

    let seen_messages = Arc::new(Mutex::new(Vec::new()));
    let provider = Arc::new(RecordingProvider::new(
        "should not be called",
        Arc::clone(&seen_messages),
    ));
    let mut agent =
        Agent::new(provider, vec![], AgentConfig::default()).with_checkpoint(Arc::clone(&mgr));

    let err = agent
        .process_with_trace(trace_id, "different request")
        .await
        .expect_err("mismatched checkpoint message should be rejected");

    match err {
        ClawError::Agent(msg) => {
            assert!(msg.contains("Checkpoint message mismatch"));
            assert!(msg.contains("original request"));
            assert!(msg.contains("different request"));
        }
        other => panic!("Expected Agent error, got {other:?}"),
    }

    assert!(
        seen_messages.lock().unwrap().is_empty(),
        "provider must not be called after checkpoint mismatch"
    );
    assert!(mgr.has_checkpoint(trace_id).await.unwrap());
    assert!(agent.messages().is_empty());
}

// ── Orchestrator Integration ──

#[tokio::test]
async fn orchestrator_multi_agent_multi_session() {
    let resources = SharedResources {
        provider: Arc::new(MockProvider::new("hello from agent")),
        tools: vec![],
        memory: None,
        graph_runner: None,
        checkpoint_manager: None,
        session_manager: None,
    };
    let config = PoolConfig {
        max_agents: 3,
        max_concurrent_ops: 8,
        enable_supervision: false,
        ..Default::default()
    };
    let pool = AgentPool::new(config, resources, AgentConfig::default());

    // Spawn multiple agents
    pool.spawn("agent-1").await.unwrap();
    pool.spawn("agent-2").await.unwrap();
    assert_eq!(pool.active_count().await, 2);

    // Chat with different agents in different sessions
    let r1 = pool
        .chat("agent-1", "session-a", "request-1", "hi")
        .await
        .unwrap();
    let r2 = pool
        .chat("agent-2", "session-b", "request-2", "hello")
        .await
        .unwrap();
    assert_eq!(r1.content, "hello from agent");
    assert_eq!(r2.content, "hello from agent");

    // Status check — messages_processed counts agent.messages().len()
    // which is 2 after one chat (user + assistant)
    let status = pool.status("agent-1").await.unwrap();
    assert_eq!(status.messages_processed, 2);

    // Remove one agent
    pool.remove("agent-1").await.unwrap();
    assert_eq!(pool.active_count().await, 1);

    // Remaining agent still works
    let r3 = pool
        .chat("agent-2", "session-b", "request-3", "again")
        .await
        .unwrap();
    assert_eq!(r3.content, "hello from agent");

    pool.shutdown_all().await;
    assert_eq!(pool.active_count().await, 0);
}

#[tokio::test]
async fn conversation_manager_lifecycle() {
    let mgr = ConversationManager::new("sqlite::memory:").await.unwrap();

    // Create conversations
    let c1 = mgr.create_conversation("chat-1").await.unwrap();
    let c2 = mgr.create_conversation("chat-2").await.unwrap();
    assert_eq!(mgr.list().await.len(), 2);

    // Session IDs are different
    let s1 = mgr.session_id(&c1).await.unwrap();
    let s2 = mgr.session_id(&c2).await.unwrap();
    assert_ne!(s1, s2);

    // Delete one
    mgr.delete(&c1).await.unwrap();
    assert!(mgr.session_id(&c1).await.is_none());
    assert!(mgr.session_id(&c2).await.is_some());
    assert_eq!(mgr.list().await.len(), 1);
}

// ── Agent Process Integration ──

#[tokio::test]
async fn agent_process_with_context_management() {
    let provider = Arc::new(MockProvider::new("I can help with that"));
    let config = AgentConfig {
        max_iterations: 3,
        max_context_tokens: 10000,
        ..Default::default()
    };
    let mut agent = Agent::new(provider, vec![], config);

    // Process a message
    let response = agent.process("What is Rust?").await.unwrap();
    assert_eq!(response, "I can help with that");

    // Context has user + assistant messages
    let msgs = agent.messages();
    assert_eq!(msgs.len(), 2);
    assert_eq!(msgs[0].role, Role::User);
    assert_eq!(msgs[1].role, Role::Assistant);

    // Token tracking
    assert!(agent.messages_arc().len() == 2);
}

#[tokio::test]
async fn agent_process_multiple_turns() {
    let provider = Arc::new(MockProvider::new("response"));
    let mut agent = Agent::new(provider, vec![], AgentConfig::default());

    // Multiple conversation turns
    for i in 0..5 {
        let response = agent.process(&format!("turn {i}")).await.unwrap();
        assert_eq!(response, "response");
    }

    // Context accumulates: 5 user + 5 assistant = 10 messages
    assert_eq!(agent.messages().len(), 10);

    // Clear and verify
    agent.clear();
    assert!(agent.messages().is_empty());
}
