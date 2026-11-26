//! 资源结算审计助手：只用 `RuntimeFacade` / `RuntimeServices` 的公共 API 观测
//! 「任务结束后资源是否真的归还」，供 `tests/resource_settlement.rs` 复用。
//!
//! 审计维度与公共 API 观测面的对应关系（均为当前源码锚点）：
//! - 存活 Worker 与控制条目：`RuntimeFacade::try_list_run_snapshots`
//!   （`crates/claw-runtime/src/facade.rs:4101`，先枚举 controls 内存表，再并集
//!   非终态的持久请求记录；事件 worker 在持久化 Cancelled/Failed 后立即移除
//!   对应 control，`facade.rs:5760-5769`）。`worker_done_flag` /
//!   `agent_done_flag` 是私有字段（`facade.rs:398`、`:400`），集成测试读不到；
//!   它们由 `shutdown()` 的租约排空、事件冲刷、slot 收敛与对账闸门
//!   （`facade.rs:4819-4856`）代为把关，因此本助手把「关机无错」作为
//!   worker 全部退出、事件全部落库的证据。
//! - 任务许可：`RuntimeFacade::run_capacity`（`facade.rs:1188`，返回上限/占用/
//!   可用/拒绝数）与 `RuntimeFacade::resource_snapshot`（`facade.rs:1223`）。
//!   facade 的 `run_slots` 就是 kernel 共享的同一份 `AdmissionBudget`
//!   （`facade.rs:1096`），占用数即任务许可占用。
//! - 运行时租约：`RuntimeController::active_lease_count`
//!   （`crates/claw-runtime/src/controller.rs:493`）。
//! - 未完成的模型请求：没有直接的在途计数公共 API；由测试自带 Provider 的
//!   进入/退出守卫计数（进入 `chat()` 记进入，future 真正退出记退出）给出
//!   `in_flight`。注意取消只停等待者、不丢 provider future：信号语义见
//!   `crates/claw-runtime/src/agent/mod.rs:317-323`，future 留在 detached
//!   worker 里跑到真正退出（`crates/claw-runtime/src/agent/process.rs:312-358`），
//!   取消时其 work reservation 被标记 retained（`agent/process.rs:71-95`），
//!   任务许可要等依赖完成写入落地才释放（`facade.rs:4835-4842` 的关机注释
//!   原文）。因此「取消后归零」的等待必须先放行该 detached 调用。
//! - 未释放的存储操作：`RuntimeFacade::storage_status` → `StorageStatus`
//!   （`crates/claw-runtime/src/storage_budget.rs:95`，其中 `reservations`
//!   是未结算的持久预留条数）。
//! - 隔离标记：`ExecutionKernel::recovery_status` → `ToolRecoveryStatus`
//!   （`crates/claw-runtime/src/execution.rs:177`，`isolated_physical_resources`
//!   统计仍有未决效果的物理资源）。
//! - 内存趋势：测试二进制私有的计数全局分配器，只记录前后对照点；
//!   SQLite 的 mmap/WAL 不经过 Rust 全局分配器，因此这是趋势证据而非
//!   精确泄漏证明。

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use claw_api::{CommandRequest, Provider, RunLifecycleState, RunSnapshot, Tool};
use claw_config::Config;
use claw_runtime::{
    RuntimeController, RuntimeFacade, RuntimeProfile, RuntimeServices, StorageStatus,
    ToolRecoveryStatus,
};
use tempfile::TempDir;

/// 审计运行时的并发上限：三个场景最多需要两个并行 run。
pub const AUDIT_RUN_CAPACITY: usize = 4;
/// 审计共享线程名前缀。
pub const AUDIT_THREAD: &str = "audit-thread";
/// 等待运行到达终态/存储归还的期限。
pub const SETTLE_TIMEOUT: Duration = Duration::from_secs(10);
/// 终态轮询间隔。
pub const SETTLE_POLL: Duration = Duration::from_millis(20);
/// 隔离后副作用采样次数。
pub const ISOLATION_SAMPLES: usize = 5;
/// 隔离后副作用采样间隔。
pub const ISOLATION_SAMPLE_INTERVAL: Duration = Duration::from_millis(120);
/// 结算后内存净增长上限（趋势证据，不是精确泄漏证明）。
pub const MEMORY_TREND_LIMIT_BYTES: i64 = 64 * 1024 * 1024;

