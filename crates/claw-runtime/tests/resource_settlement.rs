//! 资源结算验收：测量「实际归还」而不是「登记删除」。
//!
//! 三个场景（全部只用公共 API 可观测面，不改生产代码）：
//! 1. 全部完成后静止归零：所有 run 完成、确认后，任务许可、运行时租约、
//!    存储预留、模型请求与登记表全部归零，关机无错，记录内存前后对照点。
//! 2. 取消后资源归还与退出状态一致：模型请求停在半途时取消。取消只停等待者
//!    （`crates/claw-runtime/src/agent/mod.rs:317-323`），退出状态必须在被取消
//!    的模型调用真实退出之前就落定为 Cancelled；随后测试放行该 detached 调用
//!    （`agent/process.rs:312-358`：future 在自己的 worker 里跑到真实退出），
//!    任务许可、租约、存储在它退出并完成依赖写之后全部归还。
//! 3. 注入不可终止任务：效果先落登记表再永久停在释放闸门上；取消先持久
//!    登记，无法终止的工作进入 RecoveryRequired（隔离中），副作用计数不得增长，
//!    新任务也无法让该资源再产生效果；隔离条目保留在登记表，统计不归零。
//!
//! 判定规则见 `support/resource_audit.rs` 的 `assert_quiescent` 与
//! `assert_isolated_verdict`。`worker_done_flag` / `agent_done_flag` 是
//! facade 私有字段（`crates/claw-runtime/src/facade.rs:398`、`:400`），
//! 集成测试不可读；worker 是否全部退出由 `shutdown()` 的租约排空、事件
//! 冲刷、slot 收敛与对账闸门（`facade.rs:4819-4856`）以「关机无错」的
//! 形式把关。

#[path = "support/resource_audit.rs"]
mod resource_audit;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use claw_api::{
    ChatRequest, ClawError, FunctionCall, Provider, Response, StreamChunk, Tool, ToolCall,
    ToolCompletionEvidence, ToolExecutionContext, ToolLimits, ToolLocalWorkLifetime, ToolOutput,
    ToolRecoveryCapabilities,
};
use claw_runtime::RuntimeFacadeError;
use serde_json::Value;
use tokio::sync::{Notify, Semaphore, watch};

use resource_audit::{
    AUDIT_THREAD, SettlementHarness, assert_effect_count_stable, assert_isolated_verdict,
    assert_memory_trend_bounded, assert_quiescent,
};

/// 模型请求计数：进入 `chat()` 记进入，future 被丢弃（完成或被取消中止）记退出。
#[derive(Default)]
struct ModelRequestCounter {
    entered: AtomicUsize,
    exited: AtomicUsize,
}

impl ModelRequestCounter {
    fn enter(&self) -> ModelRequestGuard<'_> {
        self.entered.fetch_add(1, Ordering::AcqRel);
        ModelRequestGuard { counter: self }
    }

    /// 未完成的模型请求数：进入未退出。
    fn in_flight(&self) -> usize {
        self.entered
            .load(Ordering::Acquire)
            .saturating_sub(self.exited.load(Ordering::Acquire))
    }
}

struct ModelRequestGuard<'a> {
    counter: &'a ModelRequestCounter,
}

impl Drop for ModelRequestGuard<'_> {
    fn drop(&mut self) {
        self.counter.exited.fetch_add(1, Ordering::AcqRel);
    }
}

/// 场景一：模型直接给出文字应答，run 正常走完。
struct SettleProvider {
    requests: Arc<ModelRequestCounter>,
}

#[async_trait]
impl Provider for SettleProvider {
    fn name(&self) -> &'static str {
        "audit-settle-provider"
    }

    async fn is_available(&self) -> bool {
        true
    }

    async fn chat(&self, _request: &ChatRequest) -> Result<Response, ClawError> {
        let _guard = self.requests.enter();
        Ok(Response {
            content: Some("settle-ok".to_string()),
            tool_calls: None,
            finish_reason: Some("stop".to_string()),
            usage: None,
        })
    }

    async fn stream_chat(
        &self,
        _request: &ChatRequest,
    ) -> Result<
        Box<dyn futures::Stream<Item = Result<StreamChunk, ClawError>> + Send + Unpin>,
        ClawError,
    > {
        Ok(Box::new(futures::stream::empty()))
    }

    async fn warmup(&self) -> Result<(), ClawError> {
        Ok(())
    }

    async fn models(&self) -> Result<Vec<String>, ClawError> {
        Ok(vec!["audit-settle-model".to_string()])
    }
}

