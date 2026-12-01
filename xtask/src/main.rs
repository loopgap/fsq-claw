//! xtask：部署包组装 / 静态校验 / 文件类健康探测 / 部署脚本契约门禁的构建端入口。
//!
//! 四个子命令经步骤注册表（[`STEP_REGISTRY`]）登记与分发：
//! - `bundle`：整包组装（白名单拷贝、NEEDED 收集、fail-closed 复查、启动
//!   检查、清单），汇总输出段与 scripts/deploy/deploy-bundle.sh:423-429 逐字节
//!   兼容（下游 stage-payload.sh 与 test-deploy-bundle.sh 依赖这些行）；调用
//!   下沉库 claw-deploy-core，qemu 启动检查由下沉库内部直接 spawn（与
//!   SystemRunner 直 spawn 等价）；
//! - `deploy-verify`：既有部署包静态校验（MANIFEST 自校验 + FILE-COUNT +
//!   包内 claw ELF 身份 + NEEDED 包内自足 + fail-closed 复查）；分发层为
//!   库函数直调（0 spawn）；
//! - `probe`：文件类健康探测（storage_ledger / wal_db_sizes），NDJSON 输出与
//!   docs/deploy/monitor-contract.md 第 1 节一致。网络/进程类探测点仍归
//!   health-probe.sh，本命令不伪造；分发层为库函数直调（0 spawn）；
//! - `shell-static`：部署脚本契约门禁的唯一事实源（scripts/check-deploy-
//!   contracts.ps1 已降级为委托层），工具调用全部经 Runner 层（src/runner.rs）
//!   执行，见 src/shell_static.rs。
//!
//! 全局旗标：`--in-container` 选择 ContainerRunner——把整个步骤组包进一次
//! docker run 在容器内重执行（镜像引用读 CLAW_VERIFY_IMAGE 或 `--image`，
//! 缺省显式报错不猜；挂载/环境契约与 scripts/quality-check.ps1 -InContainer
//! 同源）。容器内检测到防递归标记 CLAW_VERIFY=1 时不再包一层，直接执行。
//!
//! 运行：`cargo run -p xtask -- <子命令> [旗标...]`。
//! 退出码：0 成功；1 校验失败；2 执行能力缺失（NotRun）；64 用法错误。

use std::path::PathBuf;
use std::process::exit;

mod runner;
mod shell_static;

use crate::runner::Runner as _;

/// 步骤执行方式：库函数直调（分发层 0 spawn）或经 Runner 的工具 spawn。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepExecution {
    /// 直接以库函数调用执行（deploy-verify、probe）：分发层不 spawn 任何
    /// 进程；下沉库内部的 gcc 探测等实现细节与分发层无关。
    LibraryCall,
    /// 经 Runner spawn 外部工具（shell-static、bundle）：shell-static 的
    /// bash/shellcheck/自证脚本与 bundle 的 qemu 启动检查（spawn 发生在
    /// 下沉库 claw-deploy-core 内部，与 SystemRunner 直 spawn 等价）。
    RunnerSpawn,
}

/// 步骤注册表条目：所有子命令先登记再分发。
pub struct StepDef {
    /// 子命令名。
    pub name: &'static str,
    /// 执行方式。
    pub execution: StepExecution,
    /// 一句话说明。
    pub summary: &'static str,
}

