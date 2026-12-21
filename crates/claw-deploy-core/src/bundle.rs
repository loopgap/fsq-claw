//! 部署包组装编排与 fail-closed 校验集中地。
//!
//! 逐步复刻 `deploy-bundle.sh` 的组装流程（:141-430）：
//! 前置校验 → ELF 身份（Machine 必须 AArch64）→ 输出目录不得覆盖（LAW 8）→
//! 白名单拷贝 → RUNPATH 子目录推导 → NEEDED 共享库收集（解析不到或架构不符
//! 即 fail-closed）→ fail-closed 排除模式复查 → 目标架构启动检查（不设
//! `LD_LIBRARY_PATH`，2026-11-18 修复）→ FILE-COUNT / MANIFEST 生成与自校验。
//! 另提供既有部署包的静态校验（[`verify_bundle`]）供 `deploy-verify` 与
//! `claw deploy verify` 使用。

use crate::elf::{self, ElfError, Machine};
use crate::layout::derive_lib_subdir;
use crate::manifest::{self, FILE_COUNT_NAME, MANIFEST_NAME, ManifestError};
use crate::resolve::{self, probe_dirs};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::process::Stdio;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use thiserror::Error;

/// 组装输入（与 deploy-bundle.sh 旗标一一对应）。
#[derive(Debug, Clone)]
pub struct BundleInputs {
    /// 含 claw 与 claw-gateway 的 bin 目录（`--bin-dir`）。
    pub bin_dir: PathBuf,
    /// robotd 可执行文件，仅显式提供时收录（`--robotd`）。
    pub robotd: Option<PathBuf>,
    /// 共享库运行布局目录（`--lib-src`，可多个）。
    pub lib_src_dirs: Vec<PathBuf>,
    /// 仓库根，取 config.example.toml 与 docs/deploy/monitor-contract.md（`--repo-root`）。
    pub repo_root: PathBuf,
    /// 输出目录，必须不存在或为空（`--out`）。
    pub out_dir: PathBuf,
    /// 交叉 gcc 命令（脚本缺省 `aarch64-linux-gnu-gcc`）。
    pub cross_gcc: String,
    /// qemu-aarch64 路径；`None` 时按 PATH 探测（`--qemu`）。
    pub qemu: Option<PathBuf>,
    /// 显式 sysroot（`--sysroot`）；`None` 时由交叉 gcc `-print-sysroot` 解析。
    pub sysroot: Option<String>,
}

/// 目标机 glibc 家族 soname：部署包不打包，由目标机 glibc 提供（D15）。
///
/// 交叉 sysroot 的 glibc 2.31 与板端 2.36 的 ld.so 混用会触发
/// `_dl_call_libc_early_init` 断言；C 运行库属于目标发行版 ABI，包只要求
/// 目标机 glibc ≥ 二进制最高 GLIBC 需求（当前 2.30）。
pub const HOST_PROVIDED_SONAMES: &[&str] = &[
    "ld-linux-aarch64.so.1",
    "libc.so.6",
    "libdl.so.2",
    "libm.so.6",
    "libnsl.so.1",
    "libpthread.so.0",
    "libresolv.so.2",
    "librt.so.1",
    "libutil.so.1",
];

/// soname 是否由目标机 glibc 提供（不打包、不计入包内库）。
#[must_use]
pub fn is_host_provided(soname: &str) -> bool {
    HOST_PROVIDED_SONAMES.contains(&soname)
}

/// 组装完成后的可打印结果。
#[derive(Debug, Clone)]
pub struct BundleOutcome {
    /// 包内库子目录（RUNPATH 推导结果）。
    pub lib_subdir: String,
    /// 包内实际携带的共享库 soname（排序去重；不含宿主 glibc 家族）。
    pub sonames: Vec<String>,
    /// 由目标机 glibc 提供、包内不携带的 NEEDED soname。
    pub host_provided: Vec<String>,
    /// 启动检查命令描述（汇总行用）。
    pub startup_cmd: String,
    /// 启动输出首行（汇总行用）。
    pub startup_out: String,
    /// 打包文件数（不含两个清单）。
    pub packed_count: u64,
    /// MANIFEST 行（sha256sum 格式）。
    pub manifest_lines: Vec<String>,
}

/// fail-closed 复查命中项。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExclusionHit {
    /// 命中类别（与脚本一致的四类文案）。
    pub category: &'static str,
    /// 命中文件的包内相对路径。
    pub rel_path: String,
}

/// 组装/校验错误。Display 文案与脚本 `err` 行对齐。
#[derive(Debug, Error)]
pub enum BundleError {
    /// bin 目录不存在。
    #[error("deploy-bundle: FAIL bin 目录不存在: {path}")]
    BinDirMissing {
        /// 缺失的 bin 目录。
        path: String,
    },
    /// 必选可执行文件缺失或不可执行。
    #[error("deploy-bundle: FAIL 缺少可执行文件: {path}")]
    ExecutableMissing {
        /// 缺失文件。
        path: String,
    },
    /// robotd 路径不存在或不可执行。
    #[error("deploy-bundle: FAIL robotd 路径不存在或不可执行: {path}")]
    RobotdInvalid {
        /// robotd 路径。
        path: String,
    },
    /// 配置模板缺失。
    #[error(
        "deploy-bundle: FAIL 配置模板不存在: {path}（--repo-root 或 CLAW_DEPLOY_REPO_ROOT 指向仓库根）"
    )]
    TemplateMissing {
        /// 模板路径。
        path: String,
    },
    /// 协议文档缺失。
    #[error("deploy-bundle: FAIL 协议文档不存在: {path}")]
    ContractDocMissing {
        /// 文档路径。
        path: String,
    },
    /// --lib-src 目录不存在。
    #[error("deploy-bundle: FAIL --lib-src 目录不存在: {path}")]
    LibSrcMissing {
        /// 目录路径。
        path: String,
    },
    /// claw / claw-gateway ELF Machine 非 AArch64。
    #[error(
        "deploy-bundle: FAIL {name} ELF Machine='{machine}'，期望 AArch64（判据 exp3-arm64.sh:138-140 arm64_elf_identity 同口径），拒绝打包（fail-closed）"
    )]
    MachineMismatch {
        /// 文件名（claw / claw-gateway）。
        name: String,
        /// 读到的 Machine 显示值（读不出时为空串，对拍脚本）。
        machine: String,
    },
    /// robotd ELF Machine 非 AArch64。
    #[error(
        "deploy-bundle: FAIL robotd ELF Machine='{machine}'，期望 AArch64，拒绝打包（fail-closed）"
    )]
    RobotdMachineMismatch {
        /// 读到的 Machine 显示值。
        machine: String,
    },
    /// 输出目录非空（LAW 8）。
    #[error("deploy-bundle: FAIL 输出目录非空，拒绝覆盖（LAW 8：绝不覆盖既有证据）: {path}")]
    OutDirNotEmpty {
        /// 输出目录。
        path: String,
    },
    /// 拷贝或目录创建失败。
    #[error("deploy-bundle: FAIL {what}: {source}")]
    Copy {
        /// 动作描述。
        what: &'static str,
        /// 底层 IO 错误。
        #[source]
        source: std::io::Error,
    },
    /// NEEDED 共享库解析不到。
    #[error(
        "deploy-bundle: FAIL NEEDED 共享库无法解析: {soname}（bin 目录运行布局与 --lib-src 各层无此文件，交叉工具链 {cross_gcc} 也未提供）——包会缺运行库，拒绝打包（fail-closed）"
    )]
    NeededUnresolved {
        /// 解析不到的 soname。
        soname: String,
        /// 交叉 gcc 命令（文案归因）。
        cross_gcc: String,
    },
    /// NEEDED 共享库架构不符。
    #[error(
        "deploy-bundle: FAIL NEEDED 共享库架构不符: {soname} ← {source_path} Machine='{machine}'，期望 AArch64——错架构库会使真机加载失败，拒绝打包（fail-closed）"
    )]
    NeededMachineMismatch {
        /// soname。
        soname: String,
        /// 源路径。
        source_path: String,
        /// Machine 显示值。
        machine: String,
    },
    /// 包内可执行文件的直接依赖不能通过其自身搜索路径到达。
    #[error(
        "deploy-bundle: FAIL 包内 {executable} 的 NEEDED 共享库不可达: {soname}（仅按该程序自身 RUNPATH/RPATH 的包内 $ORIGIN 路径校验），拒绝使用部署包"
    )]
    PackagedNeededUnreachable {
        /// 包内可执行文件名。
        executable: String,
        /// 不能到达的 soname。
        soname: String,
    },
    /// 包内可执行文件到达的直接依赖架构不符。
    #[error(
        "deploy-bundle: FAIL 包内 {executable} 的 NEEDED 共享库架构不符: {soname} ← {source_path} Machine='{machine}'，期望 AArch64，拒绝使用部署包"
    )]
    PackagedNeededMachineMismatch {
        /// 包内可执行文件名。
        executable: String,
        /// soname。
        soname: String,
        /// 包内共享库路径。
        source_path: String,
        /// Machine 显示值。
        machine: String,
    },
    /// fail-closed 复查命中排除模式。
    #[error(
        "deploy-bundle: FAIL 部署包无效（fail-closed 复查未过）：包目录保留待人工检查，不得分发使用: {out_dir}；命中: {hits:?}"
    )]
    ExclusionViolation {
        /// 输出目录。
        out_dir: String,
        /// 全部命中项。
        hits: Vec<ExclusionHit>,
    },
    /// 启动检查失败。
    #[error(
        "deploy-bundle: FAIL 启动检查失败：无法证明包内 claw 可运行（{reason}）——启动检查才是可运行性证据，哈希一致不证明可运行；部署包无效（启动检查未过）：包目录保留待人工检查，不得分发使用: {out_dir}"
    )]
    StartupCheck {
        /// 失败原因（qemu/sysroot/退出码，附启动输出首行诊断）。
        reason: String,
        /// 启动输出首行（有输出时；对拍脚本 :386-388 诊断行）。
        startup_out: Option<String>,
        /// 输出目录。
        out_dir: String,
    },
    /// MANIFEST 条数与 FILE-COUNT 不一致。
    #[error(
        "deploy-bundle: FAIL MANIFEST 条数({manifest_lines})与 FILE-COUNT({packed_count})+1 不一致——枚举有缺口，拒绝打包（fail-closed）"
    )]
    ManifestCountMismatch {
        /// 清单条数。
        manifest_lines: usize,
        /// 打包文件数。
        packed_count: u64,
    },
    /// MANIFEST 自校验失败。
    #[error("deploy-bundle: FAIL MANIFEST 自校验失败（sha256sum -c 未过）: {source}")]
    ManifestSelfCheck {
        /// 底层清单错误。
        #[source]
        source: ManifestError,
    },
    /// ELF 解析失败（假 claw、截断产物等）。
    #[error("deploy-bundle: FAIL ELF 解析失败（{context}）: {source}")]
    Elf {
        /// 上下文说明。
        context: String,
        /// 底层 ELF 错误。
        #[source]
        source: ElfError,
    },
    /// 其他 IO 失败。
    #[error("deploy-bundle: FAIL {context}: {source}")]
    Io {
        /// 上下文说明。
        context: String,
        /// 底层 IO 错误。
        #[source]
        source: std::io::Error,
    },
}

