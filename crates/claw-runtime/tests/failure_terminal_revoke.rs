//! 失败终态摘除路径「无失权联动」的定向反例集。
//!
//! 锚点：事件 worker 在失败/确认 marker 落库或终态（`Failed`/`Cancelled`）持久化后
//! 立即 `stop_event_worker` + `remove_control` 并退出（`crates/claw-runtime/src/facade.rs:5760-5770`）。
//! 失败路径摘除控制块时没有任何取消路径那套失权联动：agent 的 `Err` 分支直接排队
//! `Failed` 投影并收尾（`facade.rs:6843-6906`），全程不调 `budget.cancel()`
//! （只在取消路径 `facade.rs:3101` 调用），不置 `control.cancelled`
//! （只在取消路径 `facade.rs:3165` 置位），`stop_event_worker` 自身只排空通道并
//! 丢弃失败 marker（`facade.rs:6303-6318`）。
//! 本文件用六个反例钉住该路径必须满足的仓库不变量：终态唯一、终态不可逆、
//! 失权后有效副作用 0 次、Ok 蕴含落库。
//!
//! 集成测试只能走公共 API 加本文件内助手，所以先盘点既有可控同步点的可达性：
//!
//! - `services.session_manager().test_lifecycle_write_faults()`（`LifecycleWriteFault::BlockBeforeSql/FailBeforeSql`
//!   的 arm/wait_until_blocked/clear）是 `#[cfg(test)] pub(crate)`（`crates/claw-runtime/src/session.rs:1630`），
//!   集成测试在 crate 外编译，库本体不带 `cfg(test)`，不可达；
//! - `control.fail_event_stream(...)`（`facade.rs:828`）、`control.test_drop_event_completion`
//!   （`facade.rs:437`）、`EventWorkerMarkerHook`（`facade.rs:319`）、`ControlRegistrationHook`
//!   （`facade.rs:325`）都挂在 `RunControl`（私有类型，`facade.rs:355`）或 `#[cfg(test)]`
//!   区（`facade.rs:7191` 起整个 `mod configured_model_tests`）上，集成测试拿不到控制块，
//!   不可达；
//! - 自定义 `StorageLimiter` 注入走 `SessionManager::from_shared_pool`（`session.rs:1265`）与
//!   `replace_session_manager_for_test`（`crates/claw-runtime/src/services.rs:948`，`#[cfg(test)] pub(crate)`），
//!   同为 crate 内私有，不可达；
//! - 集成测试可达的同步点：自建 Provider/Tool 的停靠与放行信号（`Semaphore`/原子计数器）、
//!   `facade.cancel` 的 Ok-蕴含-落库裁决（`facade.rs:2908-2914` 加 `await_cancellation_durability`；
//!   对 provider-only 的活跃 run，Ok 落地时持久化记录处于 `Cancelling`，终态 `Cancelled`
//!   由停靠返回后的 agent 自行发布，`facade.rs:3291-3294`、`facade.rs:6610-6659`）、
//!   `facade.acknowledge` 的持久化记录重读拒绝（`facade.rs:3750-3762`）、`facade.resume` 的
//!   持久化前置拒绝（`facade.rs:2609-2613`）、`session_manager().get_request_by_run` 与
//!   `runtime_events_since` 的持久化读、`facade.controller().active_lease_count()`、
//!   `TaskBudget` 克隆句柄、`facade.shutdown` 的 fail-closed 资源核算（`facade.rs:4844-4858`）。
//!
//! 结论：反例 1、2 需要的「生命周期写入 SQL 提交前暂停事件 worker」与「让事件流在
//! agent 停靠期间死亡以合成 Failed」两个同步点在 crate 内私有，按约定写成
//! `#[ignore = "同步点缺失：…"]` 并在交付登记 `notConstructable`；反例 3-6 用公开
//! 同步点构造必现序列。本文件只新建，未运行 cargo（统一编译在下一阶段）。

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use claw_api::budget::TaskBudget;
use claw_api::{
    ChatRequest, ClawError, CommandRequest, FunctionCall, Provider, Response, RunLifecycleState,
    RuntimeEventKind, Tool, ToolCall, ToolLimits, ToolLocalWorkLifetime, ToolRecoveryCapabilities,
};
use claw_runtime::{
    RunAccepted, RuntimeController, RuntimeFacade, RuntimeFacadeError, RuntimeProfile,
    RuntimeServices,
};
use sqlx::Connection;
use tokio::sync::Semaphore;

