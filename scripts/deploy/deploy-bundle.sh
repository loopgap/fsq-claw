#!/usr/bin/env bash
# ============================================================================
# deploy-bundle.sh —— 组装部署包（claw 运行时 + claw NEEDED 共享库 + 网关 + 配置模板 + 探测协议文档）
#
# 包内容（白名单式收集：只收录下面明确列出的文件，未列出的任何文件一律不进包）：
#   bin/claw                    必选，仓库根 package "claw" 的构建产物（Cargo.toml:204-207）
#   bin/claw-gateway            必选，services/gateway-rust 的构建产物（包名 claw-gateway）
#   bin/robotd                  可选，microduck 固定源 daemon 构建产物，仅显式提供时收录
#   lib/<soname>                必选，bin/claw 的 NEEDED 共享库逐个收集（运行布局优先、
#                               交叉工具链 sysroot 兜底，逐个校验 ELF Machine；见下）
#   config/config.example.toml  配置模板（仓库根 config.example.toml 的副本）
#   docs/monitor-contract.md    探测协议文档（docs/deploy/monitor-contract.md 的副本）
#   FILE-COUNT.txt              打包文件数（不含 MANIFEST-sha256.txt 与本文件自身）
#   MANIFEST-sha256.txt         sha256sum 校验清单（不含自身；cd 包根目录后 sha256sum -c 可验）
#
# 可运行性证据链（2026-11-18 修正：打包检查必须证明真实产物可运行，缺运行库的包不得出包）：
#   1. ELF 身份：bin/claw、bin/claw-gateway（及 --robotd）的 readelf -h Machine 必须为
#      AArch64（部署目标 aarch64 真机；判据同 exp3-arm64.sh:138-140 arm64_elf_identity）。
#   2. 共享库收集：readelf -d 读出 bin/claw 全部 NEEDED soname，逐个解析为真实文件拷入
#      lib/。解析顺序：bin 目录自身运行布局（bin-dir、bin-dir/lib、bin-dir/lib/claw，及
#      每个 --lib-src 目录的对应三层）优先，再兜底交叉工具链（--gcc，缺省
#      aarch64-linux-gnu-gcc，-print-file-name 逐库解析）。任一 NEEDED 解析不到，或解析
#      结果 ELF Machine 非 AArch64，即打包失败（fail-closed）——哈希与存在性检查发现不了
#      缺运行库，收集检查补上这一面。exp3 判据 arm64_elf_identity 实测当前 claw
#      NEEDED=5（libgcc_s.so.1 libpthread.so.0 libm.so.6 libdl.so.2 libc.so.6，证据
#      .tmp/stage3-evidence/exp3/criteria.log）。
#   3. 目标架构启动检查（可运行性证据）：对包内 bin/claw（不是源 bin 目录）执行
#      --version：优先直接执行（打包宿主本身可运行 aarch64 时），失败则
#      qemu-aarch64 -L <sysroot> bin/claw --version。配方出处 .tmp/stage3/exp3-arm64.sh
#      :151-168（run_aarch64 直接执行→qemu 回退结构 :154-162；sysroot 经交叉 gcc
#      -print-sysroot 解析 :152-153；判据 qemu_step1_version :165-168）。
#      LD_LIBRARY_PATH=lib/ 使本次启动加载的正是包内收集的共享库，同时证明 lib/ 收集有效。
#      启动失败（含 qemu/sysroot/readelf 缺失而无法执行）= 打包校验失败（fail-closed）：
#      无法证明可运行性的包不得分发。因此打包须在能执行目标 ELF 的环境进行（如 stage3
#      容器：qemu-aarch64 + 交叉 sysroot；Windows 宿主无法执行 aarch64 ELF，启动检查会
#      如实失败退出 1）。
#
# 哈希自校验定位（必要条件，非充分条件）：MANIFEST-sha256.txt 与 sha256sum -c 只证明包内
#   文件与清单一致、未损坏被篡改——哈希一致不证明可运行，启动检查才是可运行性证据。
#   两道检查全过，部署包才可分发。bin/claw-gateway 与 bin/robotd 不做 --version 启动检查
#   （服务器/守护进程语义不同），其可运行性由部署机 health-probe.sh（gateway_tcp 等）如实
#   探测，见 docs/deploy/monitor-contract.md。
#
# 排除纪律（fail-closed 双保险）：
#   第一道：白名单收集本身不收录任何其他文件。
#   第二道：拷贝完成后逐项复查包内文件，凡命中 .git、密钥（*.key / *.pem / *.p12 /
#   id_* / .ssh）、用户数据与数据库（*.db / *.db-wal / *.db-shm /
#   .claw-storage-ledger.json / .claw / logs）、临时与备份（*.bak / *.tmp / .tmp）
#   模式即判定部署包无效并退出 1，包目录保留待人工检查，不得使用。
#
# 用法：
#   deploy-bundle.sh --bin-dir <含 claw 与 claw-gateway 的目录> [--robotd <robotd 路径>]
#                    [--lib-src <运行布局目录> ...] [--repo-root <仓库根>] --out <输出目录>
#                    [--readelf <命令>] [--gcc <命令>] [--qemu <路径>] [--sysroot <目录>]
#   环境变量缺省：CLAW_DEPLOY_BIN_DIR / ROBOTD_BIN_PATH / CLAW_DEPLOY_REPO_ROOT /
#   CLAW_DEPLOY_OUT_DIR / CLAW_DEPLOY_READELF / CLAW_DEPLOY_CROSS_GCC /
#   CLAW_DEPLOY_QEMU / CLAW_DEPLOY_SYSROOT
#   （命令行旗标优先；--out 必须给出，不缺省，避免误写目录。）
#
# 退出码：0 = 组装成功（含启动检查通过）；1 = 前置校验、共享库收集、fail-closed 复查或
#         启动检查失败；64 = 用法错误。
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
  --readelf <命令>   readelf 命令覆写（或设 CLAW_DEPLOY_READELF；缺省按 PATH 探测
                     readelf / aarch64-linux-gnu-readelf；两个都找不到时打包失败）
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

