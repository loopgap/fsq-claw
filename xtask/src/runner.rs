//! Runner 层：把「执行一次子进程」收敛成一个可替换的实现点。
//!
//! 所有原生门禁工具调用（bash 探活、bash -n、shellcheck、自证脚本）
//! 都经由 [`Runner`] 执行，使真实 spawn 与测试脚本化应答
//! 共享同一套调用与判定语义。判定语义（真相表，测试见文件尾 `truth_table_*`）：
//!
//! - 正常退出 0 → `RawResult::is_pass()` 为 true（PASS）；
//! - 正常退出非 0 → FAIL，退出码原样透传给调用方；
//! - 被信号终止（`exit_code` 为 `None`）→ FAIL，绝不读成通过；
//! - 超过 `CommandSpec::timeout` → [`RunError::Timeout`]（子进程已被终止）；
//! - 无法启动 → [`RunError::Spawn`]（程序不存在、权限拒绝等）。
//!
//! 全部 std 实现，不引入外部依赖。

use std::fmt;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// try_wait 轮询间隔：超时精度远小于任何真实工具的最小执行时长即可。
const TIMEOUT_POLL_INTERVAL: Duration = Duration::from_millis(10);

/// 一次子进程调用的完整描述（同时也是 FakeRunner 的注入记录单元）。
#[derive(Debug, Clone, PartialEq)]
pub struct CommandSpec {
    /// 可执行程序：绝对路径或 PATH 可解析名。
    pub program: String,
    /// 参数列表（不含程序名本身）。
    pub args: Vec<String>,
    /// 超时上限；`None` 表示不限时（与旧门禁脚本行为一致）。
    /// 到时后子进程被终止并返回 [`RunError::Timeout`]。
    pub timeout: Option<Duration>,
    /// 在继承环境之上追加的子进程环境变量（缺省为空 = 纯继承）。
    pub env: Vec<(String, String)>,
}

impl CommandSpec {
    /// 以默认值（无参数、不限时、纯继承环境）创建描述。
    #[must_use]
    pub fn new(program: impl Into<String>) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
            timeout: None,
            env: Vec::new(),
        }
    }

    /// 追加一个参数（链式）。
    #[must_use]
    pub fn arg(mut self, arg: impl Into<String>) -> Self {
        self.args.push(arg.into());
        self
    }

    /// 追加一组参数（链式）。
    #[must_use]
    pub fn args(mut self, args: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.args.extend(args.into_iter().map(Into::into));
        self
    }

    /// 设置超时上限（链式）。
    #[must_use]
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }

    /// 在继承环境之上追加一个子进程环境变量（链式）。
    #[must_use]
    pub fn env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.push((key.into(), value.into()));
        self
    }
}

/// 一次已完成执行的原始结果（退出码与两路输出）。
#[derive(Debug, Clone, PartialEq)]
pub struct RawResult {
    /// 进程退出码；被信号终止时为 `None`（判定为失败）。
    pub exit_code: Option<i32>,
    /// 标准输出（按 UTF-8 宽松解码）。
    pub stdout: String,
    /// 标准错误（按 UTF-8 宽松解码）。
    pub stderr: String,
}

impl RawResult {
    /// 判定语义：退出 0 = 通过；非 0、被信号终止 = 失败。
    #[must_use]
    pub fn is_pass(&self) -> bool {
        self.exit_code == Some(0)
    }

    /// 退出码的可打印形式（被信号终止时显式标注，不伪装成数字）。
    #[must_use]
    pub fn exit_display(&self) -> String {
        match self.exit_code {
            Some(code) => code.to_string(),
            None => "信号终止".to_string(),
        }
    }
}

/// Runner 层的基础设施失败：步骤没有产出可判定的运行结果。
#[derive(Debug, Clone)]
pub enum RunError {
    /// 程序无法启动（不存在、权限拒绝、管道句柄缺失等）。
    Spawn {
        /// 目标程序（用于归因）。
        program: String,
        /// 失败上下文（io::Error 文本或内部说明）。
        context: String,
    },
    /// 超过 `CommandSpec::timeout`；子进程已被终止。
    Timeout {
        /// 目标程序（用于归因）。
        program: String,
        /// 实际设置的超时上限。
        timeout: Duration,
    },
}