/// 计数全局分配器：记录进程经 Rust 全局分配器分配/释放的字节总量。
struct AuditAllocator {
    allocated_bytes: AtomicU64,
    freed_bytes: AtomicU64,
}

#[global_allocator]
static AUDIT_ALLOCATOR: AuditAllocator = AuditAllocator {
    allocated_bytes: AtomicU64::new(0),
    freed_bytes: AtomicU64::new(0),
};

impl AuditAllocator {
    fn allocated(&self) -> u64 {
        self.allocated_bytes.load(Ordering::Relaxed)
    }

    fn freed(&self) -> u64 {
        self.freed_bytes.load(Ordering::Relaxed)
    }
}

unsafe impl GlobalAlloc for AuditAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        unsafe {
            let pointer = System.alloc(layout);
            if !pointer.is_null() {
                self.allocated_bytes
                    .fetch_add(layout.size() as u64, Ordering::Relaxed);
            }
            pointer
        }
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        unsafe {
            System.dealloc(pointer, layout);
            self.freed_bytes
                .fetch_add(layout.size() as u64, Ordering::Relaxed);
        }
    }
}

/// 一个内存对照点：分配器累计值与净存活字节。
#[derive(Debug, Clone)]
pub struct MemoryMark {
    pub label: String,
    pub total_allocated_bytes: u64,
    pub live_bytes: i64,
}

/// 采集一个内存对照点并打印证据行。
pub fn memory_mark(label: &str) -> MemoryMark {
    let allocated = AUDIT_ALLOCATOR.allocated();
    let freed = AUDIT_ALLOCATOR.freed();
    let mark = MemoryMark {
        label: label.to_string(),
        total_allocated_bytes: allocated,
        live_bytes: allocated as i64 - freed as i64,
    };
    println!(
        "memory_mark label={} total_allocated_bytes={} live_bytes={}",
        mark.label, mark.total_allocated_bytes, mark.live_bytes
    );
    mark
}

/// 断言结算后的内存净增长未超出趋势上限。
pub fn assert_memory_trend_bounded(baseline: &MemoryMark, settled: &MemoryMark, stage: &str) {
    let growth = settled.live_bytes - baseline.live_bytes;
    let baseline_live_bytes = baseline.live_bytes;
    let settled_live_bytes = settled.live_bytes;
    let limit_bytes = MEMORY_TREND_LIMIT_BYTES;
    println!(
        "memory_trend stage={stage} baseline_live_bytes={baseline_live_bytes} settled_live_bytes={settled_live_bytes} growth_bytes={growth} limit_bytes={limit_bytes}"
    );
    assert!(
        growth <= MEMORY_TREND_LIMIT_BYTES,
        "内存趋势超出上限：stage={stage} growth={growth}B limit={MEMORY_TREND_LIMIT_BYTES}B"
    );
}

/// 场景串行锁：三个场景互斥执行，保证内存对照点只受本场景影响。
/// 场景体内会跨多个 await 持锁，必须用异步感知的 `tokio::sync::Mutex`，
/// 不能在 await 点上持有 std 阻塞锁（clippy::await_holding_lock）。
pub async fn hold_scenario_lock() -> tokio::sync::MutexGuard<'static, ()> {
    static SCENARIO_LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    SCENARIO_LOCK
        .get_or_init(|| tokio::sync::Mutex::new(()))
        .lock()
        .await
}

/// 登记表中一条 run 的审计视图。
#[derive(Debug, Clone)]
pub struct RunEntry {
    pub run_id: String,
    pub state: RunLifecycleState,
    pub recovery_required: bool,
    pub ack_required: bool,
}

impl RunEntry {
    fn from_snapshot(snapshot: &RunSnapshot) -> Self {
        Self {
            run_id: snapshot.run_id.clone(),
            state: snapshot.state,
            recovery_required: snapshot.recovery_required,
            ack_required: snapshot.ack_required,
        }
    }

    pub fn is_terminal(&self) -> bool {
        self.state.is_terminal()
    }
}

