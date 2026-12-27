//! shell-static：部署脚本契约门禁的唯一事实源。
//!
//! 规则集最初从 scripts/check-deploy-contracts.ps1 迁入本模块。当前
//! scripts/quality-native-gates.py --gate deploy-script-contracts 负责解析 xtask
//! 二进制或调用 Cargo，再透传 shell-static 的输出和退出码：
//!
//! 1. `bash -n` 对全部目标（通用层 5 个 + 板卡层 deploy/**）逐文件执行；
//!    全部通过时汇总，失败路径附带对应文件与缩进的 bash 输出。
//! 2. `shellcheck --severity=warning` 逐文件并发执行（目标文件互不依赖，容器
//!    实测批量单调用 ~1.4s 是 16 文件解析成本之和，并行后墙钟=最重文件）；
//!    工具不可用时显式 SKIP 登记，绝不当作通过；单文件失败精确归因。
//! 3. `test-health-probe.sh` 与 `test-deploy-bundle.sh` 回归自证经 Runner 执行，
//!    汇总行 fail-closed 解析（无汇总行 = 失败），SKIP 显式登记。
//!
//! 按候选序限时探活，要求输出含 `GNU bash` 版本横幅。Windows 额外检查
//! 候选能读取门禁使用的盘符路径，避免误选只能访问 Linux 路径的 WSL 启动器。
//! 全部候选不可用时显式 NotRun 退出 2，绝不静默落到必坏启动器。
//!
//! 三块互不依赖（bash -n 批、shellcheck 并行、自证脚本）经 `std::thread::scope`
//! 并发执行，自证块内两个脚本（test-health-probe / test-deploy-bundle）也互不
//! 依赖、再开一层并发——总墙钟等于最慢一件工作而非求和；各并发单元只捕获
//! 输出，主线程按固定顺序汇总打印。输出精简：全部通过只记一条汇总行、
//! 自证通过只保留汇总判定行；失败路径全量转储归因，判定行与退出码语义不变。
//!
//! 退出语义与旧脚本对齐：0 = 全部通过且 SKIP 如实登记；1 = 任一 FAIL；
//! 2 = bash 不可用（本机 NotRun，本地门禁按建议性处理，CI 视为失败）。

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::exit;
use std::time::Duration;

use crate::runner::{CommandSpec, RawResult, RunError, Runner};

/// 通用层脚本名单（漏一个就是契约缺口；逐行迁移自旧脚本 `$deployScripts`）。
/// 旧脚本头部注释写「four」，实际名单 5 个——以名单为准。
const GENERIC_SCRIPTS: [&str; 5] = [
    "preflight.sh",
    "health-probe.sh",
    "deploy-bundle.sh",
    "test-health-probe.sh",
    "test-deploy-bundle.sh",
];

/// 自证脚本汇总行头部（旧正则 `'== 汇总：通过 (\d+) / 失败 (\d+) =='` 的
/// 手写解析前缀；std only 不引 regex）。
const SUMMARY_HEAD: &str = "== 汇总：通过 ";
const SUMMARY_MID: &str = " / 失败 ";
const SUMMARY_TAIL: &str = " ==";

/// bash / shellcheck 探活的超时上限：损坏的启动器可能挂起而非快速失败，
/// 每个候选限时 5 秒，总探测时长有界。
const TOOL_PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// 探活横幅标记：真实 bash 的 `--version` 输出必含 `GNU bash`；
/// WSL 启动器退出 0 但输出的是 WSL 错误文本，不含该横幅。
const BASH_BANNER_MARK: &str = "GNU bash";

// ---- 目标发现 ----------------------------------------------------------------------

/// 一个门禁目标：展示标签 + 磁盘路径 + 存在性（存在性预检一次，两个块共用）。
pub struct ShellTarget {
    /// 判定行中的展示名：通用层为文件名，板卡层为 `deploy/<相对路径>`。
    pub label: String,
    /// 绝对路径。
    pub path: PathBuf,
    /// 文件是否存在（旧脚本 Test-Path -PathType Leaf 预检的等价物）。
    pub exists: bool,
}

/// 发现全部门禁目标：通用层按名枚举 + 板卡层 `deploy/` 递归发现（排除
/// payload/ 生成物落点，按全路径排序）。规则逐行迁移自旧脚本，行为不变。
#[must_use]
pub fn discover_targets(repo_root: &Path) -> Vec<ShellTarget> {
    let mut targets = Vec::new();
    for name in GENERIC_SCRIPTS {
        let path = repo_root.join("scripts").join("deploy").join(name);
        let exists = path.is_file();
        targets.push(ShellTarget {
            label: name.to_string(),
            path,
            exists,
        });
    }
    let mut board_scripts = Vec::new();
    walk_scripts(&repo_root.join("deploy"), &mut board_scripts);
    board_scripts.sort();
    for path in board_scripts {
        let exists = path.is_file();
        targets.push(ShellTarget {
            label: board_label(repo_root, &path),
            path,
            exists,
        });
    }
    targets
}

/// 板卡层标签：`deploy/` + 相对 `deploy/` 目录的正斜杠路径（旧脚本
/// Substring+Replace 的等价物——它截掉的前缀是 `<仓库根>\deploy`）。
/// 前缀剥离失败时回退为完整正斜杠路径，不 panic。
fn board_label(repo_root: &Path, script: &Path) -> String {
    let deploy_root = repo_root.join("deploy");
    let relative = script.strip_prefix(&deploy_root).unwrap_or(script);
    format!("deploy/{}", relative.to_string_lossy().replace('\\', "/"))
}

/// 递归收集 `*.sh`：payload/ 目录在进入前剪枝（生成物落点不参与门禁——
/// 它的源脚本已在同一轮被检查，扫副本只会重复噪音并放大归档目录）；
/// 不可读子目录按空处理（deploy/ 在仓库内恒可读，实践中不可达）。
fn walk_scripts(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            if path
                .file_name()
                .map(|name| name == "payload")
                .unwrap_or(false)
            {
                continue;
            }
            walk_scripts(&path, out);
        } else if path.extension().map(|ext| ext == "sh").unwrap_or(false) {
            out.push(path);
        }
    }
}

// ---- bash 发现（环境无关） ----------------------------------------------------------