impl fmt::Display for RunError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Spawn { program, context } => {
                write!(f, "无法启动 {program}：{context}")
            }
            Self::Timeout { program, timeout } => {
                write!(
                    f,
                    "{program} 超过 {:.1}s 上限，已终止",
                    timeout.as_secs_f64()
                )
            }
        }
    }
}

/// 执行一次子进程的唯一入口。实现必须不 panic（错误一律走 [`RunError`]）。
///
/// `Send + Sync` 上界使 `&dyn Runner` 可以被 `std::thread::scope` 的多个
/// 并发块共享（shell-static 的三块并发依赖这一点）。
pub trait Runner: Send + Sync {
    /// 执行一条命令并返回原始结果；基础设施失败（无法启动、超时）返回
    /// [`RunError`]。注意：退出码非 0 不是错误——那是待判定的运行结果。
    fn run(&self, spec: &CommandSpec) -> Result<RawResult, RunError>;
}

// ---- SystemRunner ---------------------------------------------------------------

/// 直接 spawn 的真实实现（宿主进程内子进程）。
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemRunner;

impl Runner for SystemRunner {
    fn run(&self, spec: &CommandSpec) -> Result<RawResult, RunError> {
        let mut command = std::process::Command::new(&spec.program);
        command.args(&spec.args);
        command.envs(
            spec.env
                .iter()
                .map(|(key, value)| (key.as_str(), value.as_str())),
        );
        command
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());

        let mut child = command.spawn().map_err(|source| RunError::Spawn {
            program: spec.program.clone(),
            context: source.to_string(),
        })?;

        // 两路管道各自开线程读到 EOF，避免子进程写满管道缓冲区后卡死。
        // piped 模式下句柄必为 Some；若不是则终止子进程并显式报错（fail-closed，
        // 不用 unwrap 伪装不可达）。
        let (stdout_reader, stderr_reader) = match (child.stdout.take(), child.stderr.take()) {
            (Some(stdout), Some(stderr)) => (drain_pipe(stdout), drain_pipe(stderr)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(RunError::Spawn {
                    program: spec.program.clone(),
                    context: "stdout/stderr 管道句柄缺失（piped 模式下不应发生）".to_string(),
                });
            }
        };

        let status = match spec.timeout {
            Some(timeout) => wait_with_timeout(&mut child, spec, timeout)?,
            None => child.wait().map_err(|source| RunError::Spawn {
                program: spec.program.clone(),
                context: source.to_string(),
            })?,
        };

        let stdout_bytes = join_pipe_reader(stdout_reader, spec)?;
        let stderr_bytes = join_pipe_reader(stderr_reader, spec)?;

        Ok(RawResult {
            exit_code: status.code(),
            stdout: String::from_utf8_lossy(&stdout_bytes).into_owned(),
            stderr: String::from_utf8_lossy(&stderr_bytes).into_owned(),
        })
    }
}

/// 把管道读到 EOF 后经线程返回字节流。读失败按已读到的部分返回：
/// 输出捕获尽力而为，成败判定以退出码为准。
fn drain_pipe<P: Read + Send + 'static>(pipe: P) -> JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut pipe = pipe;
        let mut buffer = Vec::new();
        let _ = pipe.read_to_end(&mut buffer);
        buffer
    })
}

/// 收回管道读取线程；线程异常终止（理论上不可达）显式归因为 Spawn 失败。
fn join_pipe_reader(reader: JoinHandle<Vec<u8>>, spec: &CommandSpec) -> Result<Vec<u8>, RunError> {
    match reader.join() {
        Ok(bytes) => Ok(bytes),
        Err(_) => Err(RunError::Spawn {
            program: spec.program.clone(),
            context: "输出读取线程异常终止".to_string(),
        }),
    }
}