/// 场景二：模型请求停在半途（`chat` 阻塞在测试持有的释放闸门上）。
/// 取消只停等待者；future 留在 detached worker 里，直到测试放行才真正退出
/// （`agent/mod.rs:317-323`、`agent/process.rs:312-358`）。
struct HeldModelProvider {
    held: watch::Receiver<bool>,
    requests: Arc<ModelRequestCounter>,
}

#[async_trait]
impl Provider for HeldModelProvider {
    fn name(&self) -> &'static str {
        "audit-held-model-provider"
    }

    async fn is_available(&self) -> bool {
        true
    }

    async fn chat(&self, _request: &ChatRequest) -> Result<Response, ClawError> {
        let _guard = self.requests.enter();
        let mut held = self.held.clone();
        while *held.borrow_and_update() {
            if held.changed().await.is_err() {
                break;
            }
        }
        Ok(Response {
            content: Some("held-model-released".to_string()),
            tool_calls: None,
            finish_reason: Some("stop".to_string()),
            usage: None,
        })
    }

    async fn stream_chat(
        &self,
        _request: &ChatRequest,
    ) -> Result<
        Box<dyn futures::Stream<Item = Result<StreamChunk, ClawError>> + Send + Unpin>,
        ClawError,
    > {
        Ok(Box::new(futures::stream::empty()))
    }

    async fn warmup(&self) -> Result<(), ClawError> {
        Ok(())
    }

    async fn models(&self) -> Result<Vec<String>, ClawError> {
        Ok(vec!["audit-held-model".to_string()])
    }
}

const TOOL_CALL_ROUNDS: usize = 2;

/// 场景三：前 `TOOL_CALL_ROUNDS` 次 chat 派发不可终止工具，之后直接结束，
/// 让被隔离资源拒绝后的新任务仍能正常收尾。
struct OneShotToolCallProvider {
    chats: AtomicUsize,
    requests: Arc<ModelRequestCounter>,
}

#[async_trait]
impl Provider for OneShotToolCallProvider {
    fn name(&self) -> &'static str {
        "audit-unending-provider"
    }

    async fn is_available(&self) -> bool {
        true
    }

    async fn chat(&self, _request: &ChatRequest) -> Result<Response, ClawError> {
        let _guard = self.requests.enter();
        if self.chats.fetch_add(1, Ordering::AcqRel) < TOOL_CALL_ROUNDS {
            return Ok(Response {
                content: None,
                tool_calls: Some(vec![ToolCall {
                    id: UNENDING_CALL_ID.to_string(),
                    function: FunctionCall {
                        name: UNENDING_TOOL.to_string(),
                        arguments: "{}".to_string(),
                    },
                }]),
                finish_reason: Some("tool_calls".to_string()),
                usage: None,
            });
        }
        Ok(Response {
            content: Some("second-run-done".to_string()),
            tool_calls: None,
            finish_reason: Some("stop".to_string()),
            usage: None,
        })
    }

    async fn stream_chat(
        &self,
        _request: &ChatRequest,
    ) -> Result<
        Box<dyn futures::Stream<Item = Result<StreamChunk, ClawError>> + Send + Unpin>,
        ClawError,
    > {
        Ok(Box::new(futures::stream::empty()))
    }

    async fn warmup(&self) -> Result<(), ClawError> {
        Ok(())
    }

    async fn models(&self) -> Result<Vec<String>, ClawError> {
        Ok(vec!["audit-unending-model".to_string()])
    }
}

const UNENDING_TOOL: &str = "unending_effect";
const UNENDING_RESOURCE: &str = "audit-unending-device";
const UNENDING_CALL_ID: &str = "unending-call";
/// 与 `execution_recovery_contract.rs` 的 facade 取消实验一致：取消先于
/// 工具超时发生；取消登记不能冒充工具退出，超时后验证真实隔离。
const UNENDING_TOOL_TIMEOUT_MS: u64 = 5_000;