/// Unix 上按权限位判断可执行（脚本 `[ -x ]`）；其他平台按文件存在判断
/// （与 Git Bash 在 Windows 上的 `-x` 行为一致）。
#[must_use]
pub fn is_executable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(path)
            .map(|meta| meta.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

/// 在 PATH 中探测命令（脚本 `command -v` 语义）。
#[must_use]
pub fn find_in_path(name: &str) -> Option<PathBuf> {
    if name.contains(std::path::MAIN_SEPARATOR) {
        return is_executable(Path::new(name)).then(|| PathBuf::from(name));
    }
    let path_var = std::env::var_os("PATH")?;
    std::env::split_paths(&path_var)
        .map(|dir| dir.join(name))
        .find(|candidate| is_executable(candidate))
}

/// 读 ELF Machine 显示值；文件读不出时为空串（对拍脚本 readelf 失败输出）。
fn read_machine_display(path: &Path) -> String {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(_) => return String::new(),
    };
    match elf::parse_header(&bytes) {
        Ok(header) => header.machine.display_name(),
        Err(_) => String::new(),
    }
}

/// fail-closed 排除模式匹配（脚本 :322-340）。
///
/// - `.git`：路径含 `/.git/` 或以 `/.git` 结尾（`*/.git/*` 与 `*/.git` 两个 glob）；
/// - base 匹配：`*.key` `*.pem` `*.p12` `id_*` `.ssh*`（密钥）、`*.db` `*.db-wal`
///   `*.db-shm` `.claw-storage-ledger.json`（数据库/用户数据）、`.claw` `logs`
///   `*.bak` `*.tmp`（用户配置/日志/临时）。
#[must_use]
pub fn exclusion_hits(rel_path: &str) -> Vec<ExclusionHit> {
    let mut hits = Vec::new();
    if rel_path.contains("/.git/") || rel_path.ends_with("/.git") {
        hits.push(ExclusionHit {
            category: ".git",
            rel_path: rel_path.to_string(),
        });
    }
    let base = rel_path.rsplit('/').next().unwrap_or(rel_path);
    let is_key = base.ends_with(".key")
        || base.ends_with(".pem")
        || base.ends_with(".p12")
        || base.starts_with("id_")
        || base.starts_with(".ssh");
    if is_key {
        hits.push(ExclusionHit {
            category: "密钥",
            rel_path: rel_path.to_string(),
        });
    }
    let is_data = base.ends_with(".db")
        || base.ends_with(".db-wal")
        || base.ends_with(".db-shm")
        || base == ".claw-storage-ledger.json";
    if is_data {
        hits.push(ExclusionHit {
            category: "数据库/用户数据",
            rel_path: rel_path.to_string(),
        });
    }
    let is_temp =
        base == ".claw" || base == "logs" || base.ends_with(".bak") || base.ends_with(".tmp");
    if is_temp {
        hits.push(ExclusionHit {
            category: "用户配置/日志/临时",
            rel_path: rel_path.to_string(),
        });
    }
    hits
}

/// 组装部署包主体（脚本 :141-345：前置校验到 fail-closed 复查为止，
/// 不含启动检查与清单——它们在 [`run_startup_check`] 与 [`write_manifests`]）。
///
/// # Errors
/// 任何 fail-closed 校验不通过或 IO 失败时返回 [`BundleError`]。
pub fn assemble(inputs: &BundleInputs) -> Result<BundleOutcome, BundleError> {
    // ---- 前置校验（脚本 :144-173）----
    if !inputs.bin_dir.is_dir() {
        return Err(BundleError::BinDirMissing {
            path: inputs.bin_dir.display().to_string(),
        });
    }
    for name in ["claw", "claw-gateway"] {
        if !is_executable(&inputs.bin_dir.join(name)) {
            return Err(BundleError::ExecutableMissing {
                path: inputs.bin_dir.join(name).display().to_string(),
            });
        }
    }
    if let Some(robotd) = &inputs.robotd
        && !is_executable(robotd)
    {
        return Err(BundleError::RobotdInvalid {
            path: robotd.display().to_string(),
        });
    }
    let config_template = inputs.repo_root.join("config.example.toml");
    if !config_template.is_file() {
        return Err(BundleError::TemplateMissing {
            path: config_template.display().to_string(),
        });
    }
    let contract_doc = inputs.repo_root.join("docs/deploy/monitor-contract.md");
    if !contract_doc.is_file() {
        return Err(BundleError::ContractDocMissing {
            path: contract_doc.display().to_string(),
        });
    }
    for dir in &inputs.lib_src_dirs {
        if !dir.is_dir() {
            return Err(BundleError::LibSrcMissing {
                path: dir.display().to_string(),
            });
        }
    }

    // ---- ELF 身份校验（脚本 :215-231）：Machine 必须 AArch64 ----
    for name in ["claw", "claw-gateway"] {
        let machine = read_machine_display(&inputs.bin_dir.join(name));
        if machine != "AArch64" {
            return Err(BundleError::MachineMismatch {
                name: name.to_string(),
                machine,
            });
        }
    }
    if let Some(robotd) = &inputs.robotd {
        let machine = read_machine_display(robotd);
        if machine != "AArch64" {
            return Err(BundleError::RobotdMachineMismatch { machine });
        }
    }

    // ---- 输出目录（脚本 :233-237）：必须不存在或为空（LAW 8）----
    if inputs.out_dir.exists() && has_any_entry(&inputs.out_dir)? {
        return Err(BundleError::OutDirNotEmpty {
            path: inputs.out_dir.display().to_string(),
        });
    }
    fs::create_dir_all(&inputs.out_dir).map_err(|source| BundleError::Copy {
        what: "输出目录创建失败",
        source,
    })?;

    // ---- 白名单拷贝（脚本 :239-247）----
    for (what, from, to) in [
        (
            "拷贝 claw 失败",
            inputs.bin_dir.join("claw"),
            inputs.out_dir.join("bin/claw"),
        ),
        (
            "拷贝 claw-gateway 失败",
            inputs.bin_dir.join("claw-gateway"),
            inputs.out_dir.join("bin/claw-gateway"),
        ),
    ] {
        copy_preserving(&from, &to).map_err(|source| BundleError::Copy { what, source })?;
    }
    if let Some(robotd) = &inputs.robotd {
        copy_preserving(robotd, &inputs.out_dir.join("bin/robotd")).map_err(|source| {
            BundleError::Copy {
                what: "拷贝 robotd 失败",
                source,
            }
        })?;
    }
    copy_preserving(
        &config_template,
        &inputs.out_dir.join("config/config.example.toml"),
    )
    .map_err(|source| BundleError::Copy {
        what: "拷贝配置模板失败",
        source,
    })?;
    copy_preserving(
        &contract_doc,
        &inputs.out_dir.join("docs/monitor-contract.md"),
    )
    .map_err(|source| BundleError::Copy {
        what: "拷贝协议文档失败",
        source,
    })?;

    // ---- RUNPATH 子目录推导（脚本 :259-275，2026-11-18 修复）----
    let claw_bytes = fs::read(inputs.bin_dir.join("claw")).map_err(|source| BundleError::Io {
        context: "读取 bin/claw 失败".to_string(),
        source,
    })?;
    let dynamic = elf::parse_dynamic(&claw_bytes).map_err(|source| BundleError::Elf {
        context: "bin/claw 动态段".to_string(),
        source,
    })?;
    let lib_subdir = derive_lib_subdir(elf::runpath_or_rpath(&dynamic));
    create_dir_all_out(&inputs.out_dir.join(&lib_subdir))?;

    // ---- NEEDED 收集（脚本 :276-318）：sort -u 后逐个解析 ----
    let mut sonames = dynamic.needed.clone();
    sonames.sort();
    sonames.dedup();
    let probe_dir_list = probe_dirs(&inputs.bin_dir, &inputs.lib_src_dirs);
    let mut bundled = Vec::new();
    let mut host_provided = Vec::new();
    for soname in &sonames {
        if is_host_provided(soname) {
            host_provided.push(soname.clone());
            continue;
        }
        let Some(resolved) = resolve::resolve_needed(soname, &probe_dir_list, &inputs.cross_gcc)
        else {
            return Err(BundleError::NeededUnresolved {
                soname: soname.clone(),
                cross_gcc: inputs.cross_gcc.clone(),
            });
        };
        let machine = read_machine_display(&resolved.source_path);
        if machine != "AArch64" {
            return Err(BundleError::NeededMachineMismatch {
                soname: soname.clone(),
                source_path: resolved.source_path.display().to_string(),
                machine,
            });
        }
        let target = inputs.out_dir.join(&lib_subdir).join(soname);
        copy_preserving(&resolved.source_path, &target).map_err(|source| BundleError::Copy {
            what: "拷贝共享库失败",
            source,
        })?;
        bundled.push(soname.clone());
    }

    // ---- fail-closed 复查（脚本 :322-345）----
    let hits = exclusion_scan(&inputs.out_dir)?;
    if !hits.is_empty() {
        return Err(BundleError::ExclusionViolation {
            out_dir: inputs.out_dir.display().to_string(),
            hits,
        });
    }

    Ok(BundleOutcome {
        lib_subdir,
        sonames: bundled,
        host_provided,
        startup_cmd: String::new(),
        startup_out: String::new(),
        packed_count: 0,
        manifest_lines: Vec::new(),
    })
}