/// bash 探活结果：选中（附版本横幅证据）或跳过（附原因）。
#[derive(Debug, Clone, PartialEq)]
pub enum BashProbeOutcome {
    /// 探活通过，附 `--version` 首行证据。
    Selected { evidence: String },
    /// 探活未通过，附原因（超时 / 无法启动 / 无横幅 / 退出码）。
    Skipped { reason: String },
}

/// bash 探活登记：按候选序逐个尝试的结果与最终选中项。
pub struct BashDiscovery {
    /// 已尝试的候选与结果（选中即止，后续候选不再探测）。
    pub attempts: Vec<(PathBuf, BashProbeOutcome)>,
    /// 最终选中的 bash 路径；`None` = 全部不可用。
    pub selected: Option<PathBuf>,
}

/// 候选序：PATH 各目录中的 bash(.exe) 逐一列出（保持 PATH 顺序、去重），
/// 之后补标准 Git 安装位置（Windows 依次为：注册表 GitForWindows InstallPath
/// ——HKLM/HKCU 经 reg.exe 查询，覆盖装在任意目录的标准安装；Program Files
/// 系列环境变量下的 `Git\usr\bin\bash.exe`；全部盘符根下 Program Files 与
/// Program Files (x86) 中的 Git——覆盖装在非 C 盘的标准安装，本仓库宿主实测
/// `D:\Program Files\Git`；Unix：/usr/bin/bash、/bin/bash）。
/// 仅保留磁盘上真实存在的候选——不存在的路径不进探活队列。
#[must_use]
pub fn bash_candidate_paths(runner: &dyn Runner) -> Vec<PathBuf> {
    let exe = if cfg!(windows) { "bash.exe" } else { "bash" };
    let mut candidates: Vec<PathBuf> = path_dirs().into_iter().map(|dir| dir.join(exe)).collect();
    if cfg!(windows) {
        candidates.extend(git_registry_install_paths(runner));
        for root_var in ["ProgramFiles", "ProgramFiles(x86)", "ProgramW6432"] {
            if let Some(root) = std::env::var_os(root_var) {
                candidates.push(
                    PathBuf::from(root)
                        .join("Git")
                        .join("usr")
                        .join("bin")
                        .join("bash.exe"),
                );
            }
        }
        candidates.extend(drive_root_git_candidates());
    } else {
        candidates.push(PathBuf::from("/usr/bin/bash"));
        candidates.push(PathBuf::from("/bin/bash"));
    }
    let mut seen = HashSet::new();
    candidates.retain(|candidate| candidate.is_file() && seen.insert(candidate.clone()));
    candidates
}

/// 解析 `reg query <hive>\SOFTWARE\GitForWindows /v InstallPath` 的输出：
/// 取每行 REG_SZ 之后的值（形如 `    InstallPath    REG_SZ    D:\Program Files\Git`），
/// 返回 `<InstallPath>\usr\bin\bash.exe`。无 InstallPath 值的行一律忽略。
fn parse_reg_install_path(output: &str) -> Vec<PathBuf> {
    const MARK: &str = "REG_SZ";
    let mut out = Vec::new();
    for line in output.lines() {
        let Some(at) = line.find(MARK) else {
            continue;
        };
        let value = line[at + MARK.len()..].trim();
        if value.is_empty() {
            continue;
        }
        out.push(
            PathBuf::from(value)
                .join("usr")
                .join("bin")
                .join("bash.exe"),
        );
    }
    out
}

/// 注册表登记的 Git for Windows 安装位置（HKLM 与 HKCU 都查；reg.exe 不可用
/// 或查询失败时跳过该层——后续还有环境变量与盘符扫描两层兜底）。
fn git_registry_install_paths(runner: &dyn Runner) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for hive_key in [
        "HKLM\\SOFTWARE\\GitForWindows",
        "HKCU\\SOFTWARE\\GitForWindows",
    ] {
        let spec = CommandSpec::new("reg")
            .args(["query", hive_key, "/v", "InstallPath"])
            .timeout(TOOL_PROBE_TIMEOUT);
        if let Ok(result) = runner.run(&spec) {
            out.extend(parse_reg_install_path(&result.stdout));
        }
    }
    out
}

/// 全部盘符根下的标准 Git 安装位置：`<盘>:\Program Files\Git\usr\bin\bash.exe`
/// 与 `<盘>:\Program Files (x86)\Git\usr\bin\bash.exe`（Git for Windows 标准安装
/// 恒为 `<根>\Git\usr\bin\bash.exe` 布局）。盘符 A–Z 逐一以目录存在性过滤。
fn drive_root_git_candidates() -> Vec<PathBuf> {
    let mut out = Vec::new();
    for letter in b'A'..=b'Z' {
        let root = PathBuf::from(format!("{}:\\", letter as char));
        if !root.is_dir() {
            continue;
        }
        for program_dir in ["Program Files", "Program Files (x86)"] {
            out.push(
                root.join(program_dir)
                    .join("Git")
                    .join("usr")
                    .join("bin")
                    .join("bash.exe"),
            );
        }
    }
    out
}

/// 平台分隔的 PATH 目录列表（空 PATH 产出空表，不 panic）。
fn path_dirs() -> Vec<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()).collect()
}

/// 探活判定：`--version` 退出 0 且输出含 `GNU bash` 横幅才接受。
/// 只看退出码会误选 WSL 启动器（实测退出 0 但 execvpe 失败）。
#[must_use]
pub fn classify_bash_probe(result: &Result<RawResult, RunError>) -> BashProbeOutcome {
    match result {
        Ok(raw) => {
            let combined = combined_output(raw);
            if raw.is_pass() {
                if combined.contains(BASH_BANNER_MARK) {
                    let evidence = raw
                        .stdout
                        .lines()
                        .find(|line| line.contains(BASH_BANNER_MARK))
                        .unwrap_or(BASH_BANNER_MARK)
                        .trim()
                        .to_string();
                    BashProbeOutcome::Selected { evidence }
                } else {
                    BashProbeOutcome::Skipped {
                        reason: "退出 0 但输出无 GNU bash 版本横幅（疑似 WSL 启动器或兼容壳）"
                            .to_string(),
                    }
                }
            } else {
                BashProbeOutcome::Skipped {
                    reason: format!("退出 {}", raw.exit_display()),
                }
            }
        }
        Err(RunError::Timeout { timeout, .. }) => BashProbeOutcome::Skipped {
            reason: format!("探活超时（上限 {:.1}s）", timeout.as_secs_f64()),
        },
        Err(RunError::Spawn { context, .. }) => BashProbeOutcome::Skipped {
            reason: format!("无法启动：{context}"),
        },
    }
}

