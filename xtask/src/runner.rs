//! Runner 层：把「执行一次子进程」收敛成一个可替换的实现点。
//!
//! 所有门禁工具调用（bash 探活、bash -n、shellcheck、自证脚本、docker 包装）
//! 都经由 [`Runner`] 执行，使「真实 spawn」「容器包装」「测试脚本化应答」三者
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
    /// 可执行程序：绝对路径、PATH 可解析名或容器内路径。
    pub program: String,
    /// 参数列表（不含程序名本身）。
    pub args: Vec<String>,
    /// 超时上限；`None` 表示不限时（与旧门禁脚本行为一致）。
    /// 到时后子进程被终止并返回 [`RunError::Timeout`]。
    pub timeout: Option<Duration>,
    /// 在继承环境之上追加的子进程环境变量（SystemRunner 写入子进程，
    /// ContainerRunner 转成 docker -e；缺省为空 = 纯继承）。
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

// ---- ContainerRunner --------------------------------------------------------------

/// 容器化门禁的挂载与环境契约（与 scripts/quality-check.ps1 -InContainer 的
/// `Invoke-ContainerizedQualityRun` 同源，见该函数与 docs/QUALITY_GATES.md
/// 「容器化门禁」）：`-w /repo`、`--network none`、`/repo(:ro)`、`/repo/.tmp`、
/// `/repo/.sisyphus/evidence`、`/cargo`(CARGO_HOME)、`/target`
/// (CARGO_TARGET_DIR)、`LANG=C.UTF-8`、`TZ=UTC`、防递归标记 `CLAW_VERIFY=1`。
const CONTAINER_MOUNTS: [(&str, &str, &str); 6] = [
    ("", "/repo", "ro"),
    (".tmp", "/repo/.tmp", "rw"),
    (".sisyphus/evidence", "/repo/.sisyphus/evidence", "rw"),
    ("@cache", "/verify-cache", "ro"),
    ("@cache/cargo", "/cargo", "rw"),
    ("@cache/target", "/target", "rw"),
];

/// 把一条命令包进一次 `docker run` 在容器内执行。
///
/// 镜像引用必须显式给出（[`ContainerRunner::with_image`]；环境变量
/// `CLAW_VERIFY_IMAGE` / `--image` 的解析与缺省拒绝在 main 的 resolve_image）。
/// 宿主侧 docker 客户端经 [`SystemRunner`] spawn；`CommandSpec::timeout`
/// 约束的是 docker run 这一宿主进程（到时终止客户端，容器侧随 docker 自身清理）。
pub struct ContainerRunner {
    image: String,
    system: SystemRunner,
}

impl ContainerRunner {
    /// 显式镜像引用构造。
    #[must_use]
    pub fn with_image(image: impl Into<String>) -> Self {
        Self {
            image: image.into(),
            system: SystemRunner,
        }
    }

    /// 步骤组的统一载荷解析顺序（与委托层等所有入口一致）：
    /// `CLAW_XTASK_BIN` → `/target/release/xtask` → `/target/debug/xtask` →
    /// `cargo run` 兜底。
    ///
    /// - `CLAW_XTASK_BIN` 原样透传为容器内路径，调用方须保证它在容器内有效；
    /// - `/target` 的宿主映射是外置验证缓存的 `target`（容器产物独立
    ///   目录，绝不复用宿主 target），宿主侧检查该目录等价于容器内检查 `/target`；
    /// - 自动发现的二进制必须通过 mtime 新鲜度检查（不早于任何参与构建的
    ///   源码文件）才直取——过期即回退 `cargo run`，绝不静默执行过期产物
    ///   （正确性优先于解析速度；新鲜直取省去每次 cargo run 的开销，
    ///   容器实测 ~0.6s）。
    #[must_use]
    pub fn resolve_step_payload(repo_root: &Path) -> ContainerPayload {
        if let Some(explicit) = non_empty_env("CLAW_XTASK_BIN") {
            return ContainerPayload::Binary(explicit);
        }
        let Ok(cache_root) =
            verification_cache_root(repo_root, non_empty_env("CLAW_VERIFY_CACHE_ROOT"))
        else {
            return ContainerPayload::CargoRun;
        };
        let container_target = cache_root.join("target");
        for profile in ["release", "debug"] {
            let mapped = container_target.join(profile).join("xtask");
            if mapped.is_file() && container_binary_fresh(&mapped, repo_root) {
                return ContainerPayload::Binary(format!("/target/{profile}/xtask"));
            }
        }
        ContainerPayload::CargoRun
    }
}