const RUNTIME_NAMESPACE: &str = "runtime";
const THREAD_ID: &str = "failure-terminal-revoke";
const SETTLE: Duration = Duration::from_secs(15);

/// 按调用序编排的失败 provider：第 1 次调用可选地返回一次工具调用，
/// 其余调用停靠在 `release` 上，放行后返回脚本化错误。
struct ScriptedProvider {
    tool_call_first: bool,
    release: Semaphore,
    calls: AtomicUsize,
}

#[async_trait::async_trait]
impl Provider for ScriptedProvider {
    fn name(&self) -> &'static str {
        "failure-terminal-provider"
    }
    async fn is_available(&self) -> bool {
        true
    }
    async fn chat(&self, _: &ChatRequest) -> claw_api::Result<Response> {
        let call = self.calls.fetch_add(1, Ordering::AcqRel) + 1;
        if self.tool_call_first && call == 1 {
            return Ok(Response {
                content: None,
                tool_calls: Some(vec![ToolCall {
                    id: "revoke-call-1".to_string(),
                    function: FunctionCall {
                        name: "failure_terminal_effect".to_string(),
                        arguments: "{}".to_string(),
                    },
                }]),
                finish_reason: Some("tool_calls".to_string()),
                usage: None,
            });
        }
        let permit = self
            .release
            .acquire()
            .await
            .map_err(|_| ClawError::Provider("failure fixture closed".to_string()))?;
        drop(permit);
        Err(ClawError::Provider("scripted provider failure".to_string()))
    }
    async fn stream_chat(
        &self,
        _: &ChatRequest,
    ) -> claw_api::Result<
        Box<dyn futures::Stream<Item = claw_api::Result<claw_api::StreamChunk>> + Send + Unpin>,
    > {
        Err(ClawError::Provider(
            "streaming is not used by this test".to_string(),
        ))
    }
    async fn warmup(&self) -> claw_api::Result<()> {
        Ok(())
    }
    async fn models(&self) -> claw_api::Result<Vec<String>> {
        Ok(vec![])
    }
}

/// 计数副作用工具：失权后的旧动作尝试必须一次都不再进入。
struct CountingTool {
    calls: AtomicUsize,
}

#[async_trait::async_trait]
impl Tool for CountingTool {
    fn name(&self) -> &str {
        "failure_terminal_effect"
    }
    fn description(&self) -> &str {
        "counted side effect for revocation assertions"
    }
    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({"type":"object"})
    }
    fn limits(&self) -> ToolLimits {
        ToolLimits {
            timeout_ms: 5_000,
            max_concurrency: 1,
            ..ToolLimits::default()
        }
    }
    // 计数副作用工具是真实效果工具：托管内核对有副作用的工具按缺省
    // ToolLocalWorkLifetime::Unknown 拒发许可（execution.rs:1361-1371），
    // 与内置效果工具（claw-tools/src/file.rs:693-699）一样必须声明
    // future 拥有自己的本地工作直到退出。缺这一声明时工具永远不会执行，
    // 被测场景（副作用计数）不可达。
    fn recovery_capabilities_for(&self, _: &serde_json::Value) -> ToolRecoveryCapabilities {
        ToolRecoveryCapabilities {
            local_work: ToolLocalWorkLifetime::FutureOwnsWork,
            completion: claw_api::ToolCompletionEvidence::ExecutionFinished,
            ..ToolRecoveryCapabilities::default()
        }
    }
    async fn execute(&self, _: serde_json::Value) -> claw_api::Result<String> {
        self.calls.fetch_add(1, Ordering::AcqRel);
        Ok("effect-done".to_string())
    }
}

type Fixture = (
    Arc<RuntimeFacade>,
    Arc<RuntimeServices>,
    tempfile::TempDir,
    Arc<ScriptedProvider>,
    Arc<CountingTool>,
    TaskBudget,
);