/// 目标架构启动检查（脚本 :347-392，fail-closed）。
///
/// 对包内 `bin/claw` 执行 `--version`：优先直接执行，失败回退
/// `qemu-aarch64 -L <sysroot>`。**不设 `LD_LIBRARY_PATH`**（2026-11-18 修复：
/// 私有库只经包内 RUNPATH 解析，与上板一致）。无法证明可运行即失败。
///
/// # Errors
/// 直接执行与 qemu 回退都失败（或 qemu/sysroot 不可得）时返回
/// [`BundleError::StartupCheck`]。
pub fn run_startup_check(inputs: &BundleInputs) -> Result<(String, String), BundleError> {
    let claw_path = inputs.out_dir.join("bin/claw");
    let mut direct_command = Command::new(&claw_path);
    direct_command.arg("--version");
    let (direct_rc, direct_out) = run_capture(&mut direct_command);
    if direct_rc == Some(0) {
        return Ok((
            "直接执行（宿主可原生运行 aarch64）".to_string(),
            first_line(&direct_out),
        ));
    }

    // qemu 回退：qemu 可执行性 → sysroot 可得性 → qemu -L。
    let qemu = match &inputs.qemu {
        Some(path) => {
            if is_executable(path) {
                Some(path.clone())
            } else {
                None
            }
        }
        None => find_in_path("qemu-aarch64"),
    };
    let Some(qemu) = qemu else {
        return Err(startup_error(
            inputs,
            "qemu-aarch64 不在 PATH（--qemu 或 CLAW_DEPLOY_QEMU 可指定）",
            direct_out,
        ));
    };
    let sysroot = resolve::resolve_sysroot(inputs.sysroot.as_deref(), &inputs.cross_gcc);
    let Some(sysroot) = sysroot else {
        return Err(startup_error(
            inputs,
            &format!(
                "sysroot 不可得（--sysroot 或 CLAW_DEPLOY_SYSROOT 可指定，或需可用的 {}）",
                inputs.cross_gcc
            ),
            direct_out,
        ));
    };
    let mut qemu_command = Command::new(&qemu);
    qemu_command
        .arg("-L")
        .arg(&sysroot)
        .arg(&claw_path)
        .arg("--version");
    let (qemu_rc, qemu_out) = run_capture(&mut qemu_command);
    match qemu_rc {
        Some(0) => Ok((
            format!("qemu-aarch64 -L {}", sysroot.display()),
            first_line(&qemu_out),
        )),
        Some(code) => Err(startup_error(
            inputs,
            &format!("qemu 启动退出码 {code}"),
            qemu_out,
        )),
        None => Err(startup_error(inputs, "qemu 启动退出码 126", qemu_out)),
    }
}

/// FILE-COUNT.txt 与 MANIFEST-sha256.txt 的生成与自校验（脚本 :394-420）。
///
/// 启动检查通过之后调用（脚本顺序：启动检查 → 清单）。
///
/// # Errors
/// 条数不一致或自校验失败时 fail-closed 返回 [`BundleError`]。
pub fn write_manifests(inputs: &BundleInputs) -> Result<(u64, Vec<String>), BundleError> {
    let packed_count = manifest::packed_count(&inputs.out_dir)
        .map_err(|source| BundleError::ManifestSelfCheck { source })?;
    fs::write(
        inputs.out_dir.join(FILE_COUNT_NAME),
        format!("{packed_count}\n"),
    )
    .map_err(|source| BundleError::Copy {
        what: "写 FILE-COUNT.txt 失败",
        source,
    })?;

    let rel_paths = manifest::manifest_rel_paths(&inputs.out_dir)
        .map_err(|source| BundleError::ManifestSelfCheck { source })?;
    let mut lines = Vec::with_capacity(rel_paths.len());
    for rel in &rel_paths {
        let hash = manifest::hash_file(
            &inputs
                .out_dir
                .join(rel.replace('/', std::path::MAIN_SEPARATOR_STR)),
        )
        .map_err(|source| BundleError::ManifestSelfCheck { source })?;
        lines.push(
            manifest::PackedFile {
                rel_path: rel.clone(),
                hash,
            }
            .manifest_line(),
        );
    }
    if lines.len() as u64 != packed_count + 1 {
        return Err(BundleError::ManifestCountMismatch {
            manifest_lines: lines.len(),
            packed_count,
        });
    }
    fs::write(inputs.out_dir.join(MANIFEST_NAME), lines.join("\n") + "\n").map_err(|source| {
        BundleError::Copy {
            what: "写 MANIFEST-sha256.txt 失败",
            source,
        }
    })?;

    // 自校验（sha256sum --check --strict 等价）：逐行重算比对 + 条数关系。
    manifest::verify_bundle_manifest(&inputs.out_dir)
        .map_err(|source| BundleError::ManifestSelfCheck { source })?;
    Ok((packed_count, lines))
}