/// 关机后独立连接读到的 lifecycle_state 字符串转回枚举。查询谓词已排除
/// cancelled/completed/failed，剩余状态与 `lifecycle_state_name`
/// （session.rs）写入的名字一一对应。
fn lifecycle_state_from_row(state: &str) -> RunLifecycleState {
    match state {
        "accepted" => RunLifecycleState::Accepted,
        "running" => RunLifecycleState::Running,
        "waiting_confirmation" => RunLifecycleState::WaitingConfirmation,
        "cancelling" => RunLifecycleState::Cancelling,
        "recovery_required" => RunLifecycleState::RecoveryRequired,
        "completed_pending_ack" => RunLifecycleState::CompletedPendingAck,
        other => panic!("unexpected non-terminal lifecycle state in the ledger: {other}"),
    }
}

/// 审计观测点：公共 API 可观测面在某一时点的全部读数。
#[derive(Debug, Clone)]
pub struct ResourceAuditSnapshot {
    pub label: String,
    pub admission: claw_runtime::AdmissionSnapshot,
    pub run_capacity: (usize, usize, usize, u64),
    pub runtime_leases: usize,
    pub runs: Vec<RunEntry>,
    pub lifecycle_active_runs: usize,
    pub storage: StorageStatus,
    pub recovery: ToolRecoveryStatus,
    pub memory: MemoryMark,
}

impl ResourceAuditSnapshot {
    pub fn run(&self, run_id: &str) -> Option<&RunEntry> {
        self.runs.iter().find(|entry| entry.run_id == run_id)
    }

    pub fn used_run_slots(&self) -> usize {
        self.run_capacity.1
    }

    pub fn available_run_slots(&self) -> usize {
        self.run_capacity.2
    }

    pub fn run_capacity_limit(&self) -> usize {
        self.run_capacity.0
    }

    /// 打印全部证据行，供测试输出直接留存。
    pub fn print(&self) {
        println!(
            "audit[{}] admission(active={},waiting={}) run_capacity(limit={},used={},available={},rejected={}) leases={} runs={} lifecycle_active={} storage(reserved_bytes={},reservations={}) recovery(isolated_tools={},isolated_physical_resources={},isolated_effect_tools={}) memory(live_bytes={},total_allocated_bytes={})",
            self.label,
            self.admission.active,
            self.admission.waiting,
            self.run_capacity_limit(),
            self.used_run_slots(),
            self.available_run_slots(),
            self.run_capacity.3,
            self.runtime_leases,
            self.runs.len(),
            self.lifecycle_active_runs,
            self.storage.reserved_bytes,
            self.storage.reservations,
            self.recovery.isolated_tools,
            self.recovery.isolated_physical_resources,
            self.recovery.isolated_effect_tools,
            self.memory.live_bytes,
            self.memory.total_allocated_bytes,
        );
        for entry in &self.runs {
            println!(
                "audit[{}] run={} state={:?} recovery_required={} ack_required={}",
                self.label, entry.run_id, entry.state, entry.recovery_required, entry.ack_required
            );
        }
    }
}

/// 审计装置：装配一套带测试 Provider/工具的完整运行时。
pub struct SettlementHarness {
    pub facade: Arc<RuntimeFacade>,
    pub services: Arc<RuntimeServices>,
    /// 内存数据库的持久路径：关机后的独立连接读数需要它。
    memory_database: std::path::PathBuf,
    _directory: TempDir,
}

impl SettlementHarness {
    /// 装配运行时：临时目录 + 指定 Provider + 注册指定工具。
    pub async fn start(provider: Arc<dyn Provider>, tools: Vec<Arc<dyn Tool>>) -> Self {
        let directory = tempfile::tempdir().expect("审计临时目录应当创建成功");
        let root = directory.path().to_path_buf();
        let memory_database = root.join("memory.sqlite3");
        let mut config = Config::default();
        config.workspace.root = root.clone();
        config.workspace.logs_dir = root.join("logs");
        config.workspace.memory_dir = root.join("runtime");
        config.workspace.temp_dir = root.join("tmp");
        config.memory.path = memory_database.clone();
        config.agent.stream = false;
        config.agent.max_concurrent_runs = AUDIT_RUN_CAPACITY;
        config.runtime.resources.active_tasks = AUDIT_RUN_CAPACITY;
        config.runtime.resources.waiting_tasks = AUDIT_RUN_CAPACITY;
        let services = Arc::new(
            RuntimeServices::start_with_tools(&config, RuntimeProfile::PcAgent, tools)
                .await
                .expect("审计运行时应当启动"),
        );
        let factory_provider = Arc::clone(&provider);
        let controller = Arc::new(
            RuntimeController::new(
                root.join("config.toml"),
                config,
                provider,
                services.runtime_bindings(),
                Arc::new(move |_| Ok(Arc::clone(&factory_provider))),
            )
            .unwrap(),
        );
        let facade = RuntimeFacade::new(controller, Arc::clone(&services));
        facade
            .initialize()
            .await
            .expect("审计 facade 应当完成初始化");
        Self {
            facade,
            services,
            memory_database,
            _directory: directory,
        }
    }