/// 带超时上限的等待：到时先 kill 再 wait，返回 [`RunError::Timeout`]。
fn wait_with_timeout(
    child: &mut std::process::Child,
    spec: &CommandSpec,
    timeout: Duration,
) -> Result<std::process::ExitStatus, RunError> {
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(status),
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(RunError::Timeout {
                        program: spec.program.clone(),
                        timeout,
                    });
                }
                thread::sleep(TIMEOUT_POLL_INTERVAL);
            }
            Err(source) => {
                return Err(RunError::Spawn {
                    program: spec.program.clone(),
                    context: source.to_string(),
                });
            }
        }
    }
}

/// 仓库根：xtask 位于 `<仓库根>/xtask/`，由 Cargo 注入的 manifest 目录推断
/// （构建期定值；仓库搬移后的场景不在本入口的处理范围）。
#[must_use]
pub fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")))
}

// ---- FakeRunner（仅测试构建：判定语义的真相表测试依赖它；生产构建不携带）----

/// 测试用 Runner：零 spawn，按入队顺序回放脚本化应答。
///
/// 应答队列耗尽时返回 [`RunError::Spawn`]（附「应答队列已空」上下文）——
/// 这同时充当「spawn 失败」分支的注入路径，且使误用的测试显式失败而非
/// 静默得到伪造的通过。用 `Mutex` 而非 `RefCell`：`Runner: Send + Sync`
/// 的上界要求实现可共享。
#[cfg(test)]
#[derive(Debug, Default)]
pub struct FakeRunner {
    queue: std::sync::Mutex<std::collections::VecDeque<Result<RawResult, RunError>>>,
    received: std::sync::Mutex<Vec<CommandSpec>>,
}

#[cfg(test)]
impl FakeRunner {
    /// 空脚本起底。
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 注入一条应答（`Ok`/`Err` 均可）。
    pub fn enqueue(&self, response: Result<RawResult, RunError>) {
        self.queue_poison_tolerant().push_back(response);
    }

    /// 注入一条「正常退出 exit_code」应答（空输出）。
    pub fn enqueue_exit(&self, exit_code: Option<i32>) {
        self.enqueue(Ok(RawResult {
            exit_code,
            stdout: String::new(),
            stderr: String::new(),
        }));
    }

    /// 注入一条「正常退出 + 双路输出」应答。
    pub fn enqueue_output(&self, exit_code: Option<i32>, stdout: &str, stderr: &str) {
        self.enqueue(Ok(RawResult {
            exit_code,
            stdout: stdout.to_string(),
            stderr: stderr.to_string(),
        }));
    }

    /// 注入一条基础设施失败应答（超时 / spawn 失败）。
    pub fn enqueue_error(&self, error: RunError) {
        self.enqueue(Err(error));
    }

    /// 收到过的全部 [`CommandSpec`]（按收到顺序），供测试断言透传内容。
    #[must_use]
    pub fn received_specs(&self) -> Vec<CommandSpec> {
        self.received_poison_tolerant().clone()
    }

    fn queue_poison_tolerant(
        &self,
    ) -> std::sync::MutexGuard<'_, std::collections::VecDeque<Result<RawResult, RunError>>> {
        // 测试基础设施容毒恢复：另一测试在持锁期间 panic 不应连锁毒化本测试。
        match self.queue.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    fn received_poison_tolerant(&self) -> std::sync::MutexGuard<'_, Vec<CommandSpec>> {
        match self.received.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }
}

#[cfg(test)]
impl Runner for FakeRunner {
    fn run(&self, spec: &CommandSpec) -> Result<RawResult, RunError> {
        self.received_poison_tolerant().push(spec.clone());
        match self.queue_poison_tolerant().pop_front() {
            Some(response) => response,
            None => Err(RunError::Spawn {
                program: spec.program.clone(),
                context: "FakeRunner 应答队列已空：测试未为该调用注入脚本化应答".to_string(),
            }),
        }
    }
}

