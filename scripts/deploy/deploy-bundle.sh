#!/usr/bin/env bash
# ============================================================================
# deploy-bundle.sh —— 组装部署包（claw 运行时 + 网关 + 配置模板 + 探测协议文档）
#
# 包内容（白名单式收集：只收录下面明确列出的文件，未列出的任何文件一律不进包）：
#   bin/claw                    必选，仓库根 package "claw" 的构建产物（Cargo.toml:204-207）
#   bin/claw-gateway            必选，services/gateway-rust 的构建产物（包名 claw-gateway）
#   bin/robotd                  可选，microduck 固定源 daemon 构建产物，仅显式提供时收录
#   config/config.example.toml  配置模板（仓库根 config.example.toml 的副本）
#   docs/monitor-contract.md    探测协议文档（docs/deploy/monitor-contract.md 的副本）
#   FILE-COUNT.txt              打包文件数（不含 MANIFEST-sha256.txt 与本文件自身）
#   MANIFEST-sha256.txt         sha256sum 校验清单（不含自身；cd 包根目录后 sha256sum -c 可验）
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
#                    [--repo-root <仓库根>] --out <输出目录>
#   环境变量缺省：CLAW_DEPLOY_BIN_DIR / ROBOTD_BIN_PATH / CLAW_DEPLOY_REPO_ROOT / CLAW_DEPLOY_OUT_DIR
#   （命令行旗标优先；--out 必须给出，不缺省，避免误写目录。）
#
# 退出码：0 = 组装成功；1 = 前置校验或 fail-closed 复查失败；64 = 用法错误。
# 目录纪律（LAW 8）：--out 目录必须不存在或为空——绝不覆盖既有证据或产物。
# ============================================================================
set -u

usage() {
    cat <<'USAGE'
用法: deploy-bundle.sh --bin-dir <目录> [--robotd <路径>] [--repo-root <仓库根>] --out <输出目录>

必选:
  --bin-dir <目录>   含 claw 与 claw-gateway 可执行文件的目录（或设 CLAW_DEPLOY_BIN_DIR）
  --out <目录>       输出目录，必须不存在或为空（或设 CLAW_DEPLOY_OUT_DIR）
可选:
  --robotd <路径>    robotd 可执行文件，仅显式提供时收录（或设 ROBOTD_BIN_PATH）
  --repo-root <目录> 仓库根，用于取配置模板与协议文档（或设 CLAW_DEPLOY_REPO_ROOT；
                     缺省按本脚本所在位置自动推断）
退出码: 0=成功 1=校验或复查失败 64=用法错误
USAGE
}

BIN_DIR="${CLAW_DEPLOY_BIN_DIR:-}"
ROBOTD_SRC="${ROBOTD_BIN_PATH:-}"
REPO_ROOT="${CLAW_DEPLOY_REPO_ROOT:-}"
OUT_DIR="${CLAW_DEPLOY_OUT_DIR:-}"

while [ $# -gt 0 ]; do
    case "$1" in
        --bin-dir) [ $# -ge 2 ] && BIN_DIR="$2" && shift ;;
        --robotd) [ $# -ge 2 ] && ROBOTD_SRC="$2" && shift ;;
        --repo-root) [ $# -ge 2 ] && REPO_ROOT="$2" && shift ;;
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
        *.db | *.db-wal | *.db-shm | .claw-storage-ledger.json | memory.db)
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

# ---- 清单与文件数 --------------------------------------------------------------
# FILE-COUNT.txt：打包文件数（不含 MANIFEST-sha256.txt 与 FILE-COUNT.txt 自身）。
PACKED_COUNT="$(find "$OUT_DIR" -type f 2>/dev/null | grep -v -e '/MANIFEST-sha256\.txt$' -e '/FILE-COUNT\.txt$' | wc -l | tr -d '[:space:]')"
printf '%s\n' "$PACKED_COUNT" > "$OUT_DIR/FILE-COUNT.txt"

# MANIFEST-sha256.txt：sha256sum 格式清单（MANIFEST 不列自身；FILE-COUNT.txt 列入）。
# 生成后立即用 sha256sum -c 自校验，清单损坏即失败。
(
    cd "$OUT_DIR" || exit 1
    if [ -f bin/robotd ]; then
        sha256sum bin/claw bin/claw-gateway bin/robotd \
            config/config.example.toml docs/monitor-contract.md FILE-COUNT.txt > MANIFEST-sha256.txt
    else
        sha256sum bin/claw bin/claw-gateway \
            config/config.example.toml docs/monitor-contract.md FILE-COUNT.txt > MANIFEST-sha256.txt
    fi
) || { err "MANIFEST 生成失败"; exit 1; }

if ! (cd "$OUT_DIR" && sha256sum --check --strict MANIFEST-sha256.txt >/dev/null 2>&1); then
    err "MANIFEST 自校验失败（sha256sum -c 未过）"
    exit 1
fi

# ---- 汇总 ---------------------------------------------------------------------
printf 'deploy-bundle: PASS 部署包组装完成: %s\n' "$OUT_DIR"
printf 'deploy-bundle: file-count=%s\n' "$(cat "$OUT_DIR/FILE-COUNT.txt")"
while IFS= read -r line; do
    printf 'deploy-bundle: manifest %s\n' "$line"
done < "$OUT_DIR/MANIFEST-sha256.txt"
exit 0