/// 既有部署包静态校验（`deploy-verify` / `claw deploy verify`）。
///
/// 校验：MANIFEST 自校验 + FILE-COUNT 条数关系 + 包内 claw、claw-gateway 与
/// 可选 robotd 的 ELF 身份及各自直接 NEEDED + fail-closed 复查。私库仅接受
/// 各程序自身 RUNPATH/RPATH 的包内 `$ORIGIN` / `${ORIGIN}` 路径；不读取环境、
/// 不模拟系统 loader 或传递依赖。空 RUNPATH 仍覆盖 RPATH。
///
/// # Errors
/// 任一校验不通过时返回 [`BundleError`]。
pub fn verify_bundle(bundle_dir: &Path, _cross_gcc: &str) -> Result<BundleOutcome, BundleError> {
    let report = manifest::verify_bundle_manifest(bundle_dir)
        .map_err(|source| BundleError::ManifestSelfCheck { source })?;
    let package_root = fs::canonicalize(bundle_dir).map_err(|source| BundleError::Io {
        context: "解析部署包目录失败".to_string(),
        source,
    })?;
    let mut lib_subdir = String::new();
    let mut bundled = Vec::new();
    let mut host_provided = Vec::new();
    for name in ["claw", "claw-gateway", "robotd"] {
        let executable_path = bundle_dir.join("bin").join(name);
        if name == "robotd"
            && matches!(
                fs::symlink_metadata(&executable_path),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound
            )
        {
            continue;
        }
        let bytes = fs::read(&executable_path).map_err(|source| BundleError::Io {
            context: format!("读取包内 bin/{name} 失败"),
            source,
        })?;
        let header = elf::parse_header(&bytes).map_err(|source| BundleError::Elf {
            context: format!("包内 bin/{name} ELF 头"),
            source,
        })?;
        if header.machine != Machine::Aarch64 {
            let machine = header.machine.display_name();
            return Err(if name == "robotd" {
                BundleError::RobotdMachineMismatch { machine }
            } else {
                BundleError::MachineMismatch {
                    name: name.to_string(),
                    machine,
                }
            });
        }
        let dynamic = elf::parse_dynamic(&bytes).map_err(|source| BundleError::Elf {
            context: format!("包内 bin/{name} 动态段"),
            source,
        })?;
        let search_path = dynamic.runpath.as_deref().or(dynamic.rpath.as_deref());
        if name == "claw" {
            lib_subdir = derive_lib_subdir(search_path);
        }
        let package_dirs = executable_library_dirs(bundle_dir, search_path);
        for soname in &dynamic.needed {
            let library_path = if soname.contains('/') || soname.contains('\\') {
                None
            } else {
                package_dirs
                    .iter()
                    .map(|dir| dir.join(soname))
                    .filter_map(|candidate| candidate.canonicalize().ok())
                    .find(|resolved| resolved.starts_with(&package_root) && resolved.is_file())
            };
            // 历史包可携带 glibc；只核验该程序自身路径实际可达的包内文件。
            if let Some(library_path) = library_path {
                let machine = read_machine_display(&library_path);
                if machine != "AArch64" {
                    return Err(BundleError::PackagedNeededMachineMismatch {
                        executable: name.to_string(),
                        soname: soname.clone(),
                        source_path: library_path.display().to_string(),
                        machine,
                    });
                }
                bundled.push(soname.clone());
            } else if is_host_provided(soname) {
                host_provided.push(soname.clone());
            } else {
                return Err(BundleError::PackagedNeededUnreachable {
                    executable: name.to_string(),
                    soname: soname.clone(),
                });
            }
        }
    }
    bundled.sort();
    bundled.dedup();
    host_provided.sort();
    host_provided.dedup();
    let hits = exclusion_scan(bundle_dir)?;
    if !hits.is_empty() {
        return Err(BundleError::ExclusionViolation {
            out_dir: bundle_dir.display().to_string(),
            hits,
        });
    }
    Ok(BundleOutcome {
        lib_subdir,
        sonames: bundled,
        host_provided,
        startup_cmd: String::new(),
        startup_out: String::new(),
        packed_count: report.packed_count,
        manifest_lines: Vec::new(),
    })
}

fn executable_library_dirs(bundle_dir: &Path, search_path: Option<&str>) -> Vec<PathBuf> {
    search_path
        .into_iter()
        .flat_map(|value| value.split(':'))
        .filter_map(|token| {
            let suffix = token
                .strip_prefix("$ORIGIN")
                .or_else(|| token.strip_prefix("${ORIGIN}"))?;
            if (!suffix.is_empty() && !suffix.starts_with('/'))
                || suffix.contains('$')
                || suffix.contains('\\')
            {
                return None;
            }
            let mut dir = bundle_dir.join("bin");
            for part in suffix.split('/').filter(|part| !part.is_empty()) {
                // Windows 会在查找前折叠 missing/..。先解析实际目录，
                // 使缺失目录、普通文件和符号链接的父级与目标平台一致。
                #[cfg(windows)]
                if part == ".." {
                    dir = dir.canonicalize().ok()?;
                    if !dir.is_dir() {
                        return None;
                    }
                    dir.pop();
                    continue;
                }
                dir.push(part);
            }
            Some(dir)
        })
        .collect()
}

/// 汇总输出行（脚本 :422-429 逐字节兼容；下游依赖这些行格式）。
#[must_use]
pub fn format_summary(outcome: &BundleOutcome, out_dir: &Path) -> Vec<String> {
    let mut lines = vec![format!(
        "deploy-bundle: PASS 部署包组装完成: {}",
        out_dir.display()
    )];
    if !outcome.startup_cmd.is_empty() {
        lines.push(format!(
            "deploy-bundle: startup-check PASS ({}): {}",
            outcome.startup_cmd, outcome.startup_out
        ));
    }
    let sonames_display: String = outcome
        .sonames
        .iter()
        .map(|soname| format!(" {soname}"))
        .collect();
    lines.push(format!(
        "deploy-bundle: shared-libs ({}, per RUNPATH {}):{}",
        outcome.lib_subdir, outcome.lib_subdir, sonames_display
    ));
    if !outcome.host_provided.is_empty() {
        let host_display: String = outcome
            .host_provided
            .iter()
            .map(|soname| format!(" {soname}"))
            .collect();
        lines.push(format!(
            "deploy-bundle: host-provided (glibc family, target ABI >= 2.30):{host_display}"
        ));
    }
    lines.push(format!(
        "deploy-bundle: file-count={}",
        outcome.packed_count
    ));
    for line in &outcome.manifest_lines {
        lines.push(format!("deploy-bundle: manifest {line}"));
    }
    lines
}

/// 便捷装配：运行 PATH 探测的 qemu 缺省值（脚本 :192-194）。
#[must_use]
pub fn default_qemu(explicit: Option<&PathBuf>) -> Option<PathBuf> {
    match explicit {
        Some(path) => Some(path.clone()),
        None => find_in_path("qemu-aarch64"),
    }
}

// ---- 内部辅助 ----------------------------------------------------------------

fn startup_error(inputs: &BundleInputs, reason: &str, startup_out: String) -> BundleError {
    // 对拍脚本 :386-388：启动输出首行进入错误原因，帮助定位 spawn 失败原因。
    let reason = match first_line(&startup_out) {
        line if !line.is_empty() => format!("{reason}；启动输出首行: {line}"),
        _ => reason.to_string(),
    };
    BundleError::StartupCheck {
        reason,
        startup_out: Some(startup_out).filter(|text| !text.is_empty()),
        out_dir: inputs.out_dir.display().to_string(),
    }
}

/// 运行命令并捕获合并输出（脚本 `2>&1` 单管道口径）；返回（退出码，合并输出文本）。
///
/// 复刻 deploy-bundle.sh:360 的 `2>&1` 交织序：stdout 与 stderr 重定向到同一
/// 临时文件（`File::try_clone` 出的描述符与原描述符共享文件偏移，两路写入按
/// 进程写入顺序追加），读回文件即真实写入序合并流——`Command::output()` 的
/// stdout/stderr 分缓冲再拼接会丢失交织序（对拍 R1：真实 claw 的 stderr 横幅
/// 先于 stdout 版本串写入，旧脚本 `head -n 1` 取到横幅，分缓冲取到版本串）。
/// 无法创建临时文件时回退分缓冲捕获（仍可用，仅交织序弱化）；
/// 无法 spawn（如 exec format error）时退出码为 `None`，输出附 IO 错误文本。
fn run_capture(command: &mut Command) -> (Option<i32>, String) {
    let Some((file, capture_path)) = merged_capture_file() else {
        return fallback_output(command);
    };
    let stdout_dup = file.try_clone();
    let stderr_dup = file.try_clone();
    let (Ok(stdout_dup), Ok(stderr_dup)) = (stdout_dup, stderr_dup) else {
        let _ = fs::remove_file(&capture_path);
        return fallback_output(command);
    };
    command
        .stdout(Stdio::from(stdout_dup))
        .stderr(Stdio::from(stderr_dup));
    let status = command.status();
    let merged = fs::read(&capture_path).unwrap_or_default();
    let _ = fs::remove_file(&capture_path);
    match status {
        Ok(status) => (
            Some(status.code().unwrap_or(-1)),
            String::from_utf8_lossy(&merged).to_string(),
        ),
        Err(error) => (None, error.to_string()),
    }
}

/// 创建合并流捕获用的临时文件（std-only；进程内原子计数器防并发碰撞）。
fn merged_capture_file() -> Option<(fs::File, PathBuf)> {
    static CAPTURE_SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let sequence = CAPTURE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!(
        "claw-deploy-core-capture-{}-{sequence}",
        std::process::id()
    ));
    fs::File::create(&path).ok().map(|file| (file, path))
}