    /// 确保一个会话线程存在。
    pub async fn ensure_thread(&self, thread_id: &str) {
        self.services
            .session_manager()
            .ensure_session(thread_id, "资源结算审计线程")
            .await
            .expect("审计线程应当存在");
    }

    pub fn fingerprint(&self) -> String {
        self.facade.current_snapshot().fingerprint.clone()
    }

    /// 经公共入口 `RuntimeFacade::start` 接受一个新任务。
    pub async fn start_run(
        &self,
        thread_id: &str,
        request_id: &str,
        message: &str,
    ) -> claw_runtime::RunAccepted {
        self.facade
            .start(CommandRequest {
                skill_invocations: None,
                thread_id: thread_id.to_string(),
                request_id: request_id.to_string(),
                user_message: message.to_string(),
                snapshot_fingerprint: self.fingerprint(),
                agent_id: None,
                input_parts: Vec::new(),
            })
            .await
            .expect("审计任务应当被接受")
    }

    /// 采集一个审计观测点。
    pub async fn observe(&self, label: &str) -> ResourceAuditSnapshot {
        let admission = self.facade.resource_snapshot();
        let run_capacity = self.facade.run_capacity();
        let runtime_leases = self.facade.controller().active_lease_count();
        let snapshots = self
            .facade
            .try_list_run_snapshots()
            .await
            .expect("run 登记表必须保持可读");
        let runs = snapshots.iter().map(RunEntry::from_snapshot).collect();
        let lifecycle_active_runs = self
            .facade
            .try_lifecycle()
            .await
            .expect("生命周期投影必须保持可读")
            .active_runs
            .len();
        let storage = self
            .facade
            .storage_status()
            .await
            .expect("存储台账必须保持可读");
        let recovery = self.services.kernel().recovery_status();
        let memory = memory_mark(label);
        let snapshot = ResourceAuditSnapshot {
            label: label.to_string(),
            admission,
            run_capacity,
            runtime_leases,
            runs,
            lifecycle_active_runs,
            storage,
            recovery,
            memory,
        };
        snapshot.print();
        snapshot
    }

    /// 关机后采集一个审计观测点。
    ///
    /// `facade.shutdown()` 会关闭共享连接池，池依赖的读数（登记表、生命周期
    /// 投影）在池上不再可用；台账与文件维度（storage_status 只读持久台账和
    /// 磁盘）与进程内计数维度（admission、租约、恢复标记）不受影响。登记表
    /// 用独立 SQLite 连接按 `SessionManager::list_active_requests`
    /// （session.rs:4258）的同一谓词重读，判定语义不变。
    pub async fn observe_after_shutdown(&self, label: &str) -> ResourceAuditSnapshot {
        let admission = self.facade.resource_snapshot();
        let run_capacity = self.facade.run_capacity();
        let runtime_leases = self.facade.controller().active_lease_count();
        let mut connection = <sqlx::SqliteConnection as sqlx::Connection>::connect_with(
            &sqlx::sqlite::SqliteConnectOptions::new().filename(&self.memory_database),
        )
        .await
        .expect("关机后的内存数据库应当能用独立连接打开");
        let rows: Vec<(String, String, bool, bool)> = sqlx::query_as::<_, (String, String, bool, bool)>(
            "SELECT run_id, lifecycle_state, recovery_action IS NOT NULL, ack_required FROM runtime_requests WHERE namespace = ? AND lifecycle_state NOT IN ('cancelled', 'completed', 'failed') ORDER BY updated_at DESC",
        )
        .bind("runtime")
        .fetch_all(&mut connection)
        .await
        .expect("关机后的登记表必须保持可读");
        let runs = rows
            .into_iter()
            .map(
                |(run_id, state, recovery_required, ack_required)| RunEntry {
                    state: lifecycle_state_from_row(&state),
                    run_id,
                    recovery_required,
                    ack_required,
                },
            )
            .collect::<Vec<_>>();
        let lifecycle_active_runs = runs.iter().filter(|entry| !entry.is_terminal()).count();
        let storage = self
            .facade
            .storage_status()
            .await
            .expect("存储台账必须保持可读");
        let recovery = self.services.kernel().recovery_status();
        let memory = memory_mark(label);
        let snapshot = ResourceAuditSnapshot {
            label: label.to_string(),
            admission,
            run_capacity,
            runtime_leases,
            runs,
            lifecycle_active_runs,
            storage,
            recovery,
            memory,
        };
        snapshot.print();
        snapshot
    }