/// 四步骤注册表（shell-static / bundle / deploy-verify / probe）。
pub const STEP_REGISTRY: [StepDef; 4] = [
    StepDef {
        name: "shell-static",
        execution: StepExecution::RunnerSpawn,
        summary: "部署脚本契约门禁（bash -n 批 / shellcheck 批 / 自证脚本，三块并发）",
    },
    StepDef {
        name: "bundle",
        execution: StepExecution::RunnerSpawn,
        summary: "组装部署包（等价 scripts/deploy/deploy-bundle.sh 的 Rust 下沉实现）",
    },
    StepDef {
        name: "deploy-verify",
        execution: StepExecution::LibraryCall,
        summary: "静态校验既有部署包",
    },
    StepDef {
        name: "probe",
        execution: StepExecution::LibraryCall,
        summary: "文件类健康探测（storage_ledger / wal_db_sizes）",
    },
];

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();

    // 全局旗标提取：--in-container（布尔）与 --image <镜像引用>（值）可出现在
    // 任意位置；其余全部按子命令位置参数分发。
    let mut in_container = false;
    let mut image: Option<String> = None;
    let mut positional: Vec<String> = Vec::new();
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--in-container" => {
                in_container = true;
                index += 1;
            }
            "--image" => match args.get(index + 1) {
                Some(value) => {
                    image = Some(value.clone());
                    index += 2;
                }
                None => {
                    eprintln!("xtask: 旗标 --image 缺少值");
                    usage(64);
                }
            },
            other => {
                positional.push(other.to_string());
                index += 1;
            }
        }
    }

    match positional.first().map(String::as_str) {
        // 子命令先经步骤注册表解析（注册表是分发的唯一入口，未登记即未知）。
        Some(name) if STEP_REGISTRY.iter().any(|step| step.name == name) => {
            let step_name = name.to_string();
            let rest: Vec<String> = positional[1..].to_vec();
            // 容器包装：--in-container 且尚未处于容器内（CLAW_VERIFY=1 为
            // 防递归标记，与 quality-check.ps1 -InContainer 同一约定）。
            if in_container && std::env::var("CLAW_VERIFY").unwrap_or_default() != "1" {
                exit(container_wrap(&step_name, &rest, image));
            }
            match step_name.as_str() {
                "shell-static" => shell_static::cmd_shell_static(&rest, &runner::SystemRunner),
                "bundle" => cmd_bundle(&rest),
                "deploy-verify" => cmd_deploy_verify(&rest),
                "probe" => cmd_probe(&rest),
                _ => usage(64),
            }
        }
        Some("-h") | Some("--help") | None => usage(0),
        Some(unknown) => {
            eprintln!("xtask: 未知子命令: {unknown}");
            usage(64);
        }
    }
}

/// 容器化执行需要显式镜像引用：--image 优先，其次环境变量 CLAW_VERIFY_IMAGE；
/// 两者皆缺省时拒绝猜测（返回显式错误文本，调用方按执行能力缺失退出 2）。
fn resolve_image(explicit: Option<String>) -> Result<String, String> {
    if let Some(value) = explicit
        && !value.is_empty()
    {
        return Ok(value);
    }
    match std::env::var("CLAW_VERIFY_IMAGE") {
        Ok(value) if !value.is_empty() => Ok(value),
        _ => Err(
            "容器化执行需要镜像引用：--image 未提供且环境变量 CLAW_VERIFY_IMAGE 未设置；拒绝猜测默认镜像"
                .to_string(),
        ),
    }
}

/// --in-container 的步骤组包装：一次 docker run 在容器内重执行本二进制
/// （同一子命令，不含全局旗标）。载荷按统一顺序解析：CLAW_XTASK_BIN（容器内
/// 有效路径，调用方负责）→ /target/release/xtask → /target/debug/xtask →
/// cargo run 兜底。退出码：容器内进程退出码原样透传（被信号终止 → 1）；
/// docker 基础设施失败（无法启动/超时）→ 显式 NotRun 退出 2，绝不静默回退
/// 宿主执行。
fn container_wrap(step_name: &str, rest: &[String], image: Option<String>) -> i32 {
    let image = match resolve_image(image) {
        Ok(value) => value,
        Err(message) => {
            eprintln!("xtask --in-container: {message}");
            return 2;
        }
    };
    let container_runner = runner::ContainerRunner::with_image(image);
    let payload = runner::ContainerRunner::resolve_step_payload(&runner::repo_root());
    let mut step_args = vec![step_name.to_string()];
    step_args.extend(rest.iter().cloned());
    let spec = payload.to_command_spec(&step_args);
    match container_runner.run(&spec) {
        Ok(result) => {
            // 容器内输出原样回放（Runner 捕获后必须上屏，否则容器内失败时
            // 调用方拿不到任何诊断，违背门禁输出可读契约）。
            if !result.stdout.is_empty() {
                print!("{}", result.stdout);
            }
            if !result.stderr.is_empty() {
                eprint!("{}", result.stderr);
            }
            match result.exit_code {
                Some(code) => code,
                None => {
                    eprintln!("xtask --in-container: 容器内进程被信号终止，按失败处理");
                    1
                }
            }
        }
        Err(error) => {
            eprintln!("xtask --in-container: {error}");
            2
        }
    }
}