/// 参与 xtask 构建的根清单、锁文件及三个包的清单与源码。
fn container_build_sources(repo_root: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut sources: Vec<PathBuf> = [
        "Cargo.toml",
        "Cargo.lock",
        "xtask/Cargo.toml",
        "crates/claw-deploy-core/Cargo.toml",
        "crates/claw-probe-core/Cargo.toml",
    ]
    .iter()
    .map(|relative| repo_root.join(relative))
    .collect();
    for src_dir in [
        "xtask/src",
        "crates/claw-deploy-core/src",
        "crates/claw-probe-core/src",
    ] {
        let before = sources.len();
        collect_rs_files(&repo_root.join(src_dir), &mut sources)?;
        if sources.len() == before {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("{src_dir} has no Rust sources"),
            ));
        }
    }
    Ok(sources)
}

/// 递归收集 `.rs` 文件；读取失败使缓存失效，不能漏过无法检查的源码。
fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) -> std::io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if std::fs::metadata(&path)?.is_dir() {
            collect_rs_files(&path, out)?;
        } else if path.extension().map(|ext| ext == "rs").unwrap_or(false) {
            out.push(path);
        }
    }
    Ok(())
}

/// 容器内二进制新鲜度：二进制 mtime 不早于任何参与构建的源码文件 mtime 才算
/// 新鲜；二进制或源码 stat 失败一律按过期处理（回退 cargo run 兜底，
/// fail-closed）。检查是十几次 stat，远低于一次 cargo run 的开销。
fn container_binary_fresh(binary: &Path, repo_root: &Path) -> bool {
    let Ok(binary_time) = std::fs::metadata(binary).and_then(|meta| meta.modified()) else {
        return false;
    };
    let Ok(sources) = container_build_sources(repo_root) else {
        return false;
    };
    for source in sources {
        match std::fs::metadata(&source).and_then(|meta| meta.modified()) {
            Ok(source_time) if source_time > binary_time => return false,
            Ok(_) => {}
            Err(_) => return false,
        }
    }
    true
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

impl Runner for ContainerRunner {
    fn run(&self, spec: &CommandSpec) -> Result<RawResult, RunError> {
        let repo_root = repo_root();
        let cache_root =
            verification_cache_root(&repo_root, non_empty_env("CLAW_VERIFY_CACHE_ROOT"))?;
        prepare_verification_cache(&repo_root, &cache_root)?;
        prepare_mount_sources(&repo_root, &cache_root)?;
        assert_verification_cache_budget(&cache_root)?;
        let native_volume = verification_cache_volume(&repo_root, &cache_root)?;

        let mut docker = CommandSpec::new("docker")
            .arg("run")
            .arg("--rm")
            .arg("--network")
            .arg("none")
            .arg("-w")
            .arg("/repo");
        for (source, target, mode) in CONTAINER_MOUNTS {
            if native_volume.is_some() && source.starts_with("@cache") {
                continue;
            }
            let host_side = mount_source(&repo_root, &cache_root, source)
                .to_string_lossy()
                .replace('\\', "/");
            docker = docker.arg("-v").arg(format!("{host_side}:{target}:{mode}"));
        }
        if let Some(volume) = &native_volume {
            let format = "{{printf \"%s\\n%s\\n%s\\n%s\\n\" .Driver (index .Labels \"io.fsq.claw.verify-cache.schema\") (index .Labels \"io.fsq.claw.verify-cache.repository\") (index .Labels \"io.fsq.claw.verify-cache.root\")}}";
            let probe = self.system.run(
                &CommandSpec::new("docker").args(["volume", "inspect", "--format", format, volume]),
            )?;
            let expected = format!(
                "local\n1\n{}\n{}",
                owner_path(&repo_root)?,
                owner_path(&cache_root)?
            );
            if probe.exit_code != Some(0) || probe.stdout.trim_end_matches(['\r', '\n']) != expected
            {
                return Err(cache_error("原生缓存卷不存在或所有权不符"));
            }
            for mount in [
                format!("type=volume,source={volume},target=/verify-cache,readonly,volume-nocopy"),
                format!(
                    "type=volume,source={volume},target=/cargo,volume-subpath=cargo,volume-nocopy"
                ),
                format!(
                    "type=volume,source={volume},target=/target,volume-subpath=target,volume-nocopy"
                ),
            ] {
                docker = docker.arg("--mount").arg(mount);
            }
            docker = docker
                .arg("-v")
                .arg(format!(
                    "{}:/verify-cache-control:ro",
                    cache_root.to_string_lossy().replace('\\', "/")
                ))
                .args(["-e", "CLAW_VERIFY_CACHE_CONTROL=/verify-cache-control"]);
        }
        docker = docker
            .arg("-e")
            .arg("LANG=C.UTF-8")
            .arg("-e")
            .arg("TZ=UTC")
            .arg("-e")
            .arg("CLAW_VERIFY=1")
            .arg("-e")
            .arg(format!("CLAW_VERIFY_IMAGE={}", self.image))
            .arg("-e")
            .arg("CLAW_VERIFY_CACHE_ROOT=/verify-cache")
            .arg("-e")
            .arg("CARGO_HOME=/cargo")
            .arg("-e")
            .arg("CARGO_TARGET_DIR=/target");
        // spec.env 逐条转成 docker -e（同键覆盖容器契约的先置值，与
        // SystemRunner 的 envs 合并语义对齐：后者覆盖继承环境）。
        for (key, value) in &spec.env {
            docker = docker.arg("-e").arg(format!("{key}={value}"));
        }

        // 身份契约：Linux 宿主以调用者身份进容器（与 quality-check 契约一致）；
        // `id` 不可用时显式失败，不静默以 root 身份进容器。
        #[cfg(not(windows))]
        {
            let uid = id_value(&self.system, "-u")?;
            let gid = id_value(&self.system, "-g")?;
            docker = docker
                .arg("--user")
                .arg(format!("{uid}:{gid}"))
                .arg("-e")
                .arg("HOME=/tmp");
        }

        docker = docker.arg(&self.image);
        if native_volume.is_some() {
            docker = docker.args([
                "python3",
                "-B",
                "/repo/scripts/verification-cache.py",
                "run",
                "--control",
                "/verify-cache-control",
                "--native",
                "/verify-cache",
                "--",
            ]);
        }
        docker = docker.arg(&spec.program).args(spec.args.iter().cloned());
        let host_spec = CommandSpec {
            program: docker.program,
            args: docker.args,
            timeout: spec.timeout,
            env: Vec::new(),
        };
        let result = self.system.run(&host_spec);
        assert_verification_cache_budget(&cache_root)?;
        result
    }
}

/// 确保挂载源目录先于容器启动存在（与 quality-check 的准备顺序同源）；
/// docker 虽会自动建目录，但显式创建能让失败归因发生在宿主侧。
fn mount_source(repo_root: &Path, cache_root: &Path, source: &str) -> PathBuf {
    if let Some(relative) = source.strip_prefix("@cache") {
        cache_root.join(relative.trim_start_matches('/'))
    } else {
        repo_root.join(source)
    }
}

fn prepare_mount_sources(repo_root: &Path, cache_root: &Path) -> Result<(), RunError> {
    let native = verification_cache_volume(repo_root, cache_root)?.is_some();
    for (source, _, _) in CONTAINER_MOUNTS {
        if source.is_empty() || (native && source.starts_with("@cache")) {
            continue;
        }
        let path = mount_source(repo_root, cache_root, source);
        if let Err(source_error) = std::fs::create_dir_all(&path) {
            return Err(RunError::Spawn {
                program: "docker".to_string(),
                context: format!("挂载源目录 {} 无法创建：{source_error}", path.display()),
            });
        }
    }
    Ok(())
}

fn cache_error(context: impl Into<String>) -> RunError {
    RunError::Spawn {
        program: "docker".to_string(),
        context: context.into(),
    }
}

fn owner_path(path: &Path) -> Result<String, RunError> {
    let text = path
        .to_str()
        .ok_or_else(|| cache_error("验证缓存路径不是 UTF-8"))?;
    let text = text.trim_end_matches(['/', '\\']).replace('\\', "/");
    Ok(if cfg!(windows) {
        text.to_lowercase()
    } else {
        text
    })
}

fn is_link(metadata: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        metadata.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        metadata.file_type().is_symlink()
    }
}