# 仓库根：显式给定 > 按脚本位置推断（本脚本位于 <仓库根>/scripts/deploy/ 下）
if [ -z "$REPO_ROOT" ]; then
    REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." 2>/dev/null && pwd)" || REPO_ROOT=""
fi

CONFIG_TEMPLATE="$REPO_ROOT/config.example.toml"
CONTRACT_DOC="$REPO_ROOT/docs/deploy/monitor-contract.md"

# ---- 前置校验 ----------------------------------------------------------------
err() { printf 'deploy-bundle: FAIL %s\n' "$1" >&2; }

if [ ! -d "$BIN_DIR" ]; then
    err "bin 目录不存在: $BIN_DIR"
    exit 1
fi
for bin_name in claw claw-gateway; do
    if [ ! -x "$BIN_DIR/$bin_name" ]; then
        err "缺少可执行文件: $BIN_DIR/$bin_name"
        exit 1
    fi
done
if [ -n "$ROBOTD_SRC" ] && [ ! -x "$ROBOTD_SRC" ]; then
    err "robotd 路径不存在或不可执行: $ROBOTD_SRC"
    exit 1
fi
if [ ! -f "$CONFIG_TEMPLATE" ]; then
    err "配置模板不存在: $CONFIG_TEMPLATE（--repo-root 或 CLAW_DEPLOY_REPO_ROOT 指向仓库根）"
    exit 1
fi
if [ ! -f "$CONTRACT_DOC" ]; then
    err "协议文档不存在: $CONTRACT_DOC"
    exit 1
fi

# --lib-src 目录存在性校验
for d in "${LIB_SRC_DIRS[@]}"; do
    if [ ! -d "$d" ]; then
        err "--lib-src 目录不存在: $d"
        exit 1
    fi
done

# ---- 工具解析（可运行性检查依赖；旗标 > 环境变量 > PATH 自动探测）--------------
# readelf：ELF 身份（Machine）与 NEEDED 共享库提取都依赖它；缺失即无法证明包自足，拒绝打包。
READELF="$READELF_OPT"
if [ -z "$READELF" ]; then
    for cand in readelf aarch64-linux-gnu-readelf; do
        if command -v "$cand" >/dev/null 2>&1; then
            READELF="$cand"
            break
        fi
    done
fi
if [ -z "$READELF" ]; then
    err "readelf 不可用（PATH 无 readelf / aarch64-linux-gnu-readelf，可用 --readelf 或 CLAW_DEPLOY_READELF 指定）：无法做 ELF 身份与 NEEDED 收集检查，拒绝打包（fail-closed）"
    exit 1
fi
CROSS_GCC="${CROSS_GCC_OPT:-aarch64-linux-gnu-gcc}"
QEMU="$QEMU_OPT"
if [ -z "$QEMU" ]; then
    QEMU="$(command -v qemu-aarch64 2>/dev/null || true)"