/// 按候选序探活 bash：每个候选限时检查路径和版本，失败即跳过并在
/// attempts 中登记原因；首个通过者即选中（后续候选不再探测）。
#[must_use]
pub fn discover_bash(runner: &dyn Runner) -> BashDiscovery {
    let mut discovery = BashDiscovery {
        attempts: Vec::new(),
        selected: None,
    };
    for candidate in bash_candidate_paths(runner) {
        let probe =
            CommandSpec::new(candidate.to_string_lossy().into_owned()).timeout(TOOL_PROBE_TIMEOUT);
        let probe = if cfg!(windows) {
            // WSL can report a valid GNU banner while failing to open D:/... script paths.
            probe
                .args(["-c", r#"test -r "$1" && exec "$BASH" --version"#, "--"])
                .arg(forward_slash(&crate::runner::repo_root()))
        } else {
            probe.arg("--version")
        };
        let outcome = classify_bash_probe(&runner.run(&probe));
        let selected = matches!(outcome, BashProbeOutcome::Selected { .. });
        if selected {
            discovery.selected = Some(candidate.clone());
        }
        discovery.attempts.push((candidate, outcome));
        if selected {
            break;
        }
    }
    discovery
}

// ---- shellcheck 发现 ----------------------------------------------------------------

/// shellcheck 候选序（与旧脚本一致）：PATH 优先，其次仓库 `.tmp/tools/`
/// 下的 shellcheck(.exe)。仅保留磁盘上真实存在的候选。
#[must_use]
pub fn shellcheck_candidate_paths(repo_root: &Path) -> Vec<PathBuf> {
    let exe = if cfg!(windows) {
        "shellcheck.exe"
    } else {
        "shellcheck"
    };
    let mut candidates: Vec<PathBuf> = path_dirs().into_iter().map(|dir| dir.join(exe)).collect();
    candidates.push(repo_root.join(".tmp").join("tools").join("shellcheck.exe"));
    candidates.push(repo_root.join(".tmp").join("tools").join("shellcheck"));
    let mut seen = HashSet::new();
    candidates.retain(|candidate| candidate.is_file() && seen.insert(candidate.clone()));
    candidates
}

// ---- fail-closed 解析器 ---------------------------------------------------------------

/// 解析自证汇总行 `== 汇总：通过 N / 失败 M ==`（取首个命中，等价旧正则的
/// 左端优先匹配）。无该行或数字残缺返回 `None`——调用方必须按失败处理。
#[must_use]
pub fn parse_summary(output: &str) -> Option<(u64, u64)> {
    let head_at = output.find(SUMMARY_HEAD)?;
    let after_head = &output[head_at + SUMMARY_HEAD.len()..];
    let (passed, consumed) = take_digits(after_head)?;
    let after_mid = after_head[consumed..].strip_prefix(SUMMARY_MID)?;
    let (failed, consumed) = take_digits(after_mid)?;
    after_mid[consumed..].strip_prefix(SUMMARY_TAIL)?;
    Some((passed, failed))
}

/// 取前导 ASCII 数字并返回（值, 消费字节数）；无数字或溢出 u64 视为残缺。
fn take_digits(text: &str) -> Option<(u64, usize)> {
    let end = text
        .find(|character: char| !character.is_ascii_digit())
        .unwrap_or(text.len());
    if end == 0 {
        return None;
    }
    match text[..end].parse::<u64>() {
        Ok(value) => Some((value, end)),
        Err(_) => None,
    }
}

/// 解析显式跳过行：首个 `SKIP <原因>` 行（等价旧正则 `'(?m)^SKIP (.+)$'`）。
/// 空原因不命中（与 `.+` 语义一致），原因两端空白去除。
#[must_use]
pub fn parse_skip_reason(output: &str) -> Option<String> {
    output
        .lines()
        .find_map(|line| line.strip_prefix("SKIP "))
        .filter(|reason| !reason.is_empty())
        .map(|reason| reason.trim().to_string())
}

/// 双路输出合并（旧脚本 `2>&1` 的等价捕获视角；stdout 在前 stderr 在后）。
fn combined_output(result: &RawResult) -> String {
    format!("{}{}", result.stdout, result.stderr)
}

/// 传给 bash / shellcheck 的路径形式：绝对路径 + 正斜杠（旧脚本
/// Convert-ToBashPath 的等价物）。
fn forward_slash(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

// ---- 并发块 --------------------------------------------------------------------------

/// 一个并发块的捕获输出与失败计数（SKIP/PASS 不计失败）。
struct BlockReport {
    lines: Vec<String>,
    fails: u64,
}

impl BlockReport {
    fn new() -> Self {
        Self {
            lines: Vec::new(),
            fails: 0,
        }
    }

    /// 非失败行（PASS / SKIP / 信息登记）。
    fn emit(&mut self, line: String) {
        self.lines.push(line);
    }

    /// 失败行：计入失败数（判定语义：任一 FAIL → 总退出 1）。
    fn fail(&mut self, line: String) {
        self.fails += 1;
        self.lines.push(line);
    }

    /// 缩进 4 空格转储子进程输出（旧脚本自证输出的同款处理）。
    fn dump_text(&mut self, text: &str) {
        for line in text.trim().lines() {
            self.lines.push(format!("    {line}"));
        }
    }

    fn dump_output(&mut self, result: &RawResult) {
        self.dump_text(&combined_output(result));
    }
}

/// 回收并发块；块内不 panic（错误一律走 BlockReport），若真的异常终止则
/// fail-closed 记一条 FAIL，绝不静默丢失整块。必须在 thread::scope 闭包内
/// 调用（ScopedJoinHandle 的生命周期受 scope 约束）。
fn finish_block(handle: std::thread::ScopedJoinHandle<'_, BlockReport>) -> BlockReport {
    handle.join().unwrap_or_else(|_| {
        let mut report = BlockReport::new();
        report.fail("[FAIL] 并发块异常终止（fail-closed，不得静默丢失）".to_string());
        report
    })
}

/// 第 1 块：bash -n 逐文件检查；全部通过时汇总，失败保留文件归因和原始输出。
fn run_syntax_block(runner: &dyn Runner, bash: &Path, targets: &[ShellTarget]) -> BlockReport {
    let mut report = BlockReport::new();
    let bash_program = bash.to_string_lossy().into_owned();
    for target in targets {
        if !target.exists {
            report.fail(format!("[FAIL] bash -n {}: 脚本不存在", target.label));
            continue;
        }
        // Bash only parses its first script argument; later paths would be positional arguments.
        let single = CommandSpec::new(bash_program.clone())
            .arg("-n")
            .arg(forward_slash(&target.path));
        match runner.run(&single) {
            Ok(result) if result.is_pass() => {
                report.emit(format!("[PASS] bash -n {}", target.label));
            }
            Ok(result) => {
                report.fail(format!(
                    "[FAIL] bash -n {}（退出码 {}）",
                    target.label,
                    result.exit_display()
                ));
                report.dump_output(&result);
            }
            Err(error) => {
                report.fail(format!("[FAIL] bash -n {}（{error}）", target.label));
            }
        }
    }
    if report.fails == 0 && !targets.is_empty() {
        report.lines = vec![format!(
            "[PASS] bash -n {} 个目标（逐文件检查通过）",
            targets.len()
        )];
    }
    report
}

/// 第 2 块：shellcheck 逐文件并行静态检查。目标文件互不依赖，逐文件并发
/// spawn（容器实测批量单调用 ~1.4s 是 16 文件解析成本之和，并行后墙钟=
/// 最重文件 ~0.4s）。判定语义不变：工具不可用（候选为空，或全部调用
/// Spawn/Timeout 失败）→ 显式 SKIP 不算通过；全部通过 → 一条汇总行
/// （输出精简）；任一文件失败 → 旧脚本逐文件判定行 + 缩进输出归因。
fn run_shellcheck_block(
    runner: &dyn Runner,
    targets: &[ShellTarget],
    repo_root: &Path,
) -> BlockReport {
    let mut report = BlockReport::new();
    let Some(shellcheck) = shellcheck_candidate_paths(repo_root).into_iter().next() else {
        report.emit(
            "[SKIP] shellcheck 不可用（PATH 与 .tmp/tools 均无 shellcheck 可执行文件）：\
             静态检查未执行，如实登记"
                .to_string(),
        );
        return report;
    };
    let shellcheck_program = shellcheck.to_string_lossy().into_owned();
    report.emit(format!("[shellcheck] 使用 {}", shellcheck.display()));

    let existing: Vec<&ShellTarget> = targets.iter().filter(|target| target.exists).collect();
    if existing.is_empty() {
        return report;
    }
    // 逐文件并行：句柄顺序 = 目标顺序，join 后顺序天然保持（固定输出序）。
    let outcomes: Vec<Result<RawResult, RunError>> = std::thread::scope(|scope| {
        let handles: Vec<_> = existing
            .iter()
            .map(|target| {
                let program = shellcheck_program.clone();
                let path = forward_slash(&target.path);
                scope.spawn(move || {
                    runner.run(
                        &CommandSpec::new(program)
                            .arg("--severity=warning")
                            .arg(path),
                    )
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| {
                handle.join().unwrap_or_else(|_| {
                    Err(RunError::Spawn {
                        program: shellcheck_program.clone(),
                        context: "并行任务异常终止（fail-closed）".to_string(),
                    })
                })
            })
            .collect()
    });

    // 全部调用都 Spawn/Timeout 失败 = 工具在本环境不可用 → 一条 SKIP（不算
    // 通过）；只要有任一文件产出判定，就按文件逐一判定（失败精确归因）。
    if outcomes.iter().all(|outcome| {
        matches!(
            outcome,
            Err(RunError::Spawn { .. } | RunError::Timeout { .. })
        )
    }) {
        let reason = outcomes
            .iter()
            .find_map(|outcome| match outcome {
                Err(error) => Some(error.to_string()),
                Ok(_) => None,
            })
            .unwrap_or_default();
        report.emit(format!(
            "[SKIP] shellcheck 不可用（逐文件调用全部无法执行：{reason}）：静态检查未执行，如实登记"
        ));
        return report;
    }

    let mut all_pass = true;
    for (target, outcome) in existing.iter().zip(&outcomes) {
        match outcome {
            Ok(result) if result.is_pass() => {}
            Ok(result) => {
                all_pass = false;
                report.fail(format!(
                    "[FAIL] shellcheck --severity=warning {}（退出码 {}）",
                    target.label,
                    result.exit_display()
                ));
                report.dump_output(result);
            }
            Err(error) => {
                all_pass = false;
                report.fail(format!(
                    "[FAIL] shellcheck --severity=warning {}（{error}）",
                    target.label
                ));
            }
        }
    }
    if all_pass {
        report.emit(format!(
            "[PASS] shellcheck --severity=warning {} 个目标（并行一次通过）",
            existing.len()
        ));
    } else {
        for (target, outcome) in existing.iter().zip(&outcomes) {
            if let Ok(result) = outcome
                && result.is_pass()
            {
                report.emit(format!(
                    "[PASS] shellcheck --severity=warning {}",
                    target.label
                ));
            }
        }
    }
    report
}

/// 自证脚本的 bash 调用：两类环境补正，均仅在对应文件真实存在时注入
/// （不猜路径、不伪造能力）：
/// 1. 把选中 bash 所在目录前置到子进程 PATH——自证脚本依赖同目录的
///    coreutils（dirname/mktemp/truncate/wc），而门禁环境 PATH 可能只登记了
///    `Git\cmd`（有 git.exe、无 bash.exe/coreutils），甚至完全没有 Git 目录；
///    前置而非替换，python3 等仍从继承 PATH 解析。
/// 2. CLAW_PROBE_BIN 指向 $CARGO_TARGET_DIR/debug/claw（Windows 为 claw.exe），
///    health-probe.sh :299 的第一查找序）——容器内 $REPO_ROOT/target 是宿主
///    产物挂载（Windows 构建），Linux 版 claw 只在 /target；不注入时 storage_
///    ledger / wal_db_sizes 用例如实退出 2（unavailable），注入后执行真实探测。
fn selftest_bash_spec(bash_program: &str, script_path: &str, bash: &Path) -> CommandSpec {
    let mut spec = CommandSpec::new(bash_program.to_string()).arg(script_path);
    if let Some(tools_dir) = bash.parent() {
        let separator = if cfg!(windows) { ";" } else { ":" };
        let inherited = std::env::var("PATH").unwrap_or_default();
        spec = spec.env(
            "PATH",
            format!("{}{}{inherited}", tools_dir.display(), separator),
        );
    }
    if let Some(target_root) = std::env::var_os("CARGO_TARGET_DIR") {
        let claw = PathBuf::from(target_root)
            .join("debug")
            .join(format!("claw{}", std::env::consts::EXE_SUFFIX));
        if claw.is_file() {
            spec = spec.env("CLAW_PROBE_BIN", forward_slash(&claw));
        }
    }
    spec
}

/// 第 3 块：两个自证脚本的回归执行与 fail-closed 汇总解析。
/// 两个脚本互不依赖，块内并发执行（第 1 轮容器实测：串行时 bundle 布局回归
/// 排在 health-probe 全量回归之后白占墙钟）；各自只捕获输出，按固定顺序
/// （health-probe → bundle）合并，失败归因与退出语义不变。
fn run_selftest_block(runner: &dyn Runner, bash: &Path, repo_root: &Path) -> BlockReport {
    let bash_program = bash.to_string_lossy().into_owned();
    let (health, bundle) = std::thread::scope(|scope| {
        let health_handle =
            scope.spawn(|| run_health_probe_selftest(runner, &bash_program, bash, repo_root));
        let bundle_handle =
            scope.spawn(|| run_bundle_layout_selftest(runner, &bash_program, bash, repo_root));
        (finish_block(health_handle), finish_block(bundle_handle))
    });
    let mut report = BlockReport::new();
    for part in [health, bundle] {
        report.lines.extend(part.lines);
        report.fails += part.fails;
    }
    report
}

/// 3a. test-health-probe.sh：退出码 + 汇总行双重 fail-closed（无 SKIP 分支，
/// 与旧脚本一致）。通过时只保留汇总判定行（输出精简）；失败时全量转储归因。
fn run_health_probe_selftest(
    runner: &dyn Runner,
    bash_program: &str,
    bash: &Path,
    repo_root: &Path,
) -> BlockReport {
    let mut report = BlockReport::new();
    let health_probe_path = repo_root
        .join("scripts")
        .join("deploy")
        .join("test-health-probe.sh");
    if !health_probe_path.is_file() {
        report.fail("[FAIL] test-health-probe.sh 不存在：回归自证未执行".to_string());
        return report;
    }
    let spec = selftest_bash_spec(bash_program, &forward_slash(&health_probe_path), bash);
    match runner.run(&spec) {
        Ok(result) => {
            let combined = combined_output(&result);
            match parse_summary(&combined) {
                Some((passed, failed)) if result.is_pass() => {
                    if passed == 0 || failed != 0 {
                        report.dump_output(&result);
                        report.fail(format!(
                            "[FAIL] test-health-probe.sh 汇总异常：通过 {passed} / 失败 {failed}"
                        ));
                    } else {
                        report.emit(format!(
                            "[PASS] test-health-probe.sh 回归自证：通过 {passed} / 失败 {failed}"
                        ));
                    }
                }
                Some(_) => {
                    report.dump_output(&result);
                    report.fail(format!(
                        "[FAIL] test-health-probe.sh 回归自证失败（退出码 {}）",
                        result.exit_display()
                    ));
                }
                None if result.is_pass() => {
                    report.dump_output(&result);
                    report.fail(
                        "[FAIL] test-health-probe.sh 退出 0 但未产出汇总行（空跑不等于通过，fail-closed）"
                            .to_string(),
                    );
                }
                None => {
                    report.dump_output(&result);
                    report.fail(format!(
                        "[FAIL] test-health-probe.sh 回归自证失败（退出码 {}）",
                        result.exit_display()
                    ));
                }
            }
        }
        Err(error) => {
            report.fail(format!(
                "[FAIL] test-health-probe.sh 回归自证执行失败（{error}）"
            ));
        }
    }
    report
}

/// 3b. test-deploy-bundle.sh：SKIP 行先于退出码判定（与旧脚本一致——脚本
/// 自身打印 SKIP 并退出 0/2 时按显式跳过登记，绝不当作通过）。通过时只保留
/// 汇总判定行（输出精简）；SKIP/失败时全量转储归因。
fn run_bundle_layout_selftest(
    runner: &dyn Runner,
    bash_program: &str,
    bash: &Path,
    repo_root: &Path,
) -> BlockReport {
    let mut report = BlockReport::new();
    let bundle_test_path = repo_root
        .join("scripts")
        .join("deploy")
        .join("test-deploy-bundle.sh");
    if !bundle_test_path.is_file() {
        report.fail("[FAIL] test-deploy-bundle.sh 不存在：共享库布局回归未执行".to_string());
        return report;
    }
    let spec = selftest_bash_spec(bash_program, &forward_slash(&bundle_test_path), bash);
    match runner.run(&spec) {
        Ok(result) => {
            let combined = combined_output(&result);
            if let Some(reason) = parse_skip_reason(&combined) {
                report.emit(format!("[SKIP] test-deploy-bundle.sh：{reason}"));
            } else if !result.is_pass() {
                report.dump_output(&result);
                report.fail(format!(
                    "[FAIL] test-deploy-bundle.sh 回归失败（退出码 {}）",
                    result.exit_display()
                ));
            } else {
                match parse_summary(&combined) {
                    None => {
                        report.dump_output(&result);
                        report.fail(
                            "[FAIL] test-deploy-bundle.sh 退出 0 但未产出汇总行（空跑不等于通过，fail-closed）"
                                .to_string(),
                        );
                    }
                    Some((passed, failed)) if passed == 0 || failed != 0 => {
                        report.dump_output(&result);
                        report.fail(format!(
                            "[FAIL] test-deploy-bundle.sh 汇总异常：通过 {passed} / 失败 {failed}"
                        ));
                    }
                    Some((passed, failed)) => {
                        report.emit(format!(
                            "[PASS] test-deploy-bundle.sh 共享库布局回归：通过 {passed} / 失败 {failed}"
                        ));
                    }
                }
            }
        }
        Err(error) => {
            report.fail(format!(
                "[FAIL] test-deploy-bundle.sh 共享库布局回归执行失败（{error}）"
            ));
        }
    }
    report
}

// ---- 编排入口 ----------------------------------------------------------------------

/// shell-static 子命令入口：bash 探活 → 目标发现 → 三块并发 → 固定顺序汇总
/// 打印 → 旧式判定行 + 退出码（0 / 1 / 2）。本函数不返回（一律 exit）。
pub fn cmd_shell_static(rest: &[String], runner: &dyn Runner) -> ! {
    match rest {
        [] => {}
        [only] if only == "-h" || only == "--help" => shell_static_usage(0),
        _ => {
            eprintln!("xtask shell-static: 不接受参数（仅 -h/--help）");
            shell_static_usage(64);
        }
    }

    let repo_root = crate::runner::repo_root();

    // 1. bash 探活（先于一切块；全部不可用 → NotRun 退出 2）。
    let discovery = discover_bash(runner);
    for (candidate, outcome) in &discovery.attempts {
        match outcome {
            BashProbeOutcome::Selected { evidence } => {
                println!("[bash] 探活：选中 {}（{evidence}）", candidate.display());
            }
            BashProbeOutcome::Skipped { reason } => {
                println!("[bash] 探活：跳过 {}：{reason}", candidate.display());
            }
        }
    }
    let Some(bash) = discovery.selected else {
        println!("[NotRun] bash 不可用：部署脚本契约（bash -n、shellcheck、回归自证）未执行");
        exit(2);
    };

    // 2. 目标发现（通用层名单 + 板卡层递归；存在性预检一次）。
    let targets = discover_targets(&repo_root);

    // 3. 三块并发执行（互不依赖：bash -n 批 / shellcheck 批 / 自证脚本），
    //    各块只捕获输出；总墙钟 = 最慢一块而非求和。
    let (syntax, shellcheck, selftest) = std::thread::scope(|scope| {
        let syntax = scope.spawn(|| run_syntax_block(runner, &bash, &targets));
        let shellcheck = scope.spawn(|| run_shellcheck_block(runner, &targets, &repo_root));
        let selftest = scope.spawn(|| run_selftest_block(runner, &bash, &repo_root));
        (
            finish_block(syntax),
            finish_block(shellcheck),
            finish_block(selftest),
        )
    });

    // 4. 固定顺序汇总打印（bash -n → shellcheck → 自证），随后判定退出。
    for line in &syntax.lines {
        println!("{line}");
    }
    for line in &shellcheck.lines {
        println!("{line}");
    }
    for line in &selftest.lines {
        println!("{line}");
    }

    let total_fails = syntax.fails + shellcheck.fails + selftest.fails;
    if total_fails > 0 {
        println!("[FAIL] 部署脚本契约：{total_fails} 项检查未过");
        exit(1);
    }
    println!(
        "[PASS] 部署脚本契约：bash -n {} 个脚本（通用 5 + 板卡层 deploy/**）、shellcheck、\
         回归自证与布局回归全部通过（或按能力显式 SKIP）",
        targets.len()
    );
    exit(0);
}

/// shell-static 专属用法（自带，避免跨模块依赖 main 的总 usage 文本）。
fn shell_static_usage(code: i32) -> ! {
    let text = r#"用法: xtask shell-static

部署脚本契约门禁的唯一事实源（scripts/quality-native-gates.py --gate deploy-script-contracts 已降级为委托层）：
  1. bash -n 全部目标逐文件执行，失败保留文件归因与输出
  2. shellcheck --severity=warning 逐文件并行执行，失败精确归因；工具不可用显式 SKIP
  3. test-health-probe.sh / test-deploy-bundle.sh 回归自证，汇总行 fail-closed 解析

bash 探活：PATH 各目录逐一探活（--version 带超时，须含 GNU bash 横幅）→
标准 Git 安装位置（注册表 InstallPath / Program Files 环境变量 / 全盘符
Program Files 扫描）→ 全部不可用显式 NotRun 退出 2，绝不静默使用损坏启动器。

退出码: 0=全过（SKIP 如实登记） 1=任一 FAIL 2=bash 不可用（NotRun）
"#;
    if code == 0 {
        println!("{text}");
    } else {
        eprintln!("{text}");
    }
    exit(code);
}

// ---- 单元测试 ------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::FakeRunner;

    #[test]
    fn syntax_checks_later_script_before_reporting_success() {
        let targets: Vec<_> = ["first.sh", "later.sh"]
            .into_iter()
            .map(|name| ShellTarget {
                label: name.into(),
                path: name.into(),
                exists: true,
            })
            .collect();
        for later_exit in [0, 2] {
            let runner = FakeRunner::new();
            runner.enqueue_exit(Some(0));
            runner.enqueue_output(Some(later_exit), "", "later syntax error\n");
            let report = run_syntax_block(&runner, Path::new("bash"), &targets);
            assert_eq!(report.fails, u64::from(later_exit != 0));
            if later_exit == 0 {
                assert_eq!(report.lines.len(), 1);
                assert!(report.lines[0].contains("[PASS] bash -n 2 个目标"));
            } else {
                assert!(
                    report
                        .lines
                        .iter()
                        .any(|line| line.contains("[FAIL] bash -n later.sh"))
                );
                assert!(
                    report
                        .lines
                        .iter()
                        .any(|line| line.contains("later syntax error"))
                );
            }
        }
    }

    #[test]
    fn real_bash_rejects_later_syntax_error_when_shellcheck_unavailable() {
        use crate::runner::SystemRunner;

        let Some(bash) = discover_bash(&SystemRunner).selected else {
            eprintln!(
                "SKIP real Bash syntax regression: no usable Bash; deterministic coverage remains"
            );
            return;
        };
        struct BashOnlyRunner(String);
        impl Runner for BashOnlyRunner {
            fn run(&self, spec: &CommandSpec) -> Result<RawResult, RunError> {
                if spec.program == self.0 {
                    SystemRunner.run(spec)
                } else {
                    Err(RunError::Spawn {
                        program: spec.program.clone(),
                        context: "shellcheck unavailable in the regression fixture".into(),
                    })
                }
            }
        }
        static TEMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "xtask-real-syntax-{}-{}",
            std::process::id(),
            TEMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::create_dir(&root).unwrap();
        let first = root.join("first valid.sh");
        let later = root.join("later invalid.sh");
        std::fs::write(&first, b"printf executed > \"$0.executed\"\n").unwrap();
        std::fs::write(&later, b"if then\n").unwrap();
        let targets = vec![
            ShellTarget {
                label: "first valid.sh".into(),
                path: first.clone(),
                exists: true,
            },
            ShellTarget {
                label: "later invalid.sh".into(),
                path: later.clone(),
                exists: true,
            },
        ];
        let runner = BashOnlyRunner(bash.to_string_lossy().into_owned());
        let syntax = run_syntax_block(&runner, &bash, &targets);
        let shellcheck = run_shellcheck_block(&runner, &targets, &root);
        let executed = root.join("first valid.sh.executed").exists();
        std::fs::remove_file(first).unwrap();
        std::fs::remove_file(later).unwrap();
        std::fs::remove_dir(root).unwrap();
        assert_eq!(syntax.fails, 1, "{:?}", syntax.lines);
        assert!(
            syntax
                .lines
                .iter()
                .any(|line| line.contains("[FAIL] bash -n later invalid.sh"))
        );
        assert_eq!(shellcheck.fails, 0, "{:?}", shellcheck.lines);
        assert!(
            shellcheck
                .lines
                .iter()
                .any(|line| line.starts_with("[SKIP] shellcheck 不可用"))
        );
        assert!(!executed, "syntax checking must not execute a script");
        eprintln!(
            "Real Bash syntax regression executed with {}",
            bash.display()
        );
    }

    /// 汇总行解析：正常行命中并返回两个计数。
    #[test]
    fn parse_summary_hit() {
        let output = "== 部署脚本回归 ==\nPASS a\nPASS b\n== 汇总：通过 12 / 失败 0 ==\n";
        assert_eq!(parse_summary(output), Some((12, 0)));
    }

    /// 汇总行解析：输出中段命中（左端优先，等价旧正则首匹配）。
    #[test]
    fn parse_summary_mid_output() {
        let output = "== 汇总：通过 3 / 失败 2 ==\n后续行 == 汇总：通过 9 / 失败 9 ==\n";
        assert_eq!(parse_summary(output), Some((3, 2)));
    }

    /// 汇总行解析：缺尾部 `==` 视为残缺（fail-closed 返回 None）。
    #[test]
    fn parse_summary_truncated_tail_is_none() {
        assert_eq!(parse_summary("== 汇总：通过 3 / 失败 2"), None);
    }

    /// 汇总行解析：无汇总行 / 数字残缺均 fail-closed。
    #[test]
    fn parse_summary_missing_or_malformed_is_none() {
        assert_eq!(parse_summary(""), None);
        assert_eq!(parse_summary("没有任何汇总"), None);
        assert_eq!(parse_summary("== 汇总：通过 / 失败 0 =="), None);
        assert_eq!(parse_summary("== 汇总：通过 3 / 失败"), None);
    }

    /// 跳过行解析：首个 SKIP 行命中并去除两端空白。
    #[test]
    fn parse_skip_reason_hit() {
        let output =
            "== 部署包布局回归 ==\nSKIP 无 aarch64 执行能力（原生/qemu/binfmt 均不可用）\n";
        assert_eq!(
            parse_skip_reason(output),
            Some("无 aarch64 执行能力（原生/qemu/binfmt 均不可用）".to_string())
        );
    }

    /// 跳过行解析：`SKIP` 无空格内容 / `SKIPX` 前缀不命中（与旧正则 `.+` 一致）。
    #[test]
    fn parse_skip_reason_not_confused_by_prefixes() {
        assert_eq!(parse_skip_reason("SKIPX not-a-skip"), None);
        assert_eq!(parse_skip_reason("SKIP   "), Some(String::new()));
        assert_eq!(parse_skip_reason("PASS everything"), None);
    }

    /// bash 探活判定：真实 bash（退出 0 + GNU bash 横幅）→ 选中并附横幅证据。
    #[test]
    fn classify_bash_probe_accepts_real_bash() {
        let raw = RawResult {
            exit_code: Some(0),
            stdout: "GNU bash, version 5.3.15(2)-release (x86_64-pc-cygwin)\n".to_string(),
            stderr: String::new(),
        };
        match classify_bash_probe(&Ok(raw)) {
            BashProbeOutcome::Selected { evidence } => {
                assert!(evidence.contains("GNU bash"));
            }
            other => panic!("真实 bash 应被选中，实际 {other:?}"),
        }
    }

    /// bash 探活判定：宿主实测缺陷——WSL 启动器退出 0 但无横幅，必须拒绝。
    #[test]
    fn classify_bash_probe_rejects_wsl_launcher() {
        let raw = RawResult {
            exit_code: Some(0),
            stdout: "wsl: 检测到 localhost 代理配置，但未镜像到 WSL\r\n".to_string(),
            stderr: "<3>WSL (65220) ERROR: execvpe(/bin/bash) failed: No such file or directory\n"
                .to_string(),
        };
        match classify_bash_probe(&Ok(raw)) {
            BashProbeOutcome::Skipped { reason } => {
                assert!(reason.contains("横幅"), "拒绝原因应说明横幅缺失：{reason}");
            }
            other => panic!("WSL 启动器必须被拒绝，实际 {other:?}"),
        }
    }

    /// 注册表 InstallPath 输出解析：取 REG_SZ 之后的安装根并拼出 bash 路径；
    /// 无值行忽略。
    #[test]
    fn parse_reg_install_path_extracts_bash_paths() {
        let output = "\r\nHKEY_LOCAL_MACHINE\\SOFTWARE\\GitForWindows\r\n    \
                      InstallPath    REG_SZ    D:\\Program Files\\Git\r\n\r\n";
        assert_eq!(
            parse_reg_install_path(output),
            vec![
                PathBuf::from("D:\\Program Files\\Git")
                    .join("usr")
                    .join("bin")
                    .join("bash.exe")
            ]
        );
        assert!(
            parse_reg_install_path(
                "ERROR: The system was unable to find the specified registry key or value."
            )
            .is_empty()
        );
        assert!(parse_reg_install_path("    InstallPath    REG_SZ    ").is_empty());
    }

    /// bash 探活判定：非零退出 / 超时 / 无法启动各自带原因跳过。
    #[test]
    fn classify_bash_probe_reports_skip_reasons() {
        let nonzero = RawResult {
            exit_code: Some(127),
            stdout: String::new(),
            stderr: String::new(),
        };
        assert!(matches!(
            classify_bash_probe(&Ok(nonzero)),
            BashProbeOutcome::Skipped { .. }
        ));
        assert!(matches!(
            classify_bash_probe(&Err(RunError::Timeout {
                program: "bash".to_string(),
                timeout: Duration::from_secs(5),
            })),
            BashProbeOutcome::Skipped { .. }
        ));
        assert!(matches!(
            classify_bash_probe(&Err(RunError::Spawn {
                program: "bash".to_string(),
                context: "not found".to_string(),
            })),
            BashProbeOutcome::Skipped { .. }
        ));
    }

    /// shellcheck 并行块：全部逐文件调用 Spawn 失败 = 工具不可用 → 一条 SKIP
    /// （不算通过也不算 FAIL，与旧脚本「工具不可用 → SKIP」语义一致）。
    #[test]
    fn shellcheck_block_all_unusable_is_skip() {
        let root = std::env::temp_dir().join("xtask-shellcheck-skip-root");
        std::fs::create_dir_all(root.join(".tmp/tools")).unwrap();
        std::fs::write(root.join(".tmp/tools/shellcheck.exe"), b"placeholder").unwrap();
        let targets = vec![
            ShellTarget {
                label: "a.sh".to_string(),
                path: root.join("a.sh"),
                exists: true,
            },
            ShellTarget {
                label: "b.sh".to_string(),
                path: root.join("b.sh"),
                exists: true,
            },
        ];
        let runner = FakeRunner::new();
        runner.enqueue_error(RunError::Spawn {
            program: "shellcheck".to_string(),
            context: "not found".to_string(),
        });
        runner.enqueue_error(RunError::Spawn {
            program: "shellcheck".to_string(),
            context: "not found".to_string(),
        });
        let report = run_shellcheck_block(&runner, &targets, &root);
        assert_eq!(report.fails, 0, "工具不可用不得计 FAIL");
        assert!(
            report
                .lines
                .iter()
                .any(|line| line.starts_with("[SKIP] shellcheck 不可用")),
            "lines={:?}",
            report.lines
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// shellcheck 并行块：混合结果 → 失败文件精确归因（退出码 + 缩进输出），
    /// 通过文件记 PASS，失败计数 = 1；全部通过 → 一条汇总行。
    #[test]
    fn shellcheck_block_mixed_results_attributed_per_file() {
        let root = std::env::temp_dir().join("xtask-shellcheck-mixed-root");
        std::fs::create_dir_all(root.join(".tmp/tools")).unwrap();
        std::fs::write(root.join(".tmp/tools/shellcheck.exe"), b"placeholder").unwrap();
        let targets = vec![
            ShellTarget {
                label: "good.sh".to_string(),
                path: root.join("good.sh"),
                exists: true,
            },
            ShellTarget {
                label: "bad.sh".to_string(),
                path: root.join("bad.sh"),
                exists: true,
            },
        ];
        let runner = FakeRunner::new();
        // 注入顺序与目标顺序无关（并行完成序不定），应答按调用顺序出队：
        // 两个调用各得一条应答，归因按目标逐条判定。
        runner.enqueue_output(Some(1), "In /x/bad.sh line 3:\n", "");
        runner.enqueue_exit(Some(0));
        let report = run_shellcheck_block(&runner, &targets, &root);
        assert_eq!(report.fails, 1, "lines={:?}", report.lines);
        assert!(
            report
                .lines
                .iter()
                .any(|line| line.contains("[FAIL] shellcheck --severity=warning")),
            "lines={:?}",
            report.lines
        );
        assert!(
            report
                .lines
                .iter()
                .any(|line| line.contains("[PASS] shellcheck --severity=warning")),
            "lines={:?}",
            report.lines
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// 目标发现：通用层 5 个 + 板卡层递归（payload/ 剪枝 + 排序），
    /// 存在性预检如实标记缺失。
    #[test]
    fn discover_targets_generic_plus_board() {
        static TEMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "xtask-shellstatic-targets-{}-{}",
            std::process::id(),
            TEMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let deploy_root = root.join("deploy").join("board-a");
        std::fs::create_dir_all(&deploy_root).unwrap();
        std::fs::create_dir_all(deploy_root.join("payload")).unwrap();
        std::fs::create_dir_all(root.join("scripts").join("deploy")).unwrap();
        std::fs::write(
            root.join("scripts").join("deploy").join("health-probe.sh"),
            "#!/bin/sh\n",
        )
        .unwrap();
        std::fs::write(deploy_root.join("install-board.sh"), "#!/bin/sh\n").unwrap();
        std::fs::write(deploy_root.join("z-later.sh"), "#!/bin/sh\n").unwrap();
        std::fs::write(deploy_root.join("payload").join("copy.sh"), "#!/bin/sh\n").unwrap();

        let targets = discover_targets(&root);
        let labels: Vec<&str> = targets.iter().map(|target| target.label.as_str()).collect();

        // payload/ 副本不得入列；板卡层按排序出现在通用层之后。
        assert!(
            !labels.iter().any(|label| label.contains("payload")),
            "labels={labels:?}"
        );
        assert!(labels.contains(&"health-probe.sh"), "labels={labels:?}");
        assert!(
            labels.contains(&"deploy/board-a/install-board.sh"),
            "labels={labels:?}"
        );
        assert!(
            labels.contains(&"deploy/board-a/z-later.sh"),
            "labels={labels:?}"
        );
        let board_labels: Vec<&str> = labels
            .iter()
            .filter(|label| label.starts_with("deploy/"))
            .copied()
            .collect();
        assert_eq!(
            board_labels,
            [
                "deploy/board-a/install-board.sh",
                "deploy/board-a/z-later.sh"
            ]
        );
        // 通用层名单中未创建的脚本 exists=false（不因目录树无此文件而 panic）。
        let preflight = targets
            .iter()
            .find(|target| target.label == "preflight.sh")
            .unwrap();
        assert!(!preflight.exists);
        let health = targets
            .iter()
            .find(|target| target.label == "health-probe.sh")
            .unwrap();
        assert!(health.exists);

        std::fs::remove_dir_all(&root).unwrap();
    }
}