// ---- 真相表（Runner 判定语义全部分支）----------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    /// 真相表第 1 行：退出 0 → 判定 PASS。
    #[test]
    fn truth_table_row1_exit_zero_is_pass() {
        let runner = FakeRunner::new();
        runner.enqueue_exit(Some(0));
        let result = runner
            .run(&CommandSpec::new("any-tool"))
            .expect("注入应答必成");
        assert!(result.is_pass(), "退出 0 必须判定为 PASS");
    }

    /// 真相表第 2 行：退出非 0 → 判定 FAIL。
    #[test]
    fn truth_table_row2_exit_nonzero_is_fail() {
        let runner = FakeRunner::new();
        runner.enqueue_exit(Some(1));
        let result = runner
            .run(&CommandSpec::new("any-tool"))
            .expect("注入应答必成");
        assert!(!result.is_pass(), "退出非 0 必须判定为 FAIL");
    }

    /// 真相表第 3 行：超时 → RunError::Timeout（附上限与程序归因）。
    #[test]
    fn truth_table_row3_timeout_is_error() {
        let runner = FakeRunner::new();
        runner.enqueue_error(RunError::Timeout {
            program: "slow-tool".to_string(),
            timeout: Duration::from_millis(200),
        });
        match runner.run(&CommandSpec::new("slow-tool")) {
            Err(RunError::Timeout { program, timeout }) => {
                assert_eq!(program, "slow-tool");
                assert_eq!(timeout, Duration::from_millis(200));
            }
            other => panic!("超时注入应返回 RunError::Timeout，实际 {other:?}"),
        }
    }

    /// 真相表第 4 行：spawn 失败 → RunError::Spawn（含队列耗尽的注入路径）。
    #[test]
    fn truth_table_row4_spawn_failure_is_error() {
        let runner = FakeRunner::new();
        // 显式注入 spawn 失败应答。
        runner.enqueue_error(RunError::Spawn {
            program: "missing-tool".to_string(),
            context: "not found".to_string(),
        });
        match runner.run(&CommandSpec::new("missing-tool")) {
            Err(error @ RunError::Spawn { .. }) => {
                assert!(error.to_string().contains("missing-tool"));
            }
            other => panic!("spawn 失败注入应返回 RunError::Spawn，实际 {other:?}"),
        }
        // 队列耗尽同样落入 Spawn 语义（测试脚本化缺失显式失败，绝不静默伪造通过）。
        match runner.run(&CommandSpec::new("another-tool")) {
            Err(RunError::Spawn { context, .. }) => {
                assert!(context.contains("应答队列已空"));
            }
            other => panic!("队列耗尽应返回 RunError::Spawn，实际 {other:?}"),
        }
    }

    /// 真相表第 5 行：输出捕获——stdout/stderr 原样返回。
    #[test]
    fn truth_table_row5_output_captured() {
        let runner = FakeRunner::new();
        runner.enqueue_output(Some(0), "PASS line\n", "warn line\n");
        let result = runner
            .run(&CommandSpec::new("any-tool"))
            .expect("注入应答必成");
        assert_eq!(result.stdout, "PASS line\n");
        assert_eq!(result.stderr, "warn line\n");
    }

    /// 真相表第 6 行：退出码透传——具体码值（如 2）原样保留，供上层
    /// 「0=过 1=失败 2=能力缺失」语义使用。
    #[test]
    fn truth_table_row6_exit_code_passthrough() {
        let runner = FakeRunner::new();
        runner.enqueue_exit(Some(2));
        let result = runner
            .run(&CommandSpec::new("gate-tool"))
            .expect("注入应答必成");
        assert_eq!(result.exit_code, Some(2), "退出码必须原样透传");
        assert!(!result.is_pass());
    }

    /// 真相表第 7 行：Fake 应答注入——多次调用按入队顺序取应答，
    /// 收到的 spec 原样记录（程序名与参数透传无失真）。
    #[test]
    fn truth_table_row7_fake_responses_injected_in_order() {
        let runner = FakeRunner::new();
        runner.enqueue_output(Some(0), "first", "");
        runner.enqueue_output(Some(1), "", "second");
        let first = runner
            .run(&CommandSpec::new("tool-a").arg("--flag"))
            .expect("第一条应答必成");
        let second = runner
            .run(&CommandSpec::new("tool-b"))
            .expect("第二条应答必成");
        assert_eq!(first.stdout, "first");
        assert_eq!(second.stderr, "second");
        let received = runner.received_specs();
        assert_eq!(received.len(), 2);
        assert_eq!(received[0].program, "tool-a");
        assert_eq!(received[0].args, vec!["--flag".to_string()]);
        assert_eq!(received[1].program, "tool-b");
    }

    /// 补充检查（非真相表行）：CommandSpec.env 原样记录——自证脚本的受限
    /// PATH 前置依赖该字段无损透传（SystemRunner 真实写入子进程的行为由
    /// 门禁受限 PATH 实验覆盖）。
    #[test]
    fn command_spec_env_recorded_by_fake_runner() {
        let runner = FakeRunner::new();
        runner.enqueue_exit(Some(0));
        let spec = CommandSpec::new("any-tool").env("PATH", "D:\\Program Files\\Git\\usr\\bin;");
        runner.run(&spec).expect("注入应答必成");
        let received = runner.received_specs();
        assert_eq!(received.len(), 1);
        assert_eq!(
            received[0].env,
            vec![(
                "PATH".to_string(),
                "D:\\Program Files\\Git\\usr\\bin;".to_string()
            )]
        );
    }

    // ---- SystemRunner 真实执行抽查（与 FakeRunner 语义互证）----

    /// SystemRunner：无法启动的程序返回 RunError::Spawn（真实 spawn 路径）。
    #[test]
    fn system_runner_spawn_failure() {
        let result = SystemRunner.run(&CommandSpec::new("xtask-no-such-binary-xyz"));
        match result {
            Err(RunError::Spawn { program, .. }) => {
                assert_eq!(program, "xtask-no-such-binary-xyz");
            }
            other => panic!("不存在的程序应返回 RunError::Spawn，实际 {other:?}"),
        }
    }

    /// SystemRunner：真实超时——长驻进程在短上限下被终止并返回 Timeout。
    #[cfg(windows)]
    #[test]
    fn system_runner_real_timeout() {
        let spec = CommandSpec::new("ping")
            .args(["-n", "30", "127.0.0.1"])
            .timeout(Duration::from_millis(300));
        match SystemRunner.run(&spec) {
            Err(RunError::Timeout { program, .. }) => assert_eq!(program, "ping"),
            other => panic!("短上限应触发 RunError::Timeout，实际 {other:?}"),
        }
    }

    /// SystemRunner：真实超时（Unix 版）。
    #[cfg(not(windows))]
    #[test]
    fn system_runner_real_timeout() {
        let spec = CommandSpec::new("sleep")
            .arg("30")
            .timeout(Duration::from_millis(300));
        match SystemRunner.run(&spec) {
            Err(RunError::Timeout { program, .. }) => assert_eq!(program, "sleep"),
            other => panic!("短上限应触发 RunError::Timeout，实际 {other:?}"),
        }
    }

    /// SystemRunner：输出捕获与退出码透传（真实 spawn 路径）。
    #[cfg(windows)]
    #[test]
    fn system_runner_output_and_exit_code() {
        let spec = CommandSpec::new("cmd").args(["/c", "echo captured-stdout"]);
        let result = SystemRunner.run(&spec).expect("echo 必能执行");
        assert_eq!(result.exit_code, Some(0));
        assert!(result.stdout.contains("captured-stdout"));
    }

    /// SystemRunner：输出捕获与退出码透传（Unix 版）。
    #[cfg(not(windows))]
    #[test]
    fn system_runner_output_and_exit_code() {
        let spec = CommandSpec::new("echo").arg("captured-stdout");
        let result = SystemRunner.run(&spec).expect("echo 必能执行");
        assert_eq!(result.exit_code, Some(0));
        assert!(result.stdout.contains("captured-stdout"));
    }
}