fi
# sysroot 解析同 .tmp/stage3/exp3-arm64.sh:152-153：交叉 gcc -print-sysroot，空或不存在则置空。
SYSROOT="$SYSROOT_OPT"
if [ -z "$SYSROOT" ] && command -v "$CROSS_GCC" >/dev/null 2>&1; then
    SYSROOT="$("$CROSS_GCC" -print-sysroot 2>/dev/null || true)"
fi
[ -n "$SYSROOT" ] && [ -d "$SYSROOT" ] || SYSROOT=""

# ---- ELF 身份校验：Machine 必须 AArch64（部署目标 aarch64 真机）----------------
# 判据同 exp3-arm64.sh:138-140 arm64_elf_identity；非 ELF 文件读不出 Machine，同样拒绝
# （哈希与存在性检查发现不了的"假 claw"在此拦截）。
for bin_name in claw claw-gateway; do
    machine="$("$READELF" -h "$BIN_DIR/$bin_name" 2>/dev/null | awk '/Machine:/ {print $2}')"
    if [ "$machine" != "AArch64" ]; then
        err "$bin_name ELF Machine='$machine'，期望 AArch64（判据 exp3-arm64.sh:138-140 arm64_elf_identity 同口径），拒绝打包（fail-closed）"
        exit 1
    fi
done
if [ -n "$ROBOTD_SRC" ]; then
    machine="$("$READELF" -h "$ROBOTD_SRC" 2>/dev/null | awk '/Machine:/ {print $2}')"
    if [ "$machine" != "AArch64" ]; then
        err "robotd ELF Machine='$machine'，期望 AArch64，拒绝打包（fail-closed）"
        exit 1
    fi
fi

if [ -e "$OUT_DIR" ] && [ -n "$(find "$OUT_DIR" -mindepth 1 -maxdepth 1 2>/dev/null | head -n 1)" ]; then
    err "输出目录非空，拒绝覆盖（LAW 8：绝不覆盖既有证据）: $OUT_DIR"
    exit 1
fi
mkdir -p "$OUT_DIR" || { err "输出目录创建失败: $OUT_DIR"; exit 1; }

# ---- 白名单拷贝 ---------------------------------------------------------------
mkdir -p "$OUT_DIR/bin" "$OUT_DIR/config" "$OUT_DIR/docs"
cp -p "$BIN_DIR/claw" "$OUT_DIR/bin/claw" || { err "拷贝 claw 失败"; exit 1; }
cp -p "$BIN_DIR/claw-gateway" "$OUT_DIR/bin/claw-gateway" || { err "拷贝 claw-gateway 失败"; exit 1; }
if [ -n "$ROBOTD_SRC" ]; then
    cp -p "$ROBOTD_SRC" "$OUT_DIR/bin/robotd" || { err "拷贝 robotd 失败"; exit 1; }
fi
cp -p "$CONFIG_TEMPLATE" "$OUT_DIR/config/config.example.toml" || { err "拷贝配置模板失败"; exit 1; }
cp -p "$CONTRACT_DOC" "$OUT_DIR/docs/monitor-contract.md" || { err "拷贝协议文档失败"; exit 1; }

# ---- 共享库收集：bin/claw 的 NEEDED 共享库逐个解析进 lib/ ----------------------
# 只收集 bin/claw 的直接 NEEDED（当前构建 NEEDED=5，全为 glibc/libgcc，无二级依赖）；
# 传递依赖缺口由下方启动检查兜底——启动加载失败即打包失败。解析不到或架构不符即
# fail-closed：缺运行库的包不得出包。
mkdir -p "$OUT_DIR/lib"
NEEDED_SONAMES="$("$READELF" -d "$BIN_DIR/claw" 2>/dev/null | sed -n 's/.*(NEEDED).*\[\(.*\)\]$/\1/p' | sort -u)"

# 探测目录清单：bin 目录自身运行布局（含 lib/、lib/claw/ 三层）+ 每个 --lib-src 目录同三层。
PROBE_DIRS="$BIN_DIR
$BIN_DIR/lib
$BIN_DIR/lib/claw"
if [ "${#LIB_SRC_DIRS[@]}" -gt 0 ]; then
    for d in "${LIB_SRC_DIRS[@]}"; do
        PROBE_DIRS="$PROBE_DIRS
$d
$d/lib
$d/lib/claw"
    done
fi