async fn assemble(tool_call_first: bool, with_tool: bool) -> Fixture {
    let directory = tempfile::tempdir().expect("fixture directory");
    let root = directory.path().to_path_buf();
    let mut config = claw_config::Config::default();
    config.workspace.root = root.clone();
    config.workspace.logs_dir = root.join("logs");
    config.workspace.memory_dir = root.join("runtime");
    config.workspace.temp_dir = root.join("tmp");
    config.memory.path = root.join("memory.sqlite3");
    config.agent.stream = false;
    let budget = TaskBudget::new(config.runtime.resources.clone(), Instant::now())
        .expect("fixture task budget");
    let tool = Arc::new(CountingTool {
        calls: AtomicUsize::new(0),
    });
    let tools: Vec<Arc<dyn Tool>> = if with_tool {
        vec![tool.clone() as Arc<dyn Tool>]
    } else {
        vec![]
    };
    let services = Arc::new(
        RuntimeServices::start_with_tools(&config, RuntimeProfile::PcAgent, tools)
            .await
            .expect("runtime services"),
    );
    let provider = Arc::new(ScriptedProvider {
        tool_call_first,
        release: Semaphore::new(0),
        calls: AtomicUsize::new(0),
    });
    let provider_dyn: Arc<dyn Provider> = provider.clone();
    let factory_provider = Arc::clone(&provider_dyn);
    let controller = Arc::new(RuntimeController::new(
        root.join("config.toml"),
        config,
        provider_dyn,
        services.runtime_bindings(),
        Arc::new(move |_| Ok(Arc::clone(&factory_provider))),
    ));
    let facade = RuntimeFacade::new(controller, Arc::clone(&services));
    facade.initialize().await.expect("facade initialize");
    services
        .session_manager()
        .ensure_session(THREAD_ID, "failure terminal revoke")
        .await
        .expect("fixture session");
    (facade, services, directory, provider, tool, budget)
}

fn command_request(facade: &Arc<RuntimeFacade>, request_id: &str) -> CommandRequest {
    CommandRequest {
        thread_id: THREAD_ID.to_string(),
        request_id: request_id.to_string(),
        user_message: "exercise the failure terminal removal path".to_string(),
        snapshot_fingerprint: facade.current_snapshot().fingerprint.clone(),
        agent_id: None,
        input_parts: Vec::new(),
    }
}

async fn start_run(
    facade: &Arc<RuntimeFacade>,
    budget: &TaskBudget,
    request_id: &str,
) -> RunAccepted {
    facade
        .start_with_budget(command_request(facade, request_id), budget.clone())
        .await
        .expect("fixture run must be accepted")
}