fn verification_cache_root(
    repo_root: &Path,
    requested: Option<String>,
) -> Result<PathBuf, RunError> {
    let root = if let Some(requested) = requested {
        PathBuf::from(requested)
    } else {
        let mut path = repo_root.as_os_str().to_os_string();
        path.push("-build-cache");
        PathBuf::from(path)
    };
    let normalized = owner_path(&root)?;
    let repository = owner_path(repo_root)?;
    if !root.is_absolute()
        || normalized.contains(['\r', '\n'])
        || root
            .components()
            .any(|part| matches!(part, std::path::Component::ParentDir))
        || normalized == repository
        || normalized.starts_with(&(repository + "/"))
    {
        return Err(cache_error(
            "CLAW_VERIFY_CACHE_ROOT 必须是仓库外的规范绝对路径",
        ));
    }
    for path in root.ancestors() {
        match std::fs::symlink_metadata(path) {
            Ok(metadata) if is_link(&metadata) || !metadata.is_dir() => {
                return Err(cache_error(format!(
                    "验证缓存路径包含链接或非目录：{}",
                    path.display()
                )));
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(cache_error(error.to_string())),
        }
    }
    Ok(root)
}

fn prepare_verification_cache(repo_root: &Path, cache_root: &Path) -> Result<(), RunError> {
    if cache_root
        .join(".fsq-claw-verification-cache-migrating")
        .exists()
    {
        return Err(cache_error("验证缓存迁移未完成，先续接原迁移"));
    }
    if cache_root
        .join(".fsq-claw-verification-cache-migration.jsonl")
        .exists()
        && !cache_root
            .join(".fsq-claw-verification-cache-volume")
            .exists()
    {
        return Err(cache_error("原生缓存登记缺失，不启动空的 bind 缓存"));
    }
    for legacy in ["container-cargo", "container-target"] {
        if repo_root.join(".tmp").join(legacy).exists() {
            return Err(cache_error(format!(
                "旧验证缓存 .tmp/{legacy} 尚未迁移，不创建重复缓存"
            )));
        }
    }
    std::fs::create_dir_all(cache_root).map_err(|error| cache_error(error.to_string()))?;
    let marker = cache_root.join(".fsq-claw-verification-cache-owner");
    let expected = format!(
        "fsq-claw-verification-cache-v1\n{}\n{}\n",
        owner_path(repo_root)?,
        owner_path(cache_root)?
    );
    match std::fs::symlink_metadata(&marker) {
        Ok(metadata) => {
            if is_link(&metadata)
                || !metadata.is_file()
                || metadata.len() > 65536
                || std::fs::read_to_string(&marker)
                    .map_err(|error| cache_error(error.to_string()))?
                    != expected
            {
                return Err(cache_error("验证缓存所有权与仓库或路径不符"));
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let mut entries =
                std::fs::read_dir(cache_root).map_err(|error| cache_error(error.to_string()))?;
            if entries.next().is_some() {
                return Err(cache_error("验证缓存非空且无所有权标记"));
            }
            use std::io::Write;
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&marker)
                .map_err(|error| cache_error(error.to_string()))?;
            file.write_all(expected.as_bytes())
                .and_then(|()| file.sync_all())
                .map_err(|error| cache_error(error.to_string()))?;
        }
        Err(error) => return Err(cache_error(error.to_string())),
    }
    Ok(())
}

fn verification_cache_volume(
    repo_root: &Path,
    cache_root: &Path,
) -> Result<Option<String>, RunError> {
    let marker = cache_root.join(".fsq-claw-verification-cache-volume");
    let metadata = match std::fs::symlink_metadata(&marker) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(cache_error(error.to_string())),
    };
    if is_link(&metadata) || !metadata.is_file() || metadata.len() > 65536 {
        return Err(cache_error("原生缓存登记不是普通文件"));
    }
    let body = std::fs::read_to_string(marker).map_err(|error| cache_error(error.to_string()))?;
    let lines: Vec<_> = body.lines().collect();
    if lines.len() != 4
        || lines[0] != "fsq-claw-verification-volume-v1"
        || lines[1] != owner_path(repo_root)?
        || lines[2] != owner_path(cache_root)?
        || lines[3].is_empty()
        || lines[3].len() > 128
        || !lines[3].starts_with(|value: char| value.is_ascii_lowercase() || value.is_ascii_digit())
        || !lines[3].bytes().all(|value| {
            value.is_ascii_lowercase() || value.is_ascii_digit() || b"_.-".contains(&value)
        })
    {
        return Err(cache_error("原生缓存登记与仓库、路径或卷名不符"));
    }
    for part in ["cargo", "target"] {
        if cache_root.join(part).exists() {
            return Err(cache_error("原生缓存登记后仍有旧数据"));
        }
    }
    Ok(Some(lines[3].to_string()))
}