/// 分缓冲回退路径（临时文件不可用时；交织序弱化但能力不缺）。
fn fallback_output(command: &mut Command) -> (Option<i32>, String) {
    match command.output() {
        Ok(output) => {
            let mut merged = String::from_utf8_lossy(&output.stdout).to_string();
            if !output.stderr.is_empty() {
                merged.push_str(&String::from_utf8_lossy(&output.stderr));
            }
            (Some(output.status.code().unwrap_or(-1)), merged)
        }
        Err(error) => (None, error.to_string()),
    }
}

fn first_line(text: &str) -> String {
    text.lines().next().unwrap_or("").to_string()
}

fn has_any_entry(dir: &Path) -> Result<bool, BundleError> {
    let mut entries = fs::read_dir(dir).map_err(|source| BundleError::Io {
        context: "读取输出目录失败".to_string(),
        source,
    })?;
    Ok(entries.next().is_some())
}

fn create_dir_all_out(path: &Path) -> Result<(), BundleError> {
    fs::create_dir_all(path).map_err(|source| BundleError::Copy {
        what: "包内目录创建失败",
        source,
    })
}

/// `cp -pL` 等价拷贝：解引用符号链接、保留权限位（`std::fs::copy` 在 Unix 上
/// 复制权限位；对符号链接源拷贝目标内容）。
fn copy_preserving(from: &Path, to: &Path) -> std::io::Result<()> {
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::copy(from, to)?;
    Ok(())
}

