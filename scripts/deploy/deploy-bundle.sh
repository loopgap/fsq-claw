#!/usr/bin/env bash
# ============================================================================
# deploy-bundle.sh —— 组装部署包（通用层委托入口）
#
# 本脚本是 xtask bundle（claw-deploy-core 下沉库）的参数透传委托层。组装的
# 全部事实检查在委托实现内执行：前置校验（bin 目录、claw/claw-gateway 可执行、
# robotd、配置模板、协议文档、--lib-src 目录）、ELF 身份（Machine 必须
# AArch64，Rust 内建 ELF 解析，不再依赖外部 readelf）、输出目录不覆盖（LAW 8）、
# 白名单拷贝、RUNPATH 子目录推导（$ORIGIN 相对路径）、NEEDED 共享库收集
# （运行布局三层 → 交叉工具链兜底，逐库校验架构，解析不到即 fail-closed）、
# fail-closed 排除复查（.git/密钥/数据库/日志/临时文件命中即拒绝）、目标架构
# 启动检查（对包内 bin/claw 执行 --version：直接执行 → qemu-aarch64 -L 回退，
# 不设 LD_LIBRARY_PATH；sysroot 由交叉 gcc -print-sysroot 解析，空或 "/" 视为
# 不可用——见 claw-deploy-core resolve.rs normalize_sysroot）、FILE-COUNT 与
# MANIFEST 生成及自校验、汇总输出。
#
# 与旧 shell 实现的五维对拍基线见 .tmp/three-step/equivalence/run2/evidence/
# verdict.md（2026-11-19）：退出码/MANIFEST/FILE-COUNT/布局树/stdout 汇总段一致。
# 2026-11-30 D15 后汇总新增 host-provided 行（glibc 家族不再打包），布局树与
# MANIFEST 仍按文件事实生成，因此与旧版汇总不再逐字节一致。
#
# 包内容（白名单不变量）：bin/claw、bin/claw-gateway、bin/robotd（可选）、
#   lib/<RUNPATH 推导子目录>/<非 glibc 的 soname>、config/config.example.toml、
#   docs/monitor-contract.md、FILE-COUNT.txt、MANIFEST-sha256.txt。
#
# 与旧版的三处显式差异（委托实现的既定语义，非静默变更）：
#   1. --readelf 被委托实现接受但忽略（ELF 解析为 Rust 内建，xtask bundle 用法
#      文档同口径）；旧版 readelf 缺失即拒绝打包，新版不再依赖外部 readelf。
#   2. glibc 家族按目标宿主提供（HOST_PROVIDED_SONAMES），不再收集/打包；
#      汇总新增 host-provided 行（D15）。
#   3. 委托执行体不可用（CLAW_XTASK_BIN 指向不可执行文件、cargo 缺失、或
#      cargo 执行失败）时显式失败退出 1，不静默降级。
#
# 用法：
#   deploy-bundle.sh --bin-dir <含 claw 与 claw-gateway 的目录> [--robotd <robotd 路径>]
#                    [--lib-src <运行布局目录> ...] [--repo-root <仓库根>] --out <输出目录>
#                    [--readelf <命令>] [--gcc <命令>] [--qemu <路径>] [--sysroot <目录>]
#   环境变量缺省：CLAW_DEPLOY_BIN_DIR / ROBOTD_BIN_PATH / CLAW_DEPLOY_REPO_ROOT /
#   CLAW_DEPLOY_OUT_DIR / CLAW_DEPLOY_READELF / CLAW_DEPLOY_CROSS_GCC /
#   CLAW_DEPLOY_QEMU / CLAW_DEPLOY_SYSROOT（命令行旗标优先；--out 必须给出）
#
# 退出码：0 = 组装成功（含启动检查通过）；1 = 前置校验、ELF/NEEDED 收集、
#         fail-closed 复查或启动检查失败（或委托执行体不可用）；64 = 用法错误。
# 目录纪律（LAW 8）：--out 目录必须不存在或为空——绝不覆盖既有证据或产物。
# ============================================================================
set -u