fn assert_verification_cache_budget(cache_root: &Path) -> Result<(), RunError> {
    let mut pending = vec![cache_root.to_path_buf()];
    let mut bytes = 0u64;
    while let Some(path) = pending.pop() {
        let metadata =
            std::fs::symlink_metadata(&path).map_err(|error| cache_error(error.to_string()))?;
        if is_link(&metadata) {
            return Err(cache_error("验证缓存包含链接"));
        }
        if metadata.is_dir() {
            for entry in std::fs::read_dir(path).map_err(|error| cache_error(error.to_string()))? {
                pending.push(
                    entry
                        .map_err(|error| cache_error(error.to_string()))?
                        .path(),
                );
            }
        } else if metadata.is_file() {
            bytes = bytes
                .checked_add(metadata.len())
                .ok_or_else(|| cache_error("验证缓存大小溢出"))?;
            if bytes > 8 * 1024 * 1024 * 1024 {
                return Err(cache_error("验证缓存超过 8 GiB 逻辑字节上限"));
            }
        } else {
            return Err(cache_error("验证缓存包含非普通文件"));
        }
    }
    Ok(())
}

/// 非 `CLAW_VERIFY` 类环境变量的读取（空值按未设置处理）。
fn non_empty_env(name: &str) -> Option<String> {
    match std::env::var(name) {
        Ok(value) if !value.is_empty() => Some(value),
        _ => None,
    }
}