fn usage(code: i32) -> ! {
    let text = r#"用法: xtask [--in-container] [--image <镜像>] <子命令> [旗标...]

全局旗标:
  --in-container          整个步骤组包进一次 docker run 在容器内执行（挂载/环境契约
                          与 scripts/quality-check.ps1 -InContainer 同源；容器内
                          检测到 CLAW_VERIFY=1 时不再包一层）
  --image <镜像>          容器镜像引用；缺省读环境变量 CLAW_VERIFY_IMAGE，
                          两者皆缺省时显式报错，不猜默认镜像

子命令:
  shell-static  部署脚本契约门禁（唯一事实源；check-deploy-contracts.ps1 为委托层）
                bash -n 批 / shellcheck 批 / 自证脚本三块并发；bash 探活带超时与
                GNU bash 横幅校验（绝不静默使用 WSL 等损坏启动器）
                退出码: 0=全过（SKIP 如实登记） 1=任一 FAIL 2=bash 不可用
  bundle        组装部署包（等价 scripts/deploy/deploy-bundle.sh 的 Rust 下沉实现）
    --bin-dir <目录>          含 claw 与 claw-gateway 的目录（或设 CLAW_DEPLOY_BIN_DIR）
    --out <目录>              输出目录，必须不存在或为空（或设 CLAW_DEPLOY_OUT_DIR）
    --robotd <路径>           robotd 可执行文件，仅显式提供时收录（或设 ROBOTD_BIN_PATH）
    --lib-src <目录>          共享库运行布局目录，可重复（收集 NEEDED 时探测）
    --repo-root <目录>        仓库根（缺省按 xtask 所在位置推断；或设 CLAW_DEPLOY_REPO_ROOT）
    --gcc <命令>              交叉 gcc（缺省 aarch64-linux-gnu-gcc；或设 CLAW_DEPLOY_CROSS_GCC）
    --qemu <路径>             qemu-aarch64 路径（缺省按 PATH 探测；或设 CLAW_DEPLOY_QEMU）
    --sysroot <目录>          qemu -L 前缀（缺省由 gcc -print-sysroot 解析；或设 CLAW_DEPLOY_SYSROOT）
    --readelf <命令>          兼容接受并忽略：ELF 解析为 Rust 内建，不依赖外部 readelf
  deploy-verify 静态校验既有部署包
    --bundle-dir <目录>       部署包目录（必填；--bundle 为同义别名）
    --gcc <命令>              交叉 gcc（错误文案归因用，缺省 aarch64-linux-gnu-gcc）
  probe        文件类健康探测（storage_ledger / wal_db_sizes）
    --json                    NDJSON 输出 {"probe","status","value","expected"}
    --only <探测点>           只跑一个探测点
    --data-root <目录>        数据根目录（缺省 "memory"；或设 CLAW_DATA_ROOT）
    其余阈值与环境变量（CLAW_PROBE_*）见 health-probe.sh 文件头注释

退出码: 0=成功 1=校验失败 2=执行能力缺失（NotRun） 64=用法错误
"#;
    if code == 0 {
        println!("{text}");
    } else {
        eprintln!("{text}");
    }
    exit(code);
}

// ---- 旗标解析（手写；`--name value` 与布尔 `--name`）------------------------

struct FlagParser<'a> {
    args: &'a [String],
    index: usize,
}

impl<'a> FlagParser<'a> {
    fn new(args: &'a [String]) -> Self {
        Self { args, index: 0 }
    }