usage() {
    cat <<'USAGE'
用法: deploy-bundle.sh --bin-dir <目录> [--robotd <路径>] [--lib-src <目录> ...]
                [--repo-root <仓库根>] --out <输出目录>
                [--readelf <命令>] [--gcc <命令>] [--qemu <路径>] [--sysroot <目录>]

必选:
  --bin-dir <目录>   含 claw 与 claw-gateway 可执行文件的目录（或设 CLAW_DEPLOY_BIN_DIR）
  --out <目录>       输出目录，必须不存在或为空（或设 CLAW_DEPLOY_OUT_DIR）
可选:
  --robotd <路径>    robotd 可执行文件，仅显式提供时收录（或设 ROBOTD_BIN_PATH）
  --lib-src <目录>   共享库运行布局目录，收集 NEEDED 时随 bin 目录一并探测（可重复给出）
  --repo-root <目录> 仓库根，用于取配置模板与协议文档（或设 CLAW_DEPLOY_REPO_ROOT；
                     缺省按本脚本所在位置自动推断）
  --readelf <命令>   兼容旧调用参数；ELF 由 Rust 解析，此参数接受但不使用
  --gcc <命令>       交叉 gcc 覆写（或设 CLAW_DEPLOY_CROSS_GCC；缺省
                     aarch64-linux-gnu-gcc；用于 -print-file-name 兜底解析 NEEDED 共享库
                     与 -print-sysroot 取 qemu -L 前缀）
  --qemu <路径>      qemu-aarch64 路径覆写（或设 CLAW_DEPLOY_QEMU；缺省按 PATH 探测）
  --sysroot <目录>   qemu -L 前缀覆写（或设 CLAW_DEPLOY_SYSROOT；缺省由 --gcc
                     -print-sysroot 解析，同 .tmp/stage3/exp3-arm64.sh:152-153）

打包环境要求：须在能执行目标架构 ELF 的环境打包（aarch64 产物在宿主 Windows 上打包会因
启动检查无法执行而如实失败；请在 stage3 容器等具备 qemu-aarch64/sysroot 的环境打包）。

退出码: 0=成功（含启动检查通过） 1=校验/收集/复查/启动检查失败 64=用法错误
USAGE
}

err() { printf 'deploy-bundle: FAIL %s\n' "$1" >&2; }

BIN_DIR="${CLAW_DEPLOY_BIN_DIR:-}"
ROBOTD_SRC="${ROBOTD_BIN_PATH:-}"
REPO_ROOT="${CLAW_DEPLOY_REPO_ROOT:-}"
OUT_DIR="${CLAW_DEPLOY_OUT_DIR:-}"
READELF_OPT="${CLAW_DEPLOY_READELF:-}"
CROSS_GCC_OPT="${CLAW_DEPLOY_CROSS_GCC:-}"
QEMU_OPT="${CLAW_DEPLOY_QEMU:-}"
SYSROOT_OPT="${CLAW_DEPLOY_SYSROOT:-}"
LIB_SRC_DIRS=()

while [ $# -gt 0 ]; do
    case "$1" in
        --bin-dir) [ $# -ge 2 ] && BIN_DIR="$2" && shift ;;
        --robotd) [ $# -ge 2 ] && ROBOTD_SRC="$2" && shift ;;
        --lib-src) [ $# -ge 2 ] && LIB_SRC_DIRS+=("$2") && shift ;;
        --repo-root) [ $# -ge 2 ] && REPO_ROOT="$2" && shift ;;
        --readelf) [ $# -ge 2 ] && READELF_OPT="$2" && shift ;;
        --gcc) [ $# -ge 2 ] && CROSS_GCC_OPT="$2" && shift ;;
        --qemu) [ $# -ge 2 ] && QEMU_OPT="$2" && shift ;;
        --sysroot) [ $# -ge 2 ] && SYSROOT_OPT="$2" && shift ;;
        --out) [ $# -ge 2 ] && OUT_DIR="$2" && shift ;;
        -h | --help) usage; exit 0 ;;
        *) printf '未知参数: %s\n' "$1" >&2; usage >&2; exit 64 ;;
    esac
    shift