/// 读取 `id <旗标>` 的输出值（Linux 宿主的容器身份映射）；退出非 0、被信号
/// 终止或输出为空都显式报错，不静默回退 root 身份。
#[cfg(not(windows))]
fn id_value(system: &dyn Runner, flag: &str) -> Result<String, RunError> {
    let result = system.run(
        &CommandSpec::new("id")
            .arg(flag)
            .timeout(Duration::from_secs(10)),
    )?;
    if !result.is_pass() {
        return Err(RunError::Spawn {
            program: "id".to_string(),
            context: format!(
                "id {flag} 退出 {}，无法确定容器内身份映射",
                result.exit_display()
            ),
        });
    }
    let value = result.stdout.trim().to_string();
    if value.is_empty() {
        return Err(RunError::Spawn {
            program: "id".to_string(),
            context: format!("id {flag} 输出为空，无法确定容器内身份映射"),
        });
    }
    Ok(value)
}

/// 容器载荷：直接执行容器内二进制，或容器内 `cargo run` 兜底。
#[derive(Debug, Clone, PartialEq)]
pub enum ContainerPayload {
    /// 容器内 xtask 二进制路径（已是容器内视角的路径）。
    Binary(String),
    /// 容器内 `cargo run --quiet --locked -p xtask --` 兜底
    /// （CARGO_HOME=/cargo、CARGO_TARGET_DIR=/target 已随容器环境注入）。
    CargoRun,
}