    /// 下一个待处理旗标名（已消费的跳过）；全部处理完返回 `None`。
    fn peek(&mut self) -> Option<&'a str> {
        self.args.get(self.index).map(String::as_str)
    }

    /// 消费当前旗标的值（`--name value` 形式的 `value`）；缺值即退出 64，
    /// 不把解析器留在原地（否则 peek 循环会重复看到同一旗标）。
    fn take_value(&mut self, name: &str) -> Option<String> {
        match self.args.get(self.index + 1).cloned() {
            Some(value) => {
                self.index += 2;
                Some(value)
            }
            None => {
                eprintln!("xtask: 旗标 {name} 缺少值");
                exit(64);
            }
        }
    }

    fn consume_bool(&mut self) {
        self.index += 1;
    }
}

fn env_opt(name: &str) -> Option<String> {
    match std::env::var(name) {
        Ok(value) if !value.is_empty() => Some(value),
        _ => None,
    }
}

// ---- bundle ------------------------------------------------------------------

fn cmd_bundle(rest: &[String]) {
    let mut bin_dir = env_opt("CLAW_DEPLOY_BIN_DIR");
    let mut robotd = env_opt("ROBOTD_BIN_PATH");
    let mut repo_root: Option<String> = env_opt("CLAW_DEPLOY_REPO_ROOT");
    let mut out_dir = env_opt("CLAW_DEPLOY_OUT_DIR");
    let mut cross_gcc = env_opt("CLAW_DEPLOY_CROSS_GCC");
    let mut qemu = env_opt("CLAW_DEPLOY_QEMU");
    let mut sysroot = env_opt("CLAW_DEPLOY_SYSROOT");
    let mut lib_src_dirs: Vec<PathBuf> = Vec::new();

    let mut parser = FlagParser::new(rest);
    while let Some(flag) = parser.peek() {
        match flag {
            "--bin-dir" => bin_dir = parser.take_value("--bin-dir"),
            "--robotd" => robotd = parser.take_value("--robotd"),
            "--lib-src" => {
                if let Some(value) = parser.take_value("--lib-src") {
                    lib_src_dirs.push(PathBuf::from(value));
                } else {
                    usage(64);
                }
            }
            "--repo-root" => repo_root = parser.take_value("--repo-root"),
            "--out" => out_dir = parser.take_value("--out"),
            "--gcc" => cross_gcc = parser.take_value("--gcc"),
            "--qemu" => qemu = parser.take_value("--qemu"),
            "--sysroot" => sysroot = parser.take_value("--sysroot"),
            "--readelf" => {
                // ELF 解析为 Rust 内建；旗标仅为与旧脚本调用约定兼容而接受。
                let _ = parser.take_value("--readelf");
            }
            "-h" | "--help" => usage(0),
            other => {
                eprintln!("xtask bundle: 未知参数: {other}");
                usage(64);
            }
        }
    }
    let (Some(bin_dir), Some(out_dir)) = (bin_dir, out_dir) else {
        eprintln!("xtask bundle: 缺必选参数：--bin-dir 与 --out");
        usage(64);
    };

    let inputs = claw_deploy_core::bundle::BundleInputs {
        bin_dir: PathBuf::from(bin_dir),
        robotd: robotd.map(PathBuf::from),
        lib_src_dirs,
        repo_root: PathBuf::from(repo_root.unwrap_or_else(|| {
            // 缺省按 xtask 所在位置推断（<仓库根>/xtask → 仓库根），
            // 对齐脚本"按本脚本所在位置自动推断"。
            runner::repo_root().to_string_lossy().into_owned()
        })),
        out_dir: PathBuf::from(out_dir),
        cross_gcc: cross_gcc.unwrap_or_else(|| "aarch64-linux-gnu-gcc".to_string()),
        qemu: claw_deploy_core::bundle::default_qemu(qemu.as_ref().map(PathBuf::from).as_ref()),
        sysroot,
    };

    let result = run_bundle(&inputs);
    if let Err(error) = result {
        eprintln!("{error}");
        eprintln!("xtask bundle: 组装失败（退出 1）；包目录保留待人工检查");
        exit(1);
    }
}