done

if [ -z "$BIN_DIR" ] || [ -z "$OUT_DIR" ]; then
    printf '缺必选参数：--bin-dir 与 --out\n' >&2
    usage >&2
    exit 64
fi

# 仓库根：显式给定 > 按脚本位置推断（本脚本位于 <仓库根>/scripts/deploy/ 下，
# 推断值始终显式传给委托实现，不依赖其编译期缺省）。脚本位置用纯 bash 参数
# 展开推导（与 dirname 同语义：无斜杠取 "."），不依赖外部 coreutils。
case "${BASH_SOURCE[0]}" in
    */*) SCRIPT_DIR="${BASH_SOURCE[0]%/*}" ;;
    *) SCRIPT_DIR="." ;;
esac
if [ -z "$REPO_ROOT" ]; then
    REPO_ROOT="$(cd "$SCRIPT_DIR/../.." 2>/dev/null && pwd)" || REPO_ROOT=""
fi

# ---- 组装 xtask bundle 参数（与旧版完全相同旗标集，逐个透传）------------------
XTASK_ARGS=(bundle --bin-dir "$BIN_DIR" --out "$OUT_DIR")
[ -n "$ROBOTD_SRC" ] && XTASK_ARGS+=(--robotd "$ROBOTD_SRC")
for d in "${LIB_SRC_DIRS[@]+"${LIB_SRC_DIRS[@]}"}"; do
    XTASK_ARGS+=(--lib-src "$d")
done
[ -n "$REPO_ROOT" ] && XTASK_ARGS+=(--repo-root "$REPO_ROOT")
[ -n "$READELF_OPT" ] && XTASK_ARGS+=(--readelf "$READELF_OPT")
[ -n "$CROSS_GCC_OPT" ] && XTASK_ARGS+=(--gcc "$CROSS_GCC_OPT")
[ -n "$QEMU_OPT" ] && XTASK_ARGS+=(--qemu "$QEMU_OPT")
[ -n "$SYSROOT_OPT" ] && XTASK_ARGS+=(--sysroot "$SYSROOT_OPT")

# ---- 委托执行与退出码透传 ------------------------------------------------------
# 执行体解析：CLAW_XTASK_BIN（必须可执行）→ cargo run --quiet --locked -p xtask
# → 都不可用即显式失败（不静默降级）。xtask bundle 退出码 0/1/64 原样透传——
# 1 与 64 时委托实现已在 stderr 给出与旧版同文案的显式失败说明，本层不再追加；
# 其余退出码（如 cargo 自身失败）归一为 1 并附显式失败说明。
delegate_rc=0
if [ -n "${CLAW_XTASK_BIN:-}" ]; then
    if [ ! -x "$CLAW_XTASK_BIN" ]; then
        err "CLAW_XTASK_BIN='$CLAW_XTASK_BIN' 不可执行——委托执行体缺失，拒绝打包（不静默降级）"
        exit 1
    fi
    "$CLAW_XTASK_BIN" "${XTASK_ARGS[@]}"
    delegate_rc=$?
else
    if ! command -v cargo >/dev/null 2>&1; then
        err "cargo 不可用且 CLAW_XTASK_BIN 未设——无法执行 xtask bundle，拒绝打包（fail-closed，不静默降级）"
        exit 1
    fi
    cargo run --quiet --locked -p xtask -- "${XTASK_ARGS[@]}"
    delegate_rc=$?
fi
case "$delegate_rc" in
    0 | 1 | 64) exit "$delegate_rc" ;;
    *) err "xtask bundle 执行异常（退出码 $delegate_rc）——包目录保留待人工检查，不得分发使用"
        exit 1 ;;
esac