SONAMES_COLLECTED=""
for soname in $NEEDED_SONAMES; do
    lib_src=""
    while IFS= read -r probe_dir; do
        if [ -n "$probe_dir" ] && [ -f "$probe_dir/$soname" ]; then
            lib_src="$probe_dir/$soname"
            break
        fi
    done < <(printf '%s\n' "$PROBE_DIRS")
    if [ -z "$lib_src" ] && command -v "$CROSS_GCC" >/dev/null 2>&1; then
        # 交叉工具链兜底：-print-file-name 逐库解析（未命中时 gcc 会原样回显输入名，需排除）。
        cand="$("$CROSS_GCC" -print-file-name="$soname" 2>/dev/null || true)"
        if [ -n "$cand" ] && [ "$cand" != "$soname" ] && [ -f "$cand" ]; then
            lib_src="$cand"
        fi
    fi
    if [ -z "$lib_src" ]; then
        err "NEEDED 共享库无法解析: $soname（bin 目录运行布局与 --lib-src 各层无此文件，交叉工具链 $CROSS_GCC 也未提供）——包会缺运行库，拒绝打包（fail-closed）"
        exit 1
    fi
    lib_machine="$("$READELF" -h "$lib_src" 2>/dev/null | awk '/Machine:/ {print $2}')"
    if [ "$lib_machine" != "AArch64" ]; then
        err "NEEDED 共享库架构不符: $soname ← $lib_src Machine='$lib_machine'，期望 AArch64——错架构库会使真机加载失败，拒绝打包（fail-closed）"
        exit 1
    fi
    cp -pL "$lib_src" "$OUT_DIR/lib/$soname" || { err "拷贝共享库失败: $soname ← $lib_src"; exit 1; }
    SONAMES_COLLECTED="$SONAMES_COLLECTED $soname"
done

# ---- fail-closed 复查：包内任何文件不得命中排除模式 -----------------------------
# 命中即中止：部署包无效，保留现场待人工检查，不得分发使用。
VIOLATION=0
while IFS= read -r packed_file; do
    base="$(basename "$packed_file")"
    case "$packed_file" in
        */.git/* | */.git) VIOLATION=1; printf 'deploy-bundle: 排除模式命中(.git): %s\n' "$packed_file" >&2 ;;
    esac
    case "$base" in
        *.key | *.pem | *.p12 | id_* | .ssh*)
            VIOLATION=1; printf 'deploy-bundle: 排除模式命中(密钥): %s\n' "$packed_file" >&2
            ;;
        # *.db 已覆盖 memory.db 字面量（shellcheck SC2221/SC2222：保留字面量会成为永不匹配的死模式）
        *.db | *.db-wal | *.db-shm | .claw-storage-ledger.json)
            VIOLATION=1; printf 'deploy-bundle: 排除模式命中(数据库/用户数据): %s\n' "$packed_file" >&2
            ;;
        .claw | logs | *.bak | *.tmp)
            VIOLATION=1; printf 'deploy-bundle: 排除模式命中(用户配置/日志/临时): %s\n' "$packed_file" >&2
            ;;
    esac
done < <(find "$OUT_DIR" -type f 2>/dev/null)

if [ "$VIOLATION" -ne 0 ]; then
    err "部署包无效（fail-closed 复查未过）：包目录保留待人工检查，不得分发使用: $OUT_DIR"
    exit 1
fi

# ---- 可运行性启动检查（fail-closed）-------------------------------------------
# 哈希一致不证明可运行，启动检查才是可运行性证据。对包内 bin/claw（不是源 bin 目录）
# 执行 --version：优先直接执行（打包宿主本身可运行 aarch64 时），失败则
# qemu-aarch64 -L <sysroot>。配方出处 .tmp/stage3/exp3-arm64.sh:151-168（直接执行→qemu
# 回退结构 :154-162；sysroot 解析 :152-153；判据 qemu_step1_version :165-168）。
# LD_LIBRARY_PATH=lib/ 使本次启动加载的正是包内收集的共享库，同时证明 lib/ 收集有效。
STARTUP_OK=0
STARTUP_CMD=""
STARTUP_OUT=""
STARTUP_RC=""
STARTUP_OUT="$(LD_LIBRARY_PATH="$OUT_DIR/lib" "$OUT_DIR/bin/claw" --version 2>&1)"
direct_rc=$?
if [ "$direct_rc" -eq 0 ]; then
    STARTUP_OK=1
    STARTUP_CMD="直接执行（宿主可原生运行 aarch64）"