fn run_bundle(
    inputs: &claw_deploy_core::bundle::BundleInputs,
) -> Result<(), claw_deploy_core::bundle::BundleError> {
    let mut outcome = claw_deploy_core::bundle::assemble(inputs)?;
    let (startup_cmd, startup_out) = claw_deploy_core::bundle::run_startup_check(inputs)?;
    outcome.startup_cmd = startup_cmd;
    outcome.startup_out = startup_out;
    let (packed_count, manifest_lines) = claw_deploy_core::bundle::write_manifests(inputs)?;
    outcome.packed_count = packed_count;
    outcome.manifest_lines = manifest_lines;
    claw_deploy_core::bundle::verify_bundle(&inputs.out_dir, &inputs.cross_gcc)?;
    for line in claw_deploy_core::bundle::format_summary(&outcome, &inputs.out_dir) {
        println!("{line}");
    }
    Ok(())
}

// ---- deploy-verify -----------------------------------------------------------

fn cmd_deploy_verify(rest: &[String]) {
    let mut bundle_dir: Option<String> = None;
    let mut cross_gcc: Option<String> = None;
    let mut parser = FlagParser::new(rest);
    while let Some(flag) = parser.peek() {
        match flag {
            // --bundle 为 --bundle-dir 的同义别名（调用侧两种拼法等价）。
            "--bundle-dir" | "--bundle" => bundle_dir = parser.take_value(flag),
            "--gcc" => cross_gcc = parser.take_value("--gcc"),
            "-h" | "--help" => usage(0),
            other => {
                eprintln!("xtask deploy-verify: 未知参数: {other}");
                usage(64);
            }
        }
    }
    let Some(bundle_dir) = bundle_dir else {
        eprintln!("xtask deploy-verify: 缺必选参数：--bundle-dir");
        usage(64);
    };
    let gcc = cross_gcc.unwrap_or_else(|| "aarch64-linux-gnu-gcc".to_string());
    match claw_deploy_core::bundle::verify_bundle(std::path::Path::new(&bundle_dir), &gcc) {
        Ok(outcome) => {
            let sonames_display: String = outcome
                .sonames
                .iter()
                .map(|soname| format!(" {soname}"))
                .collect();
            let host_provided_display: String = outcome
                .host_provided
                .iter()
                .map(|soname| format!(" {soname}"))
                .collect();
            println!(
                "deploy-verify: PASS {}（MANIFEST 自校验 OK；file-count={}；shared-libs ({}):{}；host-provided (glibc family):{}；包内 claw ELF 身份、NEEDED 自足（glibc 家族按宿主 ABI）、fail-closed 复查过）",
                bundle_dir,
                outcome.packed_count,
                outcome.lib_subdir,
                sonames_display,
                host_provided_display
            );
        }
        Err(error) => {
            eprintln!("{error}");
            eprintln!("xtask deploy-verify: 静态校验失败（退出 1）");
            exit(1);
        }
    }
}

// ---- probe -------------------------------------------------------------------

const PROBE_LIST: [&str; 2] = ["storage_ledger", "wal_db_sizes"];