/// 包内 fail-closed 复查扫描（脚本 :322-345；`find -type f` 同口径枚举）。
fn exclusion_scan(bundle_dir: &Path) -> Result<Vec<ExclusionHit>, BundleError> {
    let rel_paths = manifest::list_sorted(bundle_dir)
        .map_err(|source| BundleError::ManifestSelfCheck { source })?;
    let mut hits = Vec::new();
    for rel in rel_paths {
        hits.extend(exclusion_hits(&rel));
    }
    Ok(hits)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::elf::build_elf64;

    const FAKE_GCC: &str = "definitely-not-a-real-cross-gcc-ts1";

    /// 构造夹具：bin/claw(+gateway) 为给定 aarch64 ELF 字节、私有库在
    /// lib/claw/、repo 根含配置模板与协议文档。返回 (root, inputs)。
    fn make_fixture(
        root: &Path,
        claw_elf: Vec<u8>,
        extra_lib: Option<(&str, Vec<u8>)>,
    ) -> BundleInputs {
        let bin = root.join("bin");
        let lib_claw = root.join("lib").join("claw");
        fs::create_dir_all(&bin).expect("create bin");
        fs::create_dir_all(&lib_claw).expect("create lib/claw");
        fs::write(bin.join("claw"), &claw_elf).expect("write claw");
        fs::write(bin.join("claw-gateway"), &claw_elf).expect("write claw-gateway");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for name in ["claw", "claw-gateway"] {
                fs::set_permissions(bin.join(name), fs::Permissions::from_mode(0o755))
                    .expect("make fixture executable");
            }
        }
        fs::write(
            lib_claw.join("libsqlite3.so.0"),
            build_elf64(0xB7, &[], &[], None),
        )
        .expect("write private lib");
        if let Some((name, bytes)) = extra_lib {
            fs::write(lib_claw.join(name), bytes).expect("write extra lib");
        }
        let repo = root.join("repo");
        fs::create_dir_all(repo.join("docs").join("deploy")).expect("create docs");
        fs::write(repo.join("config.example.toml"), b"# config template").expect("write template");
        fs::write(
            repo.join("docs").join("deploy").join("monitor-contract.md"),
            b"# contract",
        )
        .expect("write doc");
        BundleInputs {
            bin_dir: bin,
            robotd: None,
            lib_src_dirs: vec![root.to_path_buf()],
            repo_root: repo,
            out_dir: root.join("out"),
            cross_gcc: FAKE_GCC.to_string(),
            qemu: None,
            sysroot: None,
        }
    }

    fn aarch64_claw_with_runpath() -> Vec<u8> {
        build_elf64(
            0xB7,
            &["libsqlite3.so.0"],
            &[Some("$ORIGIN/../lib/claw")],
            None,
        )
    }

    #[test]
    fn assemble_follows_runpath_subdir_and_passes_failclosed_scan() {
        let root = std::env::temp_dir().join("claw-deploy-core-bundle-runpath");
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("create root");
        let inputs = make_fixture(&root, aarch64_claw_with_runpath(), None);
        let outcome = assemble(&inputs).expect("assemble succeeds");
        // 对拍 test-deploy-bundle.sh 断言 2/3/4：私有库落 lib/claw/、不摊平 lib/。
        assert_eq!(outcome.lib_subdir, "lib/claw");
        assert!(
            inputs
                .out_dir
                .join("lib")
                .join("claw")
                .join("libsqlite3.so.0")
                .is_file()
        );
        assert!(!inputs.out_dir.join("lib").join("libsqlite3.so.0").exists());
        assert_eq!(outcome.sonames, vec!["libsqlite3.so.0"]);
        // 白名单收录与结构。
        assert!(inputs.out_dir.join("bin").join("claw").is_file());
        assert!(inputs.out_dir.join("bin").join("claw-gateway").is_file());
        assert!(
            inputs
                .out_dir
                .join("config")
                .join("config.example.toml")
                .is_file()
        );
        assert!(
            inputs
                .out_dir
                .join("docs")
                .join("monitor-contract.md")
                .is_file()
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn assemble_without_runpath_falls_back_to_lib() {
        let root = std::env::temp_dir().join("claw-deploy-core-bundle-norunpath");
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("create root");
        // 无 RUNPATH 的旧式产物 + NEEDED=libfoo.so.1（私有库在 bin/lib 运行布局二层）。
        let mut inputs = make_fixture(&root, build_elf64(0xB7, &["libfoo.so.1"], &[], None), None);
        inputs.lib_src_dirs.clear();
        fs::create_dir_all(root.join("bin").join("lib")).expect("create bin/lib");
        fs::write(
            root.join("bin").join("lib").join("libfoo.so.1"),
            build_elf64(0xB7, &[], &[], None),
        )
        .expect("write libfoo");
        let outcome = assemble(&inputs).expect("assemble succeeds");
        // 对拍 test-deploy-bundle.sh 断言 6：无 RUNPATH 产物回落到 lib/。
        assert_eq!(outcome.lib_subdir, "lib");
        assert!(inputs.out_dir.join("lib").join("libfoo.so.1").is_file());
        assert_eq!(outcome.sonames, vec!["libfoo.so.1"]);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn assemble_excludes_host_glibc_family() {
        let root = std::env::temp_dir().join("claw-deploy-core-bundle-glibc");
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("create root");
        let inputs = make_fixture(
            &root,
            build_elf64(
                0xB7,
                &["libc.so.6", "libsqlite3.so.0"],
                &[Some("$ORIGIN/../lib/claw")],
                None,
            ),
            None,
        );
        let outcome = assemble(&inputs).expect("assemble succeeds");
        assert_eq!(outcome.sonames, vec!["libsqlite3.so.0"]);
        assert_eq!(outcome.host_provided, vec!["libc.so.6"]);
        assert!(
            !inputs
                .out_dir
                .join("lib")
                .join("claw")
                .join("libc.so.6")
                .exists(),
            "glibc 家族不得进入部署包"
        );
        assert!(
            inputs
                .out_dir
                .join("lib")
                .join("claw")
                .join("libsqlite3.so.0")
                .is_file()
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn assemble_rejects_x86_64_claw_identity() {
        let root = std::env::temp_dir().join("claw-deploy-core-bundle-x86");
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("create root");
        let inputs = make_fixture(&root, build_elf64(0x3E, &[], &[], None), None);
        let error = assemble(&inputs).expect_err("x86_64 must be rejected");
        assert!(
            matches!(error, BundleError::MachineMismatch { .. }),
            "got: {error}"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn assemble_rejects_missing_gateway() {
        let root = std::env::temp_dir().join("claw-deploy-core-bundle-nogw");
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("create root");
        let inputs = make_fixture(&root, aarch64_claw_with_runpath(), None);
        fs::remove_file(root.join("bin").join("claw-gateway")).expect("remove gateway");
        let error = assemble(&inputs).expect_err("missing gateway must fail");
        assert!(
            matches!(error, BundleError::ExecutableMissing { .. }),
            "got: {error}"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn assemble_rejects_unresolvable_needed() {
        let root = std::env::temp_dir().join("claw-deploy-core-bundle-missinglib");
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("create root");
        let mut inputs = make_fixture(
            &root,
            build_elf64(
                0xB7,
                &["libmissing.so.9"],
                &[Some("$ORIGIN/../lib/claw")],
                None,
            ),
            None,
        );
        inputs.lib_src_dirs.clear();
        let error = assemble(&inputs).expect_err("unresolvable NEEDED must fail");
        assert!(
            matches!(error, BundleError::NeededUnresolved { .. }),
            "got: {error}"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn assemble_rejects_wrong_machine_needed_lib() {
        let root = std::env::temp_dir().join("claw-deploy-core-bundle-wrongmachine");
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("create root");
        // NEEDED 命中的"库"是 x86_64 ELF → 架构不符 fail-closed。
        let inputs = make_fixture(
            &root,
            build_elf64(
                0xB7,
                &["libsqlite3.so.0"],
                &[Some("$ORIGIN/../lib/claw")],
                None,
            ),
            Some(("libsqlite3.so.0", build_elf64(0x3E, &[], &[], None))),
        );
        let error = assemble(&inputs).expect_err("wrong machine lib must fail");
        assert!(
            matches!(error, BundleError::NeededMachineMismatch { .. }),
            "got: {error}"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn assemble_rejects_nonempty_out_dir_law8() {
        let root = std::env::temp_dir().join("claw-deploy-core-bundle-law8");
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("create root");
        let inputs = make_fixture(&root, aarch64_claw_with_runpath(), None);
        fs::create_dir_all(inputs.out_dir.clone()).expect("create out");
        fs::write(inputs.out_dir.join("prior-evidence.txt"), b"keep").expect("write marker");
        let error = assemble(&inputs).expect_err("non-empty out dir must fail");
        assert!(
            matches!(error, BundleError::OutDirNotEmpty { .. }),
            "got: {error}"
        );
        // 既有证据不被触碰。
        assert!(inputs.out_dir.join("prior-evidence.txt").is_file());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn failclosed_scan_catches_secret_named_soname() {
        let root = std::env::temp_dir().join("claw-deploy-core-bundle-secret");
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("create root");
        // NEEDED soname 恰为 secret.key：收集进包后 fail-closed 复查必须拦截。
        let inputs = make_fixture(
            &root,
            build_elf64(0xB7, &["secret.key"], &[Some("$ORIGIN/../lib/claw")], None),
            Some(("secret.key", build_elf64(0xB7, &[], &[], None))),
        );
        let error = assemble(&inputs).expect_err("secret.key in bundle must fail");
        let BundleError::ExclusionViolation { hits, .. } = error else {
            panic!("expected exclusion violation, got: {error}");
        };
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].category, "密钥");
        assert_eq!(hits[0].rel_path, "lib/claw/secret.key");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn exclusion_hits_matches_script_patterns() {
        assert!(
            exclusion_hits("lib/.git/config")
                .iter()
                .any(|hit| hit.category == ".git")
        );
        assert!(
            exclusion_hits("lib/.git")
                .iter()
                .any(|hit| hit.category == ".git")
        );
        assert!(
            !exclusion_hits("bin/gitconfig")
                .iter()
                .any(|hit| hit.category == ".git")
        );
        assert!(
            exclusion_hits("server.key")
                .iter()
                .any(|hit| hit.category == "密钥")
        );
        assert!(
            exclusion_hits("bin/id_rsa")
                .iter()
                .any(|hit| hit.category == "密钥")
        );
        assert!(
            exclusion_hits("logs/memory.db")
                .iter()
                .any(|hit| hit.category == "数据库/用户数据")
        );
        assert!(
            exclusion_hits("x.db-wal")
                .iter()
                .any(|hit| hit.category == "数据库/用户数据")
        );
        assert!(
            !exclusion_hits("x.db WAL 说明.txt")
                .iter()
                .any(|hit| hit.category == "数据库/用户数据")
        );
        assert!(
            exclusion_hits("claw.bak")
                .iter()
                .any(|hit| hit.category == "用户配置/日志/临时")
        );
        assert!(
            exclusion_hits("logs")
                .iter()
                .any(|hit| hit.category == "用户配置/日志/临时")
        );
        assert!(
            !exclusion_hits("catalogs")
                .iter()
                .any(|hit| hit.category == "用户配置/日志/临时")
        );
    }

    #[test]
    fn startup_check_fails_without_qemu_and_keeps_bundle() {
        let root = std::env::temp_dir().join("claw-deploy-core-bundle-startupfail");
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("create root");
        let mut inputs = make_fixture(&root, aarch64_claw_with_runpath(), None);
        inputs.qemu = Some(root.join("missing-qemu"));
        assemble(&inputs).expect("assemble succeeds");
        let error = run_startup_check(&inputs).expect_err("startup must fail without qemu");
        let BundleError::StartupCheck { reason, .. } = error else {
            panic!("expected startup check error, got: {error}");
        };
        // 显式缺失路径使测试不依赖宿主是否安装 qemu。
        assert!(reason.contains("qemu"), "reason: {reason}");
        // 包目录保留待人工检查（脚本语义）。
        assert!(inputs.out_dir.join("bin").join("claw").is_file());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn startup_check_with_stub_qemu_and_manifest_summary_is_byte_compatible() {
        let root = std::env::temp_dir().join("claw-deploy-core-bundle-summary");
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("create root");
        let inputs = make_fixture(&root, aarch64_claw_with_runpath(), None);
        let assemble_outcome = assemble(&inputs).expect("assemble succeeds");

        // 假 qemu：rustc 编译一个 exit-0 stub（宿主可执行），sysroot 指向真实
        // 目录——启动检查走 qemu 分支并成功。
        let stub = compile_stub(&root);
        let sysroot = root.join("sysroot");
        fs::create_dir_all(&sysroot).expect("create sysroot");
        let mut qemu_inputs = inputs.clone();
        qemu_inputs.qemu = Some(stub.clone());
        qemu_inputs.sysroot = Some(sysroot.to_string_lossy().to_string());
        let (startup_cmd, startup_out) = run_startup_check(&qemu_inputs).expect("startup passes");
        assert_eq!(
            startup_cmd,
            format!("qemu-aarch64 -L {}", sysroot.display())
        );
        assert_eq!(startup_out, "");

        let (packed_count, manifest_lines) = write_manifests(&qemu_inputs).expect("manifests");
        assert_eq!(packed_count, 5); // claw、claw-gateway、config、docs、lib/claw/libsqlite3.so.0
        assert_eq!(manifest_lines.len(), 6); // + FILE-COUNT.txt
        assert!(
            manifest_lines
                .iter()
                .any(|line| line.ends_with("  lib/claw/libsqlite3.so.0")),
            "manifest must record lib/claw/libsqlite3.so.0"
        );

        let mut outcome = assemble_outcome; // 复用首次 assemble 的布局与 sonames 字段
        outcome.startup_cmd = startup_cmd;
        outcome.startup_out = startup_out;
        outcome.packed_count = packed_count;
        outcome.manifest_lines = manifest_lines.clone();
        let lines = format_summary(&outcome, &inputs.out_dir);
        // 汇总段与 deploy-bundle.sh:423-429 逐字节兼容。
        assert_eq!(
            lines[0],
            format!(
                "deploy-bundle: PASS 部署包组装完成: {}",
                inputs.out_dir.display()
            )
        );
        assert_eq!(
            lines[1],
            format!(
                "deploy-bundle: startup-check PASS (qemu-aarch64 -L {}): ",
                sysroot.display()
            )
        );
        assert_eq!(
            lines[2],
            "deploy-bundle: shared-libs (lib/claw, per RUNPATH lib/claw): libsqlite3.so.0"
        );
        assert_eq!(lines[3], "deploy-bundle: file-count=5");
        assert!(
            lines[4].starts_with("deploy-bundle: manifest ")
                && lines[4].contains("  FILE-COUNT.txt"),
            "LC_ALL=C 定序大写先于小写，首条 manifest 行是 FILE-COUNT.txt: {}",
            lines[4]
        );
        assert!(lines.iter().any(
            |line| line.starts_with("deploy-bundle: manifest ") && line.ends_with("  bin/claw")
        ));
        assert_eq!(lines.len(), 4 + manifest_lines.len());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn verify_bundle_passes_on_assembled_package() {
        let root = std::env::temp_dir().join("claw-deploy-core-bundle-verify");
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("create root");
        let inputs = make_fixture(&root, aarch64_claw_with_runpath(), None);
        assemble(&inputs).expect("assemble succeeds");
        let stub = compile_stub(&root);
        let sysroot = root.join("sysroot");
        fs::create_dir_all(&sysroot).expect("create sysroot");
        let mut qemu_inputs = inputs.clone();
        qemu_inputs.qemu = Some(stub);
        qemu_inputs.sysroot = Some(sysroot.to_string_lossy().to_string());
        run_startup_check(&qemu_inputs).expect("startup passes");
        write_manifests(&qemu_inputs).expect("manifests");

        let report = verify_bundle(&inputs.out_dir, FAKE_GCC).expect("verify passes");
        assert_eq!(report.lib_subdir, "lib/claw");
        assert_eq!(report.sonames, vec!["libsqlite3.so.0"]);
        assert!(report.host_provided.is_empty());
        assert_eq!(report.packed_count, 5);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn verify_bundle_rejects_gateway_without_private_library_search_path() {
        let root = std::env::temp_dir().join("claw-deploy-core-bundle-verify-gateway-runpath");
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("create root");
        let inputs = make_fixture(
            &root,
            build_elf64(
                0xB7,
                &["libgcc_s.so.1"],
                &[Some("$ORIGIN/../lib/claw")],
                None,
            ),
            Some(("libgcc_s.so.1", build_elf64(0xB7, &[], &[], None))),
        );
        assemble(&inputs).expect("assemble valid package");
        write_manifests(&inputs).expect("valid package manifests");
        let report = verify_bundle(&inputs.out_dir, FAKE_GCC).expect("valid gateway passes");
        assert_eq!(report.sonames, vec!["libgcc_s.so.1"]);

        fs::write(
            inputs.out_dir.join("bin/claw-gateway"),
            build_elf64(0xB7, &["libgcc_s.so.1"], &[], None),
        )
        .expect("remove gateway private-library search path");
        write_manifests(&inputs).expect("replacement has a valid manifest");
        let error = verify_bundle(&inputs.out_dir, FAKE_GCC)
            .expect_err("gateway needs its own private-library search path");
        let message = error.to_string();
        assert!(message.contains("claw-gateway"), "got: {message}");
        assert!(message.contains("libgcc_s.so.1"), "got: {message}");
        fs::remove_dir_all(&root).expect("remove fixture");
    }

    #[test]
    fn verify_bundle_checks_each_executable_identity() {
        let root = std::env::temp_dir().join("claw-deploy-core-bundle-verify-identities");
        let _ = fs::remove_dir_all(&root);
        let valid = aarch64_claw_with_runpath();
        let inputs = make_fixture(&root, valid.clone(), None);
        assemble(&inputs).expect("assemble valid package");
        fs::write(inputs.out_dir.join("bin/robotd"), &valid).expect("add valid robotd");
        write_manifests(&inputs).expect("valid package manifests");
        verify_bundle(&inputs.out_dir, FAKE_GCC).expect("all three identities pass");

        for name in ["claw", "claw-gateway", "robotd"] {
            for bytes in [
                build_elf64(0x3E, &[], &[], None),
                b"not an ELF executable".to_vec(),
            ] {
                fs::write(inputs.out_dir.join("bin").join(name), bytes)
                    .expect("replace executable identity");
                write_manifests(&inputs).expect("replacement has a valid manifest");
                let error = verify_bundle(&inputs.out_dir, FAKE_GCC)
                    .expect_err("each executable must be AArch64 ELF");
                assert!(error.to_string().contains(name), "got: {error}");
            }
            fs::write(inputs.out_dir.join("bin").join(name), &valid).expect("restore executable");
        }
        fs::remove_dir_all(&root).expect("remove fixture");
    }

    #[test]
    fn verify_bundle_uses_each_executables_own_private_library_paths() {
        let root = std::env::temp_dir().join("claw-deploy-core-bundle-verify-private-paths");
        let _ = fs::remove_dir_all(&root);
        let inputs = make_fixture(&root, aarch64_claw_with_runpath(), None);
        assemble(&inputs).expect("assemble valid package");
        let executables = [
            ("claw", "libsqlite3.so.0"),
            ("claw-gateway", "libgateway.so.1"),
            ("robotd", "librobot.so.1"),
        ];
        for (name, soname) in executables {
            fs::write(
                inputs.out_dir.join("bin").join(name),
                build_elf64(0xB7, &[soname], &[Some("$ORIGIN/../lib/claw")], None),
            )
            .expect("write executable with its own dependency");
            fs::write(
                inputs.out_dir.join("lib/claw").join(soname),
                build_elf64(0xB7, &[], &[], None),
            )
            .expect("write direct private library");
        }
        write_manifests(&inputs).expect("valid package manifests");
        let report =
            verify_bundle(&inputs.out_dir, FAKE_GCC).expect("all direct dependencies pass");
        assert_eq!(
            report.sonames,
            vec!["libgateway.so.1", "librobot.so.1", "libsqlite3.so.0"]
        );

        for (name, soname) in executables {
            for (case, runpath, rpath, passes) in [
                ("runpath", Some("$ORIGIN/../lib/claw"), None, true),
                ("rpath", None, Some("$ORIGIN/../lib/claw"), true),
                ("braces", Some("${ORIGIN}/../lib/claw"), None, true),
                (
                    "later-origin",
                    Some("/usr/lib:$ORIGIN/../missing:$ORIGIN/../lib/claw"),
                    None,
                    true,
                ),
                ("missing-path", None, None, false),
                ("wrong-path", Some("$ORIGIN/../lib"), None, false),
                (
                    "empty-runpath-overrides-rpath",
                    Some(""),
                    Some("$ORIGIN/../lib/claw"),
                    false,
                ),
                (
                    "runpath-overrides-rpath",
                    Some("$ORIGIN/../missing"),
                    Some("$ORIGIN/../lib/claw"),
                    false,
                ),
                ("relative-path", Some("../lib/claw"), None, false),
                (
                    "outside-package",
                    Some("$ORIGIN/../../lib/claw"),
                    None,
                    false,
                ),
                (
                    "missing-parent-component",
                    Some("$ORIGIN/../missing/../lib/claw"),
                    None,
                    false,
                ),
                (
                    "valid-parent",
                    Some("$ORIGIN/../lib/../lib/claw"),
                    None,
                    true,
                ),
                (
                    "file-parent",
                    Some("$ORIGIN/claw/../../lib/claw"),
                    None,
                    false,
                ),
                (
                    "fallback-after-missing-parent",
                    Some("$ORIGIN/../missing/../lib/claw:$ORIGIN/../lib/claw"),
                    None,
                    true,
                ),
                ("unknown-variable", Some("$ORIGIN/../$LIB"), None, false),
            ] {
                fs::write(
                    inputs.out_dir.join("bin").join(name),
                    build_elf64(0xB7, &[soname], &[runpath], rpath),
                )
                .expect("replace executable search path");
                write_manifests(&inputs).expect("replacement has a valid manifest");
                let result = verify_bundle(&inputs.out_dir, FAKE_GCC);
                if passes {
                    result.unwrap_or_else(|error| panic!("{name} {case}: {error}"));
                } else {
                    let error = result.expect_err("unreachable private dependency must fail");
                    assert!(
                        matches!(
                            error,
                            BundleError::PackagedNeededUnreachable {
                                ref executable,
                                soname: ref missing,
                            } if executable == name && missing == soname
                        ),
                        "{name} {case}: {error}"
                    );
                }
            }
            fs::write(
                inputs.out_dir.join("bin").join(name),
                build_elf64(0xB7, &[soname], &[Some("$ORIGIN/../lib/claw")], None),
            )
            .expect("restore valid executable");
            let library_path = inputs.out_dir.join("lib/claw").join(soname);
            fs::remove_file(&library_path).expect("remove direct dependency");
            write_manifests(&inputs).expect("missing-library package has valid manifest");
            let error = verify_bundle(&inputs.out_dir, FAKE_GCC)
                .expect_err("each direct dependency must be present");
            assert!(error.to_string().contains(name), "got: {error}");
            assert!(error.to_string().contains(soname), "got: {error}");
            fs::write(&library_path, build_elf64(0xB7, &[], &[], None))
                .expect("restore direct dependency");
        }
        fs::remove_dir_all(&root).expect("remove fixture");
    }

    #[test]
    fn verify_bundle_accepts_host_libraries_without_search_paths() {
        let root = std::env::temp_dir().join("claw-deploy-core-bundle-verify-host-libraries");
        let _ = fs::remove_dir_all(&root);
        let executable = build_elf64(0xB7, &["libc.so.6"], &[], None);
        let inputs = make_fixture(&root, executable.clone(), None);
        assemble(&inputs).expect("assemble host-library-only package");
        fs::write(inputs.out_dir.join("bin/robotd"), executable).expect("add robotd");
        write_manifests(&inputs).expect("valid package manifests");
        let report = verify_bundle(&inputs.out_dir, FAKE_GCC).expect("host provides glibc");
        assert!(report.sonames.is_empty());
        assert_eq!(report.host_provided, vec!["libc.so.6"]);
        fs::remove_dir_all(&root).expect("remove fixture");
    }

    #[test]
    fn verify_bundle_rejects_needed_paths_outside_the_soname_contract() {
        let root = std::env::temp_dir().join("claw-deploy-core-bundle-verify-needed-path");
        let _ = fs::remove_dir_all(&root);
        let inputs = make_fixture(&root, aarch64_claw_with_runpath(), None);
        assemble(&inputs).expect("assemble valid package");
        fs::write(
            inputs.out_dir.join("bin/claw-gateway"),
            build_elf64(
                0xB7,
                &["../lib/claw/libsqlite3.so.0"],
                &[Some("$ORIGIN")],
                None,
            ),
        )
        .expect("replace gateway dependency with a path");
        write_manifests(&inputs).expect("replacement has a valid manifest");
        let error = verify_bundle(&inputs.out_dir, FAKE_GCC)
            .expect_err("NEEDED paths are not private sonames");
        assert!(error.to_string().contains("claw-gateway"), "got: {error}");
        assert!(
            error.to_string().contains("../lib/claw/libsqlite3.so.0"),
            "got: {error}"
        );
        fs::remove_dir_all(&root).expect("remove fixture");
    }

    #[test]
    fn verify_bundle_rejects_invalid_private_library_identity() {
        let mut accepted = Vec::new();
        for (case, bytes, expected_machine) in [
            (
                "x86-64",
                build_elf64(0x3E, &[], &[], None),
                "Advanced Micro Devices X86-64",
            ),
            ("non-elf", b"not an ELF library".to_vec(), ""),
        ] {
            let root =
                std::env::temp_dir().join(format!("claw-deploy-core-bundle-verify-library-{case}"));
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(&root).expect("create root");
            let inputs = make_fixture(&root, aarch64_claw_with_runpath(), None);
            assemble(&inputs).expect("assemble valid package");
            write_manifests(&inputs).expect("valid package manifests");
            verify_bundle(&inputs.out_dir, FAKE_GCC).expect("valid private library passes");

            let library_path = inputs.out_dir.join("lib/claw/libsqlite3.so.0");
            fs::write(&library_path, bytes).expect("replace private library");
            write_manifests(&inputs).expect("replacement has a valid manifest");
            match verify_bundle(&inputs.out_dir, FAKE_GCC) {
                Err(BundleError::PackagedNeededMachineMismatch {
                    executable,
                    soname,
                    source_path,
                    machine,
                }) => {
                    assert_eq!(executable, "claw", "case: {case}");
                    assert_eq!(soname, "libsqlite3.so.0", "case: {case}");
                    let expected_path = library_path.canonicalize().expect("canonical library");
                    assert_eq!(source_path, expected_path.display().to_string());
                    assert_eq!(machine, expected_machine, "case: {case}");
                }
                Ok(_) => accepted.push(case),
                Err(error) => {
                    panic!("case {case}: expected private-library identity error, got {error}")
                }
            }
            fs::remove_dir_all(&root).expect("remove fixture");
        }
        assert!(
            accepted.is_empty(),
            "invalid private libraries accepted: {accepted:?}"
        );
    }

    #[test]
    fn verify_bundle_rejects_tampered_package() {
        let root = std::env::temp_dir().join("claw-deploy-core-bundle-verify-tamper");
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("create root");
        let inputs = make_fixture(&root, aarch64_claw_with_runpath(), None);
        assemble(&inputs).expect("assemble succeeds");
        let stub = compile_stub(&root);
        let sysroot = root.join("sysroot");
        fs::create_dir_all(&sysroot).expect("create sysroot");
        let mut qemu_inputs = inputs.clone();
        qemu_inputs.qemu = Some(stub);
        qemu_inputs.sysroot = Some(sysroot.to_string_lossy().to_string());
        run_startup_check(&qemu_inputs).expect("startup passes");
        write_manifests(&qemu_inputs).expect("manifests");
        // 篡改包内文件后校验必须失败。
        fs::write(
            inputs.out_dir.join("config").join("config.example.toml"),
            b"tampered",
        )
        .expect("tamper");
        let error = verify_bundle(&inputs.out_dir, FAKE_GCC).expect_err("tamper must fail");
        assert!(
            matches!(error, BundleError::ManifestSelfCheck { .. }),
            "got: {error}"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn run_capture_preserves_write_order_across_streams() {
        // 对拍 R1 防回归：脚本 `2>&1` 单管道的合并序 = 进程写入序（真实 claw
        // 的 stderr 横幅先于 stdout 版本串写入，head -n 1 取横幅）。双用例证明
        // 顺序由写入序决定（stderr 先写则首行来自 stderr，stdout 先写则首行
        // 来自 stdout），而非固定流类别——Command::output() 分缓冲拼接只保留
        // 流类别不保留写入序，正是 R1 不一致的根因。
        let stderr_first_command = if cfg!(windows) {
            let mut command = Command::new("cmd");
            command.args(["/c", "echo s-err-line 1>&2 & echo s-out-line"]);
            command
        } else {
            let mut command = Command::new("/bin/sh");
            command.args(["-c", "echo s-err-line 1>&2; echo s-out-line"]);
            command
        };
        let stderr_first = run_capture(&mut { stderr_first_command });
        assert_eq!(
            first_line(&stderr_first.1).trim_end(),
            "s-err-line",
            "stderr 先写时合并首行应取 stderr 行（got: {:?}）",
            stderr_first.1
        );
        let stdout_first_command = if cfg!(windows) {
            let mut command = Command::new("cmd");
            command.args(["/c", "echo s-out-line & echo s-err-line 1>&2"]);
            command
        } else {
            let mut command = Command::new("/bin/sh");
            command.args(["-c", "echo s-out-line; echo s-err-line 1>&2"]);
            command
        };
        let stdout_first = run_capture(&mut { stdout_first_command });
        assert_eq!(
            first_line(&stdout_first.1).trim_end(),
            "s-out-line",
            "stdout 先写时合并首行应取 stdout 行（got: {:?}）",
            stdout_first.1
        );
    }

    #[test]
    fn startup_check_summary_takes_stderr_banner_first_line() {
        // 对拍 R1 防回归（双流形态）：真实 aarch64 claw --version 先向 stderr
        // 写 '[embedded] tokio worker threads limited to 2'、再向 stdout 写
        // 'claw 0.1.0'——旧脚本 2>&1 + head -n 1 取 stderr 横幅，汇总行
        // `startup-check PASS (...): [embedded] ...`。run_capture 的合并流
        // 必须同样取横幅而不是版本串。
        let root = std::env::temp_dir().join("claw-deploy-core-bundle-dualstream");
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("create root");
        let inputs = make_fixture(&root, aarch64_claw_with_runpath(), None);
        assemble(&inputs).expect("assemble succeeds");
        let banner_stub = compile_banner_stub(&root);
        let sysroot = root.join("sysroot");
        fs::create_dir_all(&sysroot).expect("create sysroot");
        let mut qemu_inputs = inputs.clone();
        qemu_inputs.qemu = Some(banner_stub);
        qemu_inputs.sysroot = Some(sysroot.to_string_lossy().to_string());
        let (startup_cmd, startup_out) = run_startup_check(&qemu_inputs).expect("startup passes");
        assert_eq!(
            startup_cmd,
            format!("qemu-aarch64 -L {}", sysroot.display())
        );
        assert_eq!(
            startup_out, "[embedded] tokio worker threads limited to 2",
            "汇总行首行必须取 stderr 横幅（写入序首个流的第一行），不是 stdout 版本串"
        );
        let _ = fs::remove_dir_all(&root);
    }

    /// 编译双流输出的 stub：先 stderr 横幅、后 stdout 版本串
    /// （模拟真实 aarch64 claw --version 的输出形态；exit 0）。
    fn compile_banner_stub(dir: &Path) -> PathBuf {
        let src = dir.join("banner_stub.rs");
        fs::write(
            &src,
            "fn main() {\n    eprintln!(\"[embedded] tokio worker threads limited to 2\");\n    println!(\"claw 0.1.0\");\n}\n",
        )
        .expect("write banner stub source");
        let out = dir.join(if cfg!(windows) {
            "banner_stub_qemu.exe"
        } else {
            "banner_stub_qemu"
        });
        let status = Command::new("rustc")
            .arg("--edition")
            .arg("2024")
            .arg("-o")
            .arg(&out)
            .arg(&src)
            .status()
            .expect("spawn rustc");
        assert!(status.success(), "rustc must compile the banner stub");
        out
    }

    /// 编译一个最小 exit-0 stub 可执行文件（充当假 qemu；宿主原生可执行）。
    fn compile_stub(dir: &Path) -> PathBuf {
        let src = dir.join("stub.rs");
        fs::write(&src, "fn main() { std::process::exit(0); }\n").expect("write stub source");
        let out = dir.join(if cfg!(windows) {
            "stub_qemu.exe"
        } else {
            "stub_qemu"
        });
        let status = Command::new("rustc")
            .arg("--edition")
            .arg("2024")
            .arg("-o")
            .arg(&out)
            .arg(&src)
            .status()
            .expect("spawn rustc");
        assert!(status.success(), "rustc must compile the stub");
        out
    }
}