async fn wait_for_calls(counter: &AtomicUsize, want: usize, what: &str) {
    tokio::time::timeout(SETTLE, async {
        while counter.load(Ordering::Acquire) < want {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{what}"));
}

async fn wait_for_durable_lifecycle(
    services: &Arc<RuntimeServices>,
    run_id: &str,
    want: RunLifecycleState,
    what: &str,
) -> claw_runtime::RequestRecord {
    tokio::time::timeout(SETTLE, async {
        loop {
            let record = services
                .session_manager()
                .get_request_by_run(RUNTIME_NAMESPACE, run_id)
                .await
                .expect("durable record read must succeed");
            if let Some(record) = record
                && record.lifecycle_state == want
            {
                return record;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{what}"))
}

async fn wait_for_lease_release(facade: &Arc<RuntimeFacade>, what: &str) {
    tokio::time::timeout(SETTLE, async {
        while facade.controller().active_lease_count() != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{what}"));
}

async fn durable_events(
    services: &Arc<RuntimeServices>,
    accepted: &RunAccepted,
) -> Vec<claw_api::RuntimeEvent> {
    services
        .session_manager()
        .runtime_events_since(
            RUNTIME_NAMESPACE,
            &accepted.thread_id,
            &accepted.request_id,
            0,
        )
        .await
        .expect("durable runtime events must stay readable")
}

fn terminal_state_count(events: &[claw_api::RuntimeEvent]) -> usize {
    events
        .iter()
        .filter(|event| event.state.is_terminal())
        .count()
}

/// 反例 1：Failed 写入前暂停旧事件 worker，让取消路径与其竞争。
/// 断言不变量：终态唯一——持久化账本恰好一个终态，后到的非终态写入被
/// 「已结算运行上的迟到事件」拒绝（`facade.rs:5652-5671`），终态 CAS 拒绝改写。
///
/// 反例 2 复用同一缺失同步点，见其文档。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "同步点缺失：需要「Failed 生命周期写入 SQL 提交前暂停事件 worker」的钩子；现有点都在 crate 内私有——test_lifecycle_write_faults 是 #[cfg(test)] pub(crate)（session.rs:1630），自定义 StorageLimiter 注入走 SessionManager::from_shared_pool（session.rs:1265）与 replace_session_manager_for_test（services.rs:948，#[cfg(test)]），同为 crate 内私有；事件 worker 对 Failed 投影的持久化要么拿到诊断/恢复预算要么降级直写（facade.rs:5540-5563），没有公开等待点"]
async fn failed_write_pause_keeps_single_persisted_terminal() {
    let (facade, _services, _directory, provider, _tool, budget) = assemble(false, false).await;
    let accepted = start_run(&facade, &budget, "pause-before-failed-write").await;
    wait_for_calls(&provider.calls, 1, "provider must be parked inside chat").await;

    // 缺失的同步点：此处需要把事件 worker 暂停在 Failed 生命周期写入的 SQL 提交前
    // （等价于 crate 内 `LifecycleWriteFault::BlockBeforeSql` 或自定义 StorageLimiter
    // 的提交前暂停），然后并发触发 `facade.cancel`，再放行写入，断言持久化账本
    // 只有一个终态且取消回复按持久化结果裁决。公开 API 无法挂接，保留前缀并在
    // 交付中登记 notConstructable。
    panic!(
        "同步点缺失：run {} 已停靠 provider，无法用公开 API 在 Failed 写入前暂停旧事件 worker",
        accepted.run_id
    );
}

/// 反例 2：Failed 提交后恢复旧 Worker → 旧 Worker 不能提交新结果/新事件副作用。
/// 范式参照 `facade.rs` `#[cfg(test)]` 区的
/// `stuck_agent_recovery_after_control_removal_has_zero_side_effects`（`facade.rs:8969`）：
/// Failed 已持久化、控制块已摘除，停靠的 agent 恢复后必须零事件落库、零消息写入、
/// 零 provider 重入。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "同步点缺失：需要「Failed 已落库而旧 agent worker 仍停靠在 provider 内」的重叠形态；公开 API 只能构造「Failed 落库时 agent 已结束」的普通失败路径（provider 返回 Err 后 agent 的 Err 分支同步排队 Failed 并收尾，facade.rs:6843-6906）。合成该形态要求事件流在停靠期间死亡以合成 Failed（fail_event_stream 是 RunControl 私有方法 facade.rs:828，控制块类型私有，集成测试拿不到），或依赖反例 1 的提交前暂停点"]
async fn failed_commit_then_old_worker_resume_commits_nothing() {
    let (facade, _services, _directory, provider, _tool, budget) = assemble(false, false).await;
    let accepted = start_run(&facade, &budget, "resume-after-failed-commit").await;
    wait_for_calls(&provider.calls, 1, "provider must be parked inside chat").await;

    // 缺失的同步点：此处需要让 Failed 在 agent 仍停靠 provider 时落库并触发
    // facade.rs:5760-5770 的摘除，然后放行 provider，断言恢复的旧 worker
    // 零副作用。公开 API 无法构造该重叠，保留前缀并登记 notConstructable。
    panic!(
        "同步点缺失：run {} 已停靠 provider，无法用公开 API 让 Failed 在停靠期间落库",
        accepted.run_id
    );
}

/// 反例 3：控制块摘除后触发 shutdown → 旧任务可定位且已被隔离，
/// 资源统计归零必须来自真实释放（租约计数、运行槽、诊断槽、待落事件全部清账，
/// `facade.rs:4844-4858` 的 fail-closed 核算），不许靠从登记表删除来蒙混。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn failed_removal_then_shutdown_preserves_record_and_drains_resources() {
    let (facade, services, directory, provider, tool, budget) = assemble(false, false).await;
    let accepted = start_run(&facade, &budget, "shutdown-after-failed-removal").await;
    wait_for_calls(&provider.calls, 1, "provider must be parked inside chat").await;
    provider.release.add_permits(1);

    // 失败终态落库并摘除控制块：同一批内断言终态唯一。
    let record = wait_for_durable_lifecycle(
        &services,
        &accepted.run_id,
        RunLifecycleState::Failed,
        "the scripted failure must settle durably",
    )
    .await;
    assert_eq!(record.lifecycle_state, RunLifecycleState::Failed);
    assert!(!record.ack_required);
    let events = durable_events(&services, &accepted).await;
    assert_eq!(
        terminal_state_count(&events),
        1,
        "exactly one persisted terminal state is allowed: {events:?}"
    );
    assert!(
        events
            .iter()
            .all(|event| event.state != RunLifecycleState::Cancelled
                && event.state != RunLifecycleState::Completed
                && event.state != RunLifecycleState::CompletedPendingAck),
        "a failed run must not carry a competing terminal projection: {events:?}"
    );
    assert_eq!(provider.calls.load(Ordering::Acquire), 1);
    assert_eq!(tool.calls.load(Ordering::Acquire), 0);

    // 摘除后的隔离与定位并存：Failed 写入（facade.rs:5597-5640）先于摘除
    // （facade.rs:5760-5770）可见，所以用有界轮询等摘除完成，而不是在两次
    // 持久化动作的窗口里碰运气。活跃投影不再列出它，持久化记录仍可寻址，
    // 且不再占用持久化未决席位。
    tokio::time::timeout(SETTLE, async {
        while facade
            .try_list_run_snapshots()
            .await
            .expect("run snapshots must stay readable")
            .iter()
            .any(|run| run.run_id == accepted.run_id)
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "the terminal run must be isolated from the active projection: run {}",
            accepted.run_id
        )
    });
    let relocated = services
        .session_manager()
        .get_request_by_run(RUNTIME_NAMESPACE, &accepted.run_id)
        .await
        .expect("durable lookup must succeed")
        .expect("the failed run must stay locatable by run id");
    assert_eq!(relocated.lifecycle_state, RunLifecycleState::Failed);
    assert_eq!(
        services
            .session_manager()
            .count_outstanding_requests(RUNTIME_NAMESPACE)
            .await
            .expect("outstanding count must succeed"),
        0,
        "the failed run must not hold durable outstanding admission"
    );

    // 资源统计归零必须来自真实释放：租约计数先于 shutdown 归零，
    // 随后 shutdown 自身的核算（facade.rs:4844-4858）强制运行槽、诊断槽、
    // 待落事件全部清账，Ok 即真实释放而非登记表删除。
    wait_for_lease_release(
        &facade,
        "the removed control's lease must be released exactly once",
    )
    .await;
    assert_eq!(facade.controller().active_lease_count(), 0);
    facade
        .shutdown()
        .await
        .expect("shutdown must drain cleanly");

    // shutdown 之后记录仍在：失败终态可被下一个进程定位，不许被抹掉。
    let memory_path = directory.path().join("memory.sqlite3");
    let mut connection = sqlx::SqliteConnection::connect_with(
        &sqlx::sqlite::SqliteConnectOptions::new().filename(&memory_path),
    )
    .await
    .expect("the memory database must stay readable after shutdown");
    let state: String =
        sqlx::query_scalar("SELECT lifecycle_state FROM runtime_requests WHERE run_id = ?")
            .bind(&accepted.run_id)
            .fetch_one(&mut connection)
            .await
            .expect("the failed run's durable row must survive shutdown");
    assert_eq!(state, "failed", "the terminal record must be preserved");
}

/// 反例 4：租约失效（失败终态摘除）后执行旧技能/旧动作 → 全部被拒绝，
/// 失权后有效副作用为 0 次。覆盖三个旧动作入口：`resume`（批准与驳回两种）、
/// `cancel`、`acknowledge`，外加图恢复通道 `resume_tool`。范式参照
/// `stuck_agent_recovery_after_control_removal_has_zero_side_effects`（`facade.rs:8969`）。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn lease_released_after_failure_terminal_rejects_old_actions_zero_side_effects() {
    let (facade, services, _directory, provider, tool, budget) = assemble(true, true).await;
    let accepted = start_run(&facade, &budget, "reject-old-actions-after-failure").await;
    // 第一次 provider 调用产生一次合法工具副作用，第二次调用停靠。
    wait_for_calls(&tool.calls, 1, "the scripted tool must run exactly once").await;
    wait_for_calls(&provider.calls, 2, "the provider must be parked in chat #2").await;
    assert_eq!(tool.calls.load(Ordering::Acquire), 1);
    provider.release.add_permits(1);

    // 失败终态落库并摘除控制块，租约真实释放（失权完成）。
    let before = wait_for_durable_lifecycle(
        &services,
        &accepted.run_id,
        RunLifecycleState::Failed,
        "the scripted failure must settle durably",
    )
    .await;
    wait_for_lease_release(&facade, "the removed control's lease must be released").await;
    assert_eq!(facade.controller().active_lease_count(), 0);
    let events_before = durable_events(&services, &accepted).await;
    assert_eq!(
        terminal_state_count(&events_before),
        1,
        "exactly one persisted terminal state is allowed: {events_before:?}"
    );

    // 旧动作入口逐个拒绝，拒绝必须发生在任何租约再获取与副作用之前。
    let resume_result = facade.resume(&accepted.run_id, true).await;
    assert!(
        matches!(
            &resume_result,
            Err(RuntimeFacadeError::Claw(ClawError::Config(message)))
                if message.contains("not waiting for confirmation")
        ),
        "an approved resume of a failed run must be rejected: {resume_result:?}"
    );
    let resume_rejected = facade.resume(&accepted.run_id, false).await;
    assert!(
        matches!(
            &resume_rejected,
            Err(RuntimeFacadeError::Claw(ClawError::Config(message)))
                if message.contains("not waiting for confirmation")
        ),
        "a rejection resume of a failed run must be rejected: {resume_rejected:?}"
    );
    let cancel_result = facade.cancel(&accepted.run_id, "late cancel").await;
    assert!(
        matches!(
            &cancel_result,
            Err(RuntimeFacadeError::Claw(ClawError::Config(message)))
                if message.contains("already terminal")
        ),
        "cancelling a failed run must answer already terminal: {cancel_result:?}"
    );
    let ack_result = facade.acknowledge(&accepted.run_id).await;
    assert!(
        matches!(
            &ack_result,
            Err(RuntimeFacadeError::Claw(ClawError::Config(message)))
                if message.contains("not awaiting acknowledgment")
        ),
        "acknowledging a failed run must be rejected: {ack_result:?}"
    );
    // 图恢复通道的旧动作同样 fail-closed：该 run 没有 graph checkpoint，
    // 只能回答 not found（graph.rs:1062），不会借恢复名义重放副作用。
    let resume_tool_result = facade.resume_tool(accepted.run_id.clone(), true).await;
    assert!(
        matches!(
            &resume_tool_result,
            claw_runtime::GraphOutcome::Failed(message) if message.contains("not found")
        ),
        "the graph recovery lane must fail closed for a revoked run: {resume_tool_result:?}"
    );

    // 失权后有效副作用为 0 次：provider 不再重入、工具不再执行、
    // 租约不因拒绝路径重新出现、持久化账本一字不动。
    assert_eq!(
        provider.calls.load(Ordering::Acquire),
        2,
        "the revoked run must not re-enter the provider"
    );
    assert_eq!(
        tool.calls.load(Ordering::Acquire),
        1,
        "the revoked run must not execute any further side effect"
    );
    assert_eq!(
        facade.controller().active_lease_count(),
        0,
        "the rejected old-action attempts must not re-acquire a lease"
    );
    let after = services
        .session_manager()
        .get_request_by_run(RUNTIME_NAMESPACE, &accepted.run_id)
        .await
        .expect("durable lookup must succeed")
        .expect("the failed run must stay locatable");
    assert_eq!(after.lifecycle_state, before.lifecycle_state);
    assert_eq!(after.last_sequence, before.last_sequence);
    assert_eq!(after.ack_required, before.ack_required);
    let events_after = durable_events(&services, &accepted).await;
    assert_eq!(
        events_after.len(),
        events_before.len(),
        "rejected old-action attempts must not append durable events"
    );
}

/// 反例 5：失败与取消同时发生 → 并发提交终态按持久化次序唯一裁决。
/// 确定性次序：取消在 agent 仍停靠 provider 内时提交。取消路径先置
/// `control.cancelled`（`facade.rs:3165`）、调 `budget.cancel()`
/// （`facade.rs:3101`），再向 provider 发取消信号（`facade.rs:3222-3224`）；
/// agent 的等待器在信号上立即返回「run cancelled」
/// （`crates/claw-runtime/src/agent/mod.rs:285-298`），停靠的 provider 调用
/// 保持分离直到自然退出。`facade.cancel` 的 Ok 蕴含强制 `Cancelling` 投影已
/// 持久化（`facade.rs:2908-2914`）；终态 `Cancelled` 由已失权的 agent 退出时
/// 发布（`facade.rs:6610-6659`），对 provider-only 活跃 run 不由取消路径合成
/// （`facade.rs:3291-3303`）。放行分离的 provider 后，失败（Err）与取消在
/// 持久化次序上重叠：账本里 `Cancelling` 先于 `Cancelled`，失败尝试不产生
/// 第二个终态；重复取消按持久化记录幂等接受（`facade.rs:2754-2756`）。
/// （反向次序——Failed 先落库——需要反例 1 的缺失同步点，已在 notConstructable 登记。）
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn failure_and_cancel_concurrent_settle_single_terminal_by_persistence_order() {
    let (facade, services, _directory, provider, tool, budget) = assemble(false, false).await;
    let accepted = start_run(&facade, &budget, "failure-cancel-race").await;
    wait_for_calls(&provider.calls, 1, "provider must be parked inside chat").await;

    // 取消与失败并发提交：cancel 的 Ok 蕴含 Cancelling 投影已持久化
    // （facade.rs:2908-2914），失权信号已发出——agent 可能已把终态发布到
    // Cancelled，所以先钉住终态本身，持久化次序用账本事件的位置关系裁决。
    tokio::time::timeout(SETTLE, facade.cancel(&accepted.run_id, "race with failure"))
        .await
        .expect("cancel must settle inside the bound")
        .expect("the first cancel must be accepted");
    assert!(
        budget.is_cancelled(),
        "the cancellation path must revoke the task budget (the failure path does not)"
    );
    let cancelled = wait_for_durable_lifecycle(
        &services,
        &accepted.run_id,
        RunLifecycleState::Cancelled,
        "the cancelled run must settle durably after the revocation signal",
    )
    .await;
    // 分离的 provider 调用仍持有一个运行槽：放行让它自然退出，槽位才能清账。
    provider.release.add_permits(1);
    wait_for_lease_release(
        &facade,
        "the cancelled run's agent must settle and release its lease",
    )
    .await;

    let events = durable_events(&services, &accepted).await;
    // 持久化次序裁决：Cancelling 投影先于 Cancelled 终态落库（事件按
    // sequence 升序返回），唯一终态是 Cancelled，迟到的失败尝试不得持久化
    // 第二个终态。
    let cancelling_index = events
        .iter()
        .position(|event| event.state == RunLifecycleState::Cancelling)
        .unwrap_or_else(|| {
            panic!("the mandatory Cancelling projection must be durable: {events:?}")
        });
    let cancelled_index = events
        .iter()
        .position(|event| event.state == RunLifecycleState::Cancelled)
        .unwrap_or_else(|| panic!("the Cancelled terminal must be durable: {events:?}"));
    assert!(
        cancelling_index < cancelled_index,
        "the durable order must be Cancelling then Cancelled: {events:?}"
    );
    assert_eq!(
        terminal_state_count(&events),
        1,
        "the persisted terminal must be unique: {events:?}"
    );
    assert!(
        events
            .iter()
            .all(|event| event.state != RunLifecycleState::Failed),
        "the late failure attempt must not persist a second terminal: {events:?}"
    );
    assert!(!cancelled.ack_required);
    let record = services
        .session_manager()
        .get_request_by_run(RUNTIME_NAMESPACE, &accepted.run_id)
        .await
        .expect("durable lookup must succeed")
        .expect("the cancelled run must stay locatable");
    assert_eq!(record.lifecycle_state, RunLifecycleState::Cancelled);
    assert_eq!(record.last_sequence, cancelled.last_sequence);
    assert_eq!(provider.calls.load(Ordering::Acquire), 1);
    assert_eq!(tool.calls.load(Ordering::Acquire), 0);

    // 重复取消按持久化记录幂等接受，且不改写账本；确认仍被拒绝。
    tokio::time::timeout(SETTLE, facade.cancel(&accepted.run_id, "repeat cancel"))
        .await
        .expect("repeat cancel must settle inside the bound")
        .expect("a repeated cancel on a durably cancelled run must be accepted idempotently");
    let ack_result = facade.acknowledge(&accepted.run_id).await;
    assert!(
        matches!(
            &ack_result,
            Err(RuntimeFacadeError::Claw(ClawError::Config(message)))
                if message.contains("not awaiting acknowledgment")
        ),
        "acknowledging a cancelled run must be rejected: {ack_result:?}"
    );
    let events_after = durable_events(&services, &accepted).await;
    assert_eq!(
        events_after.len(),
        events.len(),
        "the repeated cancel must not append durable events"
    );
}

/// 反例 6：失败与 ack 同时发生 → 重复确认不改写终态。
/// 并发提交一次 acknowledge（与失败结算重叠），随后再重复两次：
/// `acknowledge_attempt` 每次重读持久化记录（`facade.rs:3750-3762`），
/// 非 ack-待决状态一律拒绝，终态保持 Failed、账本序号与事件数不变。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn failure_and_ack_concurrent_never_rewrite_terminal() {
    let (facade, services, _directory, provider, tool, budget) = assemble(false, false).await;
    let accepted = start_run(&facade, &budget, "failure-ack-race").await;
    wait_for_calls(&provider.calls, 1, "provider must be parked inside chat").await;

    // 与失败结算重叠地提交一次确认：无论账本读到 Running 还是 Failed，
    // 都必须被拒绝，且不得改写任何终态。
    let ack_facade = Arc::clone(&facade);
    let ack_run = accepted.run_id.clone();
    let ack_task = tokio::spawn(async move { ack_facade.acknowledge(&ack_run).await });
    provider.release.add_permits(1);
    let ack_result = tokio::time::timeout(SETTLE, ack_task)
        .await
        .expect("the racing ack attempt must finish inside the bound")
        .expect("the ack task must not panic");
    assert!(
        ack_result.is_err(),
        "an ack racing the failure must never succeed: {ack_result:?}"
    );

    // 失败终态落库并摘除控制块。
    let before = wait_for_durable_lifecycle(
        &services,
        &accepted.run_id,
        RunLifecycleState::Failed,
        "the scripted failure must settle durably",
    )
    .await;
    let events = durable_events(&services, &accepted).await;
    assert_eq!(
        terminal_state_count(&events),
        1,
        "exactly one persisted terminal state is allowed: {events:?}"
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| event.state == RunLifecycleState::Failed)
            .count(),
        1,
        "exactly one durable Failed projection is allowed: {events:?}"
    );
    assert!(!before.ack_required, "a failed run is never ack-pending");

    // 重复确认：每次都按持久化记录拒绝，终态不可逆、账本不动。
    for attempt in 0..2 {
        let result = facade.acknowledge(&accepted.run_id).await;
        assert!(
            matches!(
                &result,
                Err(RuntimeFacadeError::Claw(ClawError::Config(message)))
                    if message.contains("not awaiting acknowledgment")
            ),
            "repeated ack #{attempt} on a failed run must be rejected: {result:?}"
        );
    }
    let after = services
        .session_manager()
        .get_request_by_run(RUNTIME_NAMESPACE, &accepted.run_id)
        .await
        .expect("durable lookup must succeed")
        .expect("the failed run must stay locatable");
    assert_eq!(after.lifecycle_state, before.lifecycle_state);
    assert_eq!(after.last_sequence, before.last_sequence);
    assert_eq!(after.ack_required, before.ack_required);
    let events_after = durable_events(&services, &accepted).await;
    assert_eq!(
        events_after.len(),
        events.len(),
        "repeated acks must not append durable events"
    );
    assert!(
        events_after.iter().all(|event| !matches!(
            event.kind,
            RuntimeEventKind::Completed { .. } | RuntimeEventKind::AckRequired
        )),
        "no ack/completed projection may ever be written over the failed terminal"
    );
    assert_eq!(provider.calls.load(Ordering::Acquire), 1);
    assert_eq!(tool.calls.load(Ordering::Acquire), 0);
}