else
    if [ -z "$QEMU" ] || [ ! -x "$QEMU" ]; then
        STARTUP_REASON="qemu-aarch64 不在 PATH（--qemu 或 CLAW_DEPLOY_QEMU 可指定）"
    elif [ -z "$SYSROOT" ]; then
        STARTUP_REASON="sysroot 不可得（--sysroot 或 CLAW_DEPLOY_SYSROOT 可指定，或需可用的 $CROSS_GCC）"
    else
        STARTUP_OUT="$(LD_LIBRARY_PATH="$OUT_DIR/lib" "$QEMU" -L "$SYSROOT" "$OUT_DIR/bin/claw" --version 2>&1)"
        qemu_rc=$?
        STARTUP_RC="$qemu_rc"
        if [ "$qemu_rc" -eq 0 ]; then
            STARTUP_OK=1
            STARTUP_CMD="qemu-aarch64 -L $SYSROOT"
        else
            STARTUP_REASON="qemu 启动退出码 $qemu_rc"
        fi
    fi
fi
if [ "$STARTUP_OK" -ne 1 ]; then
    [ -n "$STARTUP_RC" ] || STARTUP_RC="$direct_rc"
    err "启动检查失败：无法证明包内 claw 可运行（${STARTUP_REASON:-直接执行退出码 $STARTUP_RC}）——启动检查才是可运行性证据，哈希一致不证明可运行"
    if [ -n "$STARTUP_OUT" ]; then
        printf 'deploy-bundle: 启动输出首行: %s\n' "$(printf '%s\n' "$STARTUP_OUT" | head -n 1)" >&2
    fi
    err "部署包无效（启动检查未过）：包目录保留待人工检查，不得分发使用: $OUT_DIR"
    exit 1
fi
STARTUP_OUT="$(printf '%s\n' "$STARTUP_OUT" | head -n 1)"

# ---- 清单与文件数 --------------------------------------------------------------
# FILE-COUNT.txt：打包文件数（不含 MANIFEST-sha256.txt 与 FILE-COUNT.txt 自身）。
PACKED_COUNT="$(find "$OUT_DIR" -type f 2>/dev/null | grep -v -e '/MANIFEST-sha256\.txt$' -e '/FILE-COUNT\.txt$' | wc -l | tr -d '[:space:]')"
printf '%s\n' "$PACKED_COUNT" > "$OUT_DIR/FILE-COUNT.txt"

# MANIFEST-sha256.txt：sha256sum 格式清单（MANIFEST 不列自身；FILE-COUNT.txt 列入）。
# lib/ 内容随 NEEDED 收集结果而定，故按 find 逐文件枚举（LC_ALL=C sort 定序），不再用固定名单。
# 哈希自校验定位（必要条件，非充分条件）：哈希一致不证明可运行，启动检查才是可运行性证据
# （见上方启动检查段）。生成后立即用 sha256sum -c 自校验，清单损坏即失败；清单条数必须与
# FILE-COUNT 一致（逐文件枚举应恰好比 PACKED_COUNT 多 FILE-COUNT.txt 一条），不一致即 fail-closed。
(
    cd "$OUT_DIR" || exit 1
    find . -mindepth 1 -type f ! -name 'MANIFEST-sha256.txt' -printf '%P\n' 2>/dev/null \
        | LC_ALL=C sort \
        | while IFS= read -r f; do sha256sum "$f"; done > MANIFEST-sha256.txt
) || { err "MANIFEST 生成失败"; exit 1; }

MANIFEST_LINES="$(grep -c '^[0-9a-f]\{64\}  ' "$OUT_DIR/MANIFEST-sha256.txt" || true)"
if [ "$MANIFEST_LINES" != "$((PACKED_COUNT + 1))" ]; then
    err "MANIFEST 条数($MANIFEST_LINES)与 FILE-COUNT($PACKED_COUNT)+1 不一致——枚举有缺口，拒绝打包（fail-closed）"
    exit 1
fi

if ! (cd "$OUT_DIR" && sha256sum --check --strict MANIFEST-sha256.txt >/dev/null 2>&1); then
    err "MANIFEST 自校验失败（sha256sum -c 未过）"
    exit 1
fi

# ---- 汇总 ---------------------------------------------------------------------
printf 'deploy-bundle: PASS 部署包组装完成: %s\n' "$OUT_DIR"
printf 'deploy-bundle: startup-check PASS (%s): %s\n' "$STARTUP_CMD" "$STARTUP_OUT"
printf 'deploy-bundle: shared-libs (claw NEEDED):%s\n' "$SONAMES_COLLECTED"
printf 'deploy-bundle: file-count=%s\n' "$(cat "$OUT_DIR/FILE-COUNT.txt")"
while IFS= read -r line; do
    printf 'deploy-bundle: manifest %s\n' "$line"
done < "$OUT_DIR/MANIFEST-sha256.txt"
exit 0