fn cmd_probe(rest: &[String]) {
    let mut json_mode = false;
    let mut only: Option<String> = None;
    let mut data_root: Option<String> = None;
    let mut memory_db: Option<String> = None;
    let mut graph_db: Option<String> = None;
    let mut max_db_bytes: Option<u64> = None;
    let mut per_db_soft: Option<u64> = None;
    let mut per_db_hard: Option<u64> = None;
    let mut combined_soft: Option<u64> = None;
    let mut combined_hard: Option<u64> = None;
    let mut ledger_max: Option<u64> = None;

    let mut parser = FlagParser::new(rest);
    while let Some(flag) = parser.peek() {
        match flag {
            "--json" => {
                json_mode = true;
                parser.consume_bool();
            }
            "--only" => only = parser.take_value("--only"),
            "--data-root" => data_root = parser.take_value("--data-root"),
            "--memory-db" => memory_db = parser.take_value("--memory-db"),
            "--graph-db" => graph_db = parser.take_value("--graph-db"),
            "--max-db-bytes" => max_db_bytes = parse_u64_flag(&mut parser, "--max-db-bytes"),
            "--wal-per-db-soft" => per_db_soft = parse_u64_flag(&mut parser, "--wal-per-db-soft"),
            "--wal-per-db-hard" => per_db_hard = parse_u64_flag(&mut parser, "--wal-per-db-hard"),
            "--wal-combined-soft" => {
                combined_soft = parse_u64_flag(&mut parser, "--wal-combined-soft");
            }
            "--wal-combined-hard" => {
                combined_hard = parse_u64_flag(&mut parser, "--wal-combined-hard");
            }
            "--ledger-max-reserved-bytes" => {
                ledger_max = parse_u64_flag(&mut parser, "--ledger-max-reserved-bytes");
            }
            "-h" | "--help" => usage(0),
            other => {
                eprintln!("xtask probe: 未知参数: {other}");
                usage(64);
            }
        }
    }

    let mut defaults = match claw_probe_core::ProbeDefaults::from_env() {
        Ok(defaults) => defaults,
        Err(error) => {
            eprintln!("xtask probe: {error}");
            exit(64);
        }
    };
    if let Some(root) = data_root {
        defaults.data_root = PathBuf::from(root);
    }
    if let Some(path) = memory_db {
        defaults.memory_db = Some(PathBuf::from(path));
    }
    if let Some(path) = graph_db {
        defaults.graph_db = Some(PathBuf::from(path));
    }
    if let Some(value) = max_db_bytes {
        defaults.limits.max_db_bytes = value;
    }
    if let Some(value) = per_db_soft {
        defaults.limits.per_db_soft = value;
    }
    if let Some(value) = per_db_hard {
        defaults.limits.per_db_hard = value;
    }
    if let Some(value) = combined_soft {
        defaults.limits.combined_soft = value;
    }
    if let Some(value) = combined_hard {
        defaults.limits.combined_hard = value;
    }
    if let Some(value) = ledger_max {
        defaults.ledger_max_reserved_bytes = value;
    }

    // --only 名单校验（脚本 :673-677：未知探测点 → 64）。
    if let Some(name) = &only
        && !PROBE_LIST.contains(&name.as_str())
    {
        eprintln!(
            "xtask probe: 未知探测点: {name}\n本命令覆盖文件类探测点: {}\n（binary_alive/gateway_tcp/agent_socket_observe/log_tail/disk_free 仍归 health-probe.sh，不在本命令名单）",
            PROBE_LIST.join(" ")
        );
        exit(64);
    }

    let ledger_path = defaults.derived_ledger_path();
    let memory_db_path = defaults.derived_memory_db();
    let graph_db_path = defaults.derived_graph_db();

    let mut worst = 0;
    let names: Vec<String> = match &only {
        Some(name) => vec![name.clone()],
        None => PROBE_LIST.iter().map(|name| (*name).to_string()).collect(),
    };
    if !json_mode && only.is_none() {
        println!(
            "== 文件类健康探测（claw-probe-core 下沉版；缺省口径见 health-probe.sh 文件头）=="
        );
    }
    for name in &names {
        // 名单已在入口校验：非 storage_ledger 即 wal_db_sizes。
        let result = if name == "storage_ledger" {
            claw_probe_core::ledger::probe_storage_ledger(
                &ledger_path,
                defaults.ledger_max_reserved_bytes,
            )
        } else {
            claw_probe_core::threshold::probe_wal_db_sizes(
                &memory_db_path,
                &graph_db_path,
                &defaults.limits,
            )
        };
        worst = claw_probe_core::report::worst_exit(worst, result.status.exit_code());
        if json_mode {
            println!("{}", result.ndjson_line());
        } else {
            println!("{}", result.human_line());
        }
    }
    if !json_mode && only.is_none() {
        println!("== 汇总 ==");
    }
    exit(worst);
}

fn parse_u64_flag(parser: &mut FlagParser, name: &str) -> Option<u64> {
    let raw = parser.take_value(name)?;
    match raw.parse::<u64>() {
        Ok(value) => Some(value),
        Err(_) => {
            eprintln!("xtask probe: 旗标 {name}='{raw}' 不是非负整数");
            exit(64);
        }
    }
}