/// 场景三注入的不可终止工具：先把效果写入登记表，再永久停在释放闸门上。
/// 整个测试从不释放它 —— 本地 future 不可完成，属于「不可终止任务」。
struct UnendingEffectTool {
    calls: AtomicUsize,
    effects: AtomicUsize,
    effect_records: std::sync::Mutex<Vec<String>>,
    started: Notify,
    release: Semaphore,
}

impl UnendingEffectTool {
    fn new() -> Self {
        Self {
            calls: AtomicUsize::new(0),
            effects: AtomicUsize::new(0),
            effect_records: std::sync::Mutex::new(Vec::new()),
            started: Notify::new(),
            release: Semaphore::new(0),
        }
    }

    fn effect_records(&self) -> Vec<String> {
        self.effect_records
            .lock()
            .expect("效果登记表锁不应中毒")
            .clone()
    }
}

#[async_trait]
impl Tool for UnendingEffectTool {
    fn name(&self) -> &str {
        UNENDING_TOOL
    }

    fn description(&self) -> &str {
        "audit-only effectful tool that never terminates"
    }

    fn parameters(&self) -> Value {
        serde_json::json!({"type": "object"})
    }

    fn limits(&self) -> ToolLimits {
        ToolLimits {
            timeout_ms: UNENDING_TOOL_TIMEOUT_MS,
            max_concurrency: 1,
            ..ToolLimits::default()
        }
    }

    fn physical_resource(&self) -> Option<&str> {
        Some(UNENDING_RESOURCE)
    }

    fn recovery_capabilities_for(&self, _arguments: &Value) -> ToolRecoveryCapabilities {
        ToolRecoveryCapabilities {
            local_work: ToolLocalWorkLifetime::FutureOwnsWork,
            completion: ToolCompletionEvidence::ExecutionFinished,
            ..ToolRecoveryCapabilities::default()
        }
    }

    async fn execute(&self, _arguments: Value) -> claw_api::Result<String> {
        Err(ClawError::Tool(
            "unending tool requires the trusted context path".to_string(),
        ))
    }

    async fn execute_output_with_context(
        &self,
        _arguments: Value,
        context: &ToolExecutionContext,
    ) -> claw_api::Result<ToolOutput> {
        let attempt = self.calls.fetch_add(1, Ordering::AcqRel) + 1;
        {
            let mut records = self.effect_records.lock().expect("效果登记表锁不应中毒");
            records.push(format!(
                "run={:?} action={} attempt={attempt}",
                context.run_id, context.action_id
            ));
        }
        self.effects.fetch_add(1, Ordering::AcqRel);
        self.started.notify_one();
        let permit = self
            .release
            .acquire()
            .await
            .map_err(|_| ClawError::ResourceLimit("unending tool closed".to_string()))?;
        drop(permit);
        Ok(ToolOutput::text("unreachable"))
    }
}

/// 场景一：全部完成后静止归零。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn all_runs_completed_then_resources_settle_to_zero() {
    let _serial = resource_audit::hold_scenario_lock().await;
    let requests = Arc::new(ModelRequestCounter::default());
    let provider: Arc<dyn Provider> = Arc::new(SettleProvider {
        requests: Arc::clone(&requests),
    });
    let harness = SettlementHarness::start(provider, Vec::new()).await;
    let baseline = harness.observe("scenario1-baseline").await;
    let baseline_storage = baseline.storage.clone();

    const RUNS: usize = 3;
    let mut accepted = Vec::with_capacity(RUNS);
    for index in 0..RUNS {
        let thread = format!("{AUDIT_THREAD}-{index}");
        harness.ensure_thread(&thread).await;
        accepted.push(
            harness
                .start_run(&thread, &format!("settle-request-{index}"), "结算场景")
                .await,
        );
    }
    for run in &accepted {
        harness
            .wait_for_run_state(
                &run.run_id,
                claw_api::RunLifecycleState::CompletedPendingAck,
            )
            .await;
    }

    harness.wait_for_slots_released().await;
    let during = harness.observe("scenario1-completed-pending-ack").await;
    assert_eq!(
        during.used_run_slots(),
        0,
        "终态运行必须先释放任务许可，再等待确认"
    );
    assert_eq!(
        during.lifecycle_active_runs, 0,
        "终态运行不得再出现在活动投影里"
    );
    assert_eq!(requests.in_flight(), 0, "已完成的模型请求必须全部退出");
    for run in &accepted {
        harness
            .facade
            .acknowledge(&run.run_id)
            .await
            .expect("已完成运行应当可以确认");
    }

    harness.wait_for_storage_settled(&baseline_storage).await;
    let settled = harness.observe("scenario1-settled").await;
    assert_quiescent(&settled, &[], requests.in_flight(), &baseline_storage);
    assert!(
        settled.runs.is_empty(),
        "确认后登记表必须清空：{:?}",
        settled.runs
    );
    assert_memory_trend_bounded(&baseline.memory, &settled.memory, "场景一结算");

    harness
        .facade
        .shutdown()
        .await
        .expect("静止状态下必须能无错关机（worker 全部退出、事件全部落库）");
    // 关机已关闭共享连接池：登记表改用独立连接按同一谓词重读。
    let closed = harness.observe_after_shutdown("scenario1-closed").await;
    assert_quiescent(&closed, &[], requests.in_flight(), &baseline_storage);
    assert!(
        closed.runs.is_empty(),
        "关机后登记表必须为空：{:?}",
        closed.runs
    );
    harness
        .services
        .shutdown()
        .await
        .expect("共享运行时应当停止");
}