impl ContainerPayload {
    /// 组装步骤组的完整命令描述（`step_args` 含子命令名与后续旗标，
    /// 不含 `--in-container` / `--image` 全局旗标）。
    #[must_use]
    pub fn to_command_spec(&self, step_args: &[String]) -> CommandSpec {
        match self {
            Self::Binary(program) => {
                CommandSpec::new(program.clone()).args(step_args.iter().cloned())
            }
            Self::CargoRun => CommandSpec::new("cargo")
                .args(["run", "--quiet", "--locked", "-p", "xtask", "--"])
                .args(step_args.iter().cloned()),
        }
    }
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

    /// 容器二进制新鲜度：源码先建、二进制后建 → 新鲜（直取）；此后再改任一
    /// 参与构建的源码 → 过期（回退 cargo run，绝不静默执行过期产物）。
    #[test]
    fn container_binary_freshness_detects_staleness() {
        static TEMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "xtask-freshness-{}-{}",
            std::process::id(),
            TEMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        for manifest in [
            "Cargo.toml",
            "Cargo.lock",
            "xtask/Cargo.toml",
            "crates/claw-deploy-core/Cargo.toml",
            "crates/claw-probe-core/Cargo.toml",
        ] {
            std::fs::create_dir_all(root.join(manifest).parent().unwrap()).unwrap();
            std::fs::write(root.join(manifest), "[package]\n").unwrap();
        }
        for src in [
            "xtask/src/main.rs",
            "crates/claw-deploy-core/src/lib.rs",
            "crates/claw-probe-core/src/lib.rs",
        ] {
            std::fs::create_dir_all(root.join(src).parent().unwrap()).unwrap();
            std::fs::write(root.join(src), "// source\n").unwrap();
        }
        let binary = root.join("target-cache/release/xtask");
        std::fs::create_dir_all(binary.parent().unwrap()).unwrap();
        std::fs::write(&binary, b"elf").unwrap();
        let binary_time = std::time::SystemTime::now() + Duration::from_secs(60);
        let set_time = |path: &Path, time| {
            std::fs::OpenOptions::new()
                .write(true)
                .open(path)
                .unwrap()
                .set_times(std::fs::FileTimes::new().set_modified(time))
                .unwrap();
        };
        set_time(&binary, binary_time);
        assert!(container_binary_fresh(&binary, &root));
        for input in ["Cargo.toml", "Cargo.lock", "xtask/src/main.rs"] {
            let path = root.join(input);
            set_time(&path, binary_time + Duration::from_secs(60));
            assert!(!container_binary_fresh(&binary, &root), "{input}");
            set_time(&path, binary_time - Duration::from_secs(60));
            assert!(container_binary_fresh(&binary, &root));
        }
        let source_dir = root.join("crates/claw-probe-core/src");
        let source = source_dir.join("lib.rs");
        std::fs::remove_file(&source).unwrap();
        assert!(!container_binary_fresh(&binary, &root), "empty source tree");
        std::fs::remove_dir(&source_dir).unwrap();
        assert!(
            !container_binary_fresh(&binary, &root),
            "missing source tree"
        );
        std::fs::write(&source_dir, b"not a directory").unwrap();
        assert!(
            !container_binary_fresh(&binary, &root),
            "unreadable source tree"
        );
        std::fs::remove_file(&source_dir).unwrap();
        std::fs::create_dir(&source_dir).unwrap();
        std::fs::write(&source, b"// restored\n").unwrap();
        assert!(container_binary_fresh(&binary, &root));
        // 二进制缺失 → 过期（fail-closed）。
        std::fs::remove_file(&binary).unwrap();
        assert!(!container_binary_fresh(&binary, &root));
        std::fs::remove_dir_all(&root).unwrap();
    }