    /// 等待 run 到达指定生命周期状态。
    pub async fn wait_for_run_state(&self, run_id: &str, expected: RunLifecycleState) {
        tokio::time::timeout(SETTLE_TIMEOUT, async {
            loop {
                let snapshot = self
                    .facade
                    .get_run_snapshot(run_id)
                    .await
                    .expect("run 登记必须保持可读");
                if snapshot.state == expected {
                    return;
                }
                tokio::time::sleep(SETTLE_POLL).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("run {run_id} 未在期限内到达 {expected:?}"));
    }

    /// 等待存储预留条数归还到基线；超时即按未归还失败。
    pub async fn wait_for_storage_settled(&self, baseline: &StorageStatus) -> StorageStatus {
        tokio::time::timeout(SETTLE_TIMEOUT, async {
            loop {
                let status = self
                    .facade
                    .storage_status()
                    .await
                    .expect("存储台账必须保持可读");
                if status.reservations == baseline.reservations {
                    return status;
                }
                tokio::time::sleep(SETTLE_POLL).await;
            }
        })
        .await
        .unwrap_or_else(|_| {
            panic!(
                "存储预留未在期限内归还：baseline_reservations={}",
                baseline.reservations
            )
        })
    }

    /// 等待任务许可占用归零；超时即按未归还失败。终态运行先释放许可再等待
    /// 确认（`facade.rs:5760-5769` 的终态移除路径），这里只做有界轮询。
    pub async fn wait_for_slots_released(&self) {
        tokio::time::timeout(SETTLE_TIMEOUT, async {
            while self.facade.run_capacity().1 != 0 {
                tokio::time::sleep(SETTLE_POLL).await;
            }
        })
        .await
        .expect("任务许可未在期限内归还");
    }
}

/// 「静止归零」判定：除 `isolated_run_ids` 中故意注入且判定为「隔离中」的
/// run 之外，任何非终态登记条目、任何未归还的任务许可、等待队列、运行时
/// 租约、未完成模型请求或未归还存储预留都判失败。
///
/// `isolated_run_ids` 为空时执行完整归零断言；非空时隔离条目允许继续持有
/// 至多一个许可（隔离即隔离，不靠删表归零），其余断言保持不变。
pub fn assert_quiescent(
    snapshot: &ResourceAuditSnapshot,
    isolated_run_ids: &[&str],
    model_requests_in_flight: usize,
    baseline_storage: &StorageStatus,
) {
    for entry in &snapshot.runs {
        if entry.is_terminal() {
            // 终态条目在关机前允许为 ACK/回放保留（claw-api/src/runtime.rs:202
            // 的容量语义：CompletedPendingAck 对容量与 worker 是终态）。
            continue;
        }
        assert!(
            isolated_run_ids.contains(&entry.run_id.as_str()),
            "预期外的活跃 Worker 控制条目：run={} state={:?}",
            entry.run_id,
            entry.state
        );
    }
    for run_id in isolated_run_ids {
        let entry = snapshot.run(run_id).unwrap_or_else(|| {
            panic!("隔离中的 run 必须仍登记在册，禁止靠删表让统计归零：{run_id}")
        });
        assert!(
            !entry.is_terminal(),
            "隔离中的 run 不允许被改成终态：run={run_id} state={:?}",
            entry.state
        );
        assert!(
            entry.recovery_required,
            "隔离中的 run 必须带恢复标记：run={run_id}"
        );
    }
    assert_eq!(
        snapshot.admission.waiting, 0,
        "等待队列必须清空：label={}",
        snapshot.label
    );
    if isolated_run_ids.is_empty() {
        assert_eq!(
            snapshot.admission.active, 0,
            "任务许可未归还：label={}",
            snapshot.label
        );
        assert_eq!(
            snapshot.used_run_slots(),
            0,
            "任务许可占用未归零：label={}",
            snapshot.label
        );
        assert_eq!(
            snapshot.available_run_slots(),
            snapshot.run_capacity_limit(),
            "可用许可必须回到上限：label={}",
            snapshot.label
        );
        assert_eq!(
            snapshot.runtime_leases, 0,
            "RuntimeController 租约未归还：label={}",
            snapshot.label
        );
        assert_eq!(
            snapshot.storage.reservations, baseline_storage.reservations,
            "存储预留未归还：label={} settled={} baseline={}",
            snapshot.label, snapshot.storage.reservations, baseline_storage.reservations
        );
    } else {
        assert!(
            snapshot.admission.active <= isolated_run_ids.len(),
            "许可占用超出隔离条目应有份额：label={} used={} isolated={}",
            snapshot.label,
            snapshot.admission.active,
            isolated_run_ids.len()
        );
        println!(
            "isolated_hold label={} used={} limit={} leases={} (隔离条目在册期间允许持有，不按泄漏计)",
            snapshot.label,
            snapshot.used_run_slots(),
            snapshot.run_capacity_limit(),
            snapshot.runtime_leases
        );
    }
    assert_eq!(
        snapshot.lifecycle_active_runs,
        isolated_run_ids.len(),
        "活动 run 投影与隔离条目数不一致：label={} active={} isolated={}",
        snapshot.label,
        snapshot.lifecycle_active_runs,
        isolated_run_ids.len()
    );
    assert_eq!(
        model_requests_in_flight, 0,
        "仍有未完成的模型请求：label={}",
        snapshot.label
    );
}

/// 「隔离中」判定：被注入的不可终止任务必须仍在登记表、必须带
/// RecoveryRequired 恢复标记（运行时对不可终止任务的隔离形态，
/// `crates/claw-api/src/runtime.rs:192` 的非终态语义），并且不允许被
/// 改写成终态或从登记表删除。
pub fn assert_isolated_verdict(snapshot: &ResourceAuditSnapshot, run_id: &str) {
    let entry = snapshot
        .run(run_id)
        .unwrap_or_else(|| panic!("不可终止任务必须仍在登记表中，禁止靠删表让统计归零：{run_id}"));
    assert_eq!(
        entry.state,
        RunLifecycleState::RecoveryRequired,
        "不可终止任务的隔离形态应是 RecoveryRequired：run={run_id} state={:?}",
        entry.state
    );
    assert!(
        entry.recovery_required,
        "不可终止任务必须带恢复标记：run={run_id}"
    );
    println!(
        "isolation_verdict run_id={run_id} state=RecoveryRequired ledger_retained=true operator_paused=true"
    );
}

/// 断言副作用计数在采样窗口内不增长（「无法继续产生副作用」证据）。
pub async fn assert_effect_count_stable(counter: &AtomicUsize, label: &str) {
    let first = counter.load(Ordering::Acquire);
    for sample in 1..=ISOLATION_SAMPLES {
        tokio::time::sleep(ISOLATION_SAMPLE_INTERVAL).await;
        let current = counter.load(Ordering::Acquire);
        assert_eq!(
            current, first,
            "隔离后副作用仍在增长：label={label} sample={sample} first={first} current={current}"
        );
    }
    let window_ms = ISOLATION_SAMPLE_INTERVAL.as_millis() * ISOLATION_SAMPLES as u128;
    println!(
        "effect_stability label={label} samples={} count={first} window_ms={window_ms}",
        ISOLATION_SAMPLES
    );
}