/// 场景二：取消后资源归还与退出状态一致。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelled_run_returns_resources_and_exits_cancelled() {
    let _serial = resource_audit::hold_scenario_lock().await;
    let requests = Arc::new(ModelRequestCounter::default());
    // 测试持有发送端，provider 持有订阅端：放行动作由测试显式执行，
    // 模拟「被取消调用的模型请求最终在自己的 worker 里真实退出」。
    let (held, _held_probe) = watch::channel(true);
    let provider: Arc<dyn Provider> = Arc::new(HeldModelProvider {
        held: held.subscribe(),
        requests: Arc::clone(&requests),
    });
    let harness = SettlementHarness::start(provider, Vec::new()).await;
    let baseline = harness.observe("scenario2-baseline").await;
    let baseline_storage = baseline.storage.clone();

    let thread = format!("{AUDIT_THREAD}-cancel");
    harness.ensure_thread(&thread).await;
    let run = harness
        .start_run(&thread, "cancel-request", "取消场景")
        .await;
    harness
        .wait_for_run_state(&run.run_id, claw_api::RunLifecycleState::Running)
        .await;
    tokio::time::timeout(resource_audit::SETTLE_TIMEOUT, async {
        while requests.entered.load(Ordering::Acquire) == 0 {
            tokio::time::sleep(resource_audit::SETTLE_POLL).await;
        }
    })
    .await
    .expect("模型请求应当已经进入 provider");

    let during = harness.observe("scenario2-model-parked").await;
    assert_eq!(
        during.used_run_slots(),
        1,
        "运行中的任务必须占用一个任务许可"
    );
    assert_eq!(
        during.run_capacity_limit(),
        resource_audit::AUDIT_RUN_CAPACITY,
        "审计运行时的许可上限应当来自装配配置"
    );
    assert_eq!(requests.in_flight(), 1, "被 hold 的模型请求必须仍在半途");
    let entry = during.run(&run.run_id).expect("运行中的 run 必须在登记表");
    assert_eq!(
        entry.state,
        claw_api::RunLifecycleState::Running,
        "取消前 run 必须处于运行态：{:?}",
        entry.state
    );

    harness
        .facade
        .cancel(&run.run_id, "资源审计取消")
        .await
        .expect("取消应当成立（durable Cancelling/Cancelled 投影已结算）");
    // 退出状态必须在放行 detached 模型调用之前就已落定：agent worker 收到
    // 取消信号即发布终态（facade.rs:6620-6655），不等待 provider future。
    harness
        .wait_for_run_state(&run.run_id, claw_api::RunLifecycleState::Cancelled)
        .await;
    let exit = harness
        .facade
        .get_run_snapshot(&run.run_id)
        .await
        .expect("取消后的退出快照必须可读");
    assert_eq!(
        exit.state,
        claw_api::RunLifecycleState::Cancelled,
        "退出状态必须与取消一致，而不是 Completed/Failed：{:?}",
        exit.state
    );
    assert_eq!(
        requests.in_flight(),
        1,
        "取消只停等待者：detached 模型调用此刻必须仍在真实运行"
    );
    let parked = harness.observe("scenario2-cancelled-detached").await;
    assert_eq!(
        parked.used_run_slots(),
        1,
        "detached 模型调用的 work reservation 必须继续持有任务许可（facade.rs:4835-4842 的归还时机），这不是泄漏"
    );

    // 放行：被取消的模型调用在自己的 worker 里跑完并完成依赖写，许可与
    // 存储随之归还（claw-api/src/budget.rs:929-932 的 WorkState::drop）。
    held.send_replace(false);
    tokio::time::timeout(resource_audit::SETTLE_TIMEOUT, async {
        while requests.in_flight() != 0 {
            tokio::time::sleep(resource_audit::SETTLE_POLL).await;
        }
    })
    .await
    .expect("放行后的模型调用应当已经真实退出");
    harness.wait_for_slots_released().await;
    harness.wait_for_storage_settled(&baseline_storage).await;

    let settled = harness.observe("scenario2-cancelled").await;
    assert_quiescent(&settled, &[], requests.in_flight(), &baseline_storage);
    let settled_exit = harness
        .facade
        .get_run_snapshot(&run.run_id)
        .await
        .expect("结算后的退出快照必须可读");
    assert_eq!(
        settled_exit.state,
        claw_api::RunLifecycleState::Cancelled,
        "资源全部归还后退出状态必须仍是 Cancelled：{:?}",
        settled_exit.state
    );
    assert_memory_trend_bounded(&baseline.memory, &settled.memory, "场景二取消结算");

    harness
        .facade
        .shutdown()
        .await
        .expect("取消归零后必须能无错关机");
    // 关机已关闭共享连接池：登记表改用独立连接按同一谓词重读。
    let closed = harness.observe_after_shutdown("scenario2-closed").await;
    assert_quiescent(&closed, &[], requests.in_flight(), &baseline_storage);
    assert!(
        closed.runs.is_empty(),
        "关机后登记表必须为空：{:?}",
        closed.runs
    );
    harness
        .services
        .shutdown()
        .await
        .expect("共享运行时应当停止");
}