    // ---- SystemRunner 真实执行抽查（与 FakeRunner 语义互证）----

    #[test]
    fn verification_cache_preserves_owner_and_separates_host_sources() {
        let base = std::env::temp_dir().join(format!("xtask-cache-{}", std::process::id()));
        let root = base.join("repository");
        let cache = base.join("repository-build-cache");
        std::fs::create_dir_all(&root).unwrap();
        assert_eq!(verification_cache_root(&root, None).unwrap(), cache);
        for invalid in [
            "relative".to_string(),
            root.to_string_lossy().into_owned(),
            root.join("nested").to_string_lossy().into_owned(),
        ] {
            assert!(verification_cache_root(&root, Some(invalid)).is_err());
        }
        prepare_verification_cache(&root, &cache).unwrap();
        let marker = cache.join(".fsq-claw-verification-cache-owner");
        let original = std::fs::read(&marker).unwrap();
        prepare_verification_cache(&root, &cache).unwrap();
        assert_eq!(std::fs::read(&marker).unwrap(), original);
        assert!(prepare_verification_cache(&base.join("foreign"), &cache).is_err());
        assert_eq!(std::fs::read(&marker).unwrap(), original);
        assert_eq!(
            mount_source(&root, &cache, "@cache/target"),
            cache.join("target")
        );
        assert_eq!(mount_source(&root, &cache, ".tmp"), root.join(".tmp"));
        assert_verification_cache_budget(&cache).unwrap();
        std::fs::write(&marker, "foreign owner").unwrap();
        assert!(prepare_verification_cache(&root, &cache).is_err());
        let legacy = root.join(".tmp/container-target");
        std::fs::create_dir_all(legacy).unwrap();
        assert!(prepare_verification_cache(&root, &base.join("new-cache")).is_err());
        assert!(!base.join("new-cache").exists());
        std::fs::remove_dir(root.join(".tmp/container-target")).unwrap();
        std::fs::write(&marker, &original).unwrap();
        let volume_marker = cache.join(".fsq-claw-verification-cache-volume");
        let registration = format!(
            "fsq-claw-verification-volume-v1\n{}\n{}\nfixture-native-cache\n",
            owner_path(&root).unwrap(),
            owner_path(&cache).unwrap()
        );
        std::fs::write(&volume_marker, &registration).unwrap();
        assert_eq!(
            verification_cache_volume(&root, &cache).unwrap(),
            Some("fixture-native-cache".to_string())
        );
        prepare_verification_cache(&root, &cache).unwrap();
        prepare_mount_sources(&root, &cache).unwrap();
        assert!(!cache.join("cargo").exists());
        assert!(!cache.join("target").exists());
        assert_eq!(std::fs::read(&marker).unwrap(), original);
        std::fs::write(
            &volume_marker,
            registration.replace("fixture-native-cache", "../invalid"),
        )
        .unwrap();
        assert!(verification_cache_volume(&root, &cache).is_err());
        std::fs::write(&volume_marker, &registration).unwrap();
        std::fs::write(cache.join(".fsq-claw-verification-cache-migrating"), "{}").unwrap();
        assert!(prepare_verification_cache(&root, &cache).is_err());
        assert_eq!(
            std::fs::read_to_string(&volume_marker).unwrap(),
            registration
        );
        std::fs::remove_file(cache.join(".fsq-claw-verification-cache-migrating")).unwrap();
        std::fs::remove_file(&volume_marker).unwrap();
        std::fs::write(
            cache.join(".fsq-claw-verification-cache-migration.jsonl"),
            "",
        )
        .unwrap();
        assert!(prepare_verification_cache(&root, &cache).is_err());
        assert!(!cache.join("cargo").exists());
        assert!(!cache.join("target").exists());
        std::fs::remove_dir_all(base).unwrap();
    }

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