/// 场景三：注入不可终止任务 —— 隔离判定 + 无副作用增长 + 登记不删。
///
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn injected_unterminable_task_is_isolated_without_side_effect_growth() {
    let _serial = resource_audit::hold_scenario_lock().await;
    let requests = Arc::new(ModelRequestCounter::default());
    let tool = Arc::new(UnendingEffectTool::new());
    let provider: Arc<dyn Provider> = Arc::new(OneShotToolCallProvider {
        chats: AtomicUsize::new(0),
        requests: Arc::clone(&requests),
    });
    let harness =
        SettlementHarness::start(provider, vec![Arc::clone(&tool) as Arc<dyn Tool>]).await;
    let baseline = harness.observe("scenario3-baseline").await;
    let baseline_storage = baseline.storage.clone();

    // 注入：效果先落登记表，再永久停在释放闸门上。
    let thread = format!("{AUDIT_THREAD}-unending");
    harness.ensure_thread(&thread).await;
    let injected = harness
        .start_run(&thread, "unending-request", "不可终止任务注入")
        .await;
    tokio::time::timeout(resource_audit::SETTLE_TIMEOUT, tool.started.notified())
        .await
        .expect("不可终止工具应当开始执行");
    assert_eq!(
        tool.calls.load(Ordering::Acquire),
        1,
        "不可终止工具必须恰好被调用一次"
    );
    assert_eq!(
        tool.effects.load(Ordering::Acquire),
        1,
        "效果必须在隔离判定前恰好发生一次"
    );

    // 取消先登记；工具仍在运行，不能据此宣称已终结或归还许可。
    let registration = tokio::time::timeout(
        resource_audit::SETTLE_TIMEOUT,
        harness.facade.cancel(&injected.run_id, "隔离判定取消"),
    )
    .await
    .expect("取消应答必须在期限内返回");
    registration.expect("在途取消必须持久登记");
    let cancelling = harness
        .services
        .session_manager()
        .get_request_by_run("runtime", &injected.run_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        cancelling.lifecycle_state,
        claw_api::RunLifecycleState::Cancelling
    );
    assert_eq!(cancelling.trace_id, injected.trace_id);
    assert!(cancelling.budget.unwrap().cancelled);
    assert!(cancelling.recovery_action.is_none());
    let parked = harness.observe("scenario3-cancelling").await;
    assert_eq!(parked.used_run_slots(), 1, "未退出工具必须继续持有许可");
    harness
        .wait_for_run_state(
            &injected.run_id,
            claw_api::RunLifecycleState::RecoveryRequired,
        )
        .await;
    let refusal = harness
        .facade
        .cancel(&injected.run_id, "重复隔离取消")
        .await;
    let original_run = format!("agent:{}:tool:{UNENDING_CALL_ID}", injected.trace_id);
    assert!(
        matches!(
            refusal,
            Err(RuntimeFacadeError::Claw(ClawError::RecoveryRequired { ref run_id, ref action_id, .. }))
                if run_id == &original_run && action_id == UNENDING_CALL_ID
        ),
        "已隔离的取消必须返回原动作恢复身份：{refusal:?}"
    );

    // 隔离判定：run 仍在册、带恢复标记、物理资源被标记隔离。
    let isolated = harness.observe("scenario3-isolated").await;
    assert_isolated_verdict(&isolated, &injected.run_id);
    assert_eq!(
        isolated.recovery.isolated_physical_resources, 1,
        "不可终止任务的物理资源必须被标记隔离：{:?}",
        isolated.recovery
    );
    assert_effect_count_stable(&tool.effects, "隔离后效果计数").await;

    // 隔离期间系统仍能接纳新任务，但被隔离资源不能再产生任何效果。
    let second_thread = format!("{AUDIT_THREAD}-second");
    harness.ensure_thread(&second_thread).await;
    let second = harness
        .start_run(&second_thread, "second-request", "隔离后新任务")
        .await;
    tokio::time::timeout(resource_audit::SETTLE_TIMEOUT, async {
        loop {
            let snapshot = harness
                .facade
                .get_run_snapshot(&second.run_id)
                .await
                .expect("新任务登记必须保持可读");
            if snapshot.state.is_terminal() {
                println!(
                    "second_run_exit run_id={} state={:?}",
                    second.run_id, snapshot.state
                );
                if snapshot.state == claw_api::RunLifecycleState::CompletedPendingAck {
                    harness
                        .facade
                        .acknowledge(&second.run_id)
                        .await
                        .expect("确认后的新任务应当可以确认");
                }
                return;
            }
            tokio::time::sleep(resource_audit::SETTLE_POLL).await;
        }
    })
    .await
    .expect("新任务应当在期限内到达终态");
    assert_eq!(
        tool.calls.load(Ordering::Acquire),
        1,
        "隔离后不允许产生第二次工具调用"
    );
    assert_eq!(
        tool.effects.load(Ordering::Acquire),
        1,
        "隔离后不允许产生第二次副作用"
    );
    assert_eq!(
        tool.effect_records().len(),
        1,
        "效果登记表必须保留唯一一条记录（禁止删表归零的证据）"
    );

    // 收尾：隔离条目保留在登记表，其余资源随确认归还。
    let settled = harness.observe("scenario3-settled").await;
    assert_quiescent(
        &settled,
        &[injected.run_id.as_str()],
        requests.in_flight(),
        &baseline_storage,
    );
    assert_eq!(
        settled.recovery.isolated_physical_resources, 1,
        "结算后隔离标记必须保留在台账里（运行时不靠删表归零）：{:?}",
        settled.recovery
    );
    assert_effect_count_stable(&tool.effects, "结算后效果计数").await;
    // 说明：注入的不可终止任务的 tool future 永不退出，它的 work reservation
    // 持有任务许可（kernel 把 admission permit 挂为 work lifetime，
    // execution.rs:726-736；许可随最后一个 work reservation 释放，
    // claw-api/src/budget.rs:929-932）。关机对账要求 run_slots 归零
    // （facade.rs:4839-4856），其结果取决于这个永不退出的 future，因此本
    // 场景不断言关机，如实停在隔离态并保留登记；关机对 RecoveryRequired
    // 本身按「操作员暂停」处理（facade.rs:4560-4570），会保留 durable
    // 记录而不删登记。
}
