#!/usr/bin/env bash
# ============================================================================
# stage-payload.sh —— 把"要部署到板上的全部产物"归拢进 deploy/radxa-zero3w/payload/
#
# 做四件事，任一步失败即停（fail-closed）：
#   1. 旧产物整体移到 payload/previous-<时间戳>/（**不删除**，可回滚）
#   2. 调通用打包器 scripts/deploy/deploy-bundle.sh 产出 payload/bundle/
#      （内含 ELF 身份、RUNPATH 布局、启动检查；不通过就不产出）
#   3. 把板端脚本与单元复制到 payload/board/（board.env、preflight-board.sh、
#      install-board.sh、systemd/、README.md）
#   4. 生成 payload/SHA256-INDEX.txt（bundle/ 与 board/ 的整体校验清单）
#
# 退出码：0 = 成功；1 = 打包或校验失败；64 = 用法错误。
# ============================================================================
set -u
export LC_ALL=C

script_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
board_dir="$script_dir"
repo_root=$(cd "$board_dir/../.." && pwd)
payload="$board_dir/payload"
bundle_out="$payload/bundle"
board_copy="$payload/board"
deploy_bundle="$repo_root/scripts/deploy/deploy-bundle.sh"

usage() {
    printf '用法: %s --bin-dir <含 claw 与 claw-gateway 的目录> [--lib-src <dir>]... [--robotd <path>]\n' "$(basename "$0")"
    printf '       [--sysroot <path>] [--qemu <path>]\n'
    printf '产物落点: %s\n' "$payload"
    printf '提示: 打包需要能执行 aarch64 ELF 的环境（构建镜像内或原生 aarch64 宿主）\n'
}

bin_dir=
lib_srcs=()
robotd=
sysroot=
qemu=
while [ "$#" -gt 0 ]; do
    case "$1" in
        --bin-dir) bin_dir="${2:-}"; shift 2 || { usage; exit 64; } ;;
        --lib-src) lib_srcs+=("${2:-}"); shift 2 || { usage; exit 64; } ;;
        --robotd) robotd="${2:-}"; shift 2 || { usage; exit 64; } ;;
        --sysroot) sysroot="${2:-}"; shift 2 || { usage; exit 64; } ;;
        --qemu) qemu="${2:-}"; shift 2 || { usage; exit 64; } ;;
        -h|--help) usage; exit 0 ;;
        *) printf '未知参数: %s\n' "$1" >&2; usage; exit 64 ;;
    esac
done

fail() { printf 'FAIL %s\n' "$1" >&2; exit 1; }

[ -n "$bin_dir" ] || { usage; exit 64; }
[ -d "$bin_dir" ] || fail "bin 目录不存在: $bin_dir"
[ -f "$bin_dir/claw" ] || fail "bin 目录缺少 claw: $bin_dir"
[ -f "$bin_dir/claw-gateway" ] || fail "bin 目录缺少 claw-gateway: $bin_dir"
[ -f "$deploy_bundle" ] || fail "找不到通用打包器: $deploy_bundle"

# ---- 1. 归档旧产物（不删除，可回滚）------------------------------------------
previous=
if [ -d "$bundle_out" ] || [ -d "$board_copy" ]; then
    previous="$payload/previous-$(date +%Y%m%d-%H%M%S)"
    mkdir -p "$previous" || fail "无法创建归档目录: $previous"
    if [ -d "$bundle_out" ]; then mv "$bundle_out" "$previous/bundle" || fail "归档旧 bundle 失败"; fi
    if [ -d "$board_copy" ]; then mv "$board_copy" "$previous/board" || fail "归档旧 board 失败"; fi
    printf '已归档旧产物 → %s\n' "$previous"
fi
rm -f "$payload/SHA256-INDEX.txt"

# ---- 2. 通用打包（fail-closed）-----------------------------------------------
printf '== 打包 bundle ==\n'
bundle_args=(--bin-dir "$bin_dir" --out "$bundle_out" --repo-root "$repo_root")
for d in "${lib_srcs[@]+"${lib_srcs[@]}"}"; do bundle_args+=(--lib-src "$d"); done
[ -n "$robotd" ] && bundle_args+=(--robotd "$robotd")
[ -n "$sysroot" ] && bundle_args+=(--sysroot "$sysroot")
[ -n "$qemu" ] && bundle_args+=(--qemu "$qemu")
if ! bash "$deploy_bundle" "${bundle_args[@]}"; then
    printf 'FAIL 打包未通过，未产出新的 payload/bundle\n' >&2
    [ -n "$previous" ] && printf '     旧产物仍完整保留在 %s\n' "$previous" >&2
    exit 1
fi

# ---- 3. 板端脚本与单元归拢 -----------------------------------------------------
printf '== 归拢板端脚本 board ==\n'
mkdir -p "$board_copy" || fail "无法创建 $board_copy"
for item in board.env preflight-board.sh install-board.sh systemd README.md; do
    [ -e "$board_dir/$item" ] || fail "板卡目录缺少 $item"
    cp -R "$board_dir/$item" "$board_copy/" || fail "复制 $item 失败"
done
# 板上要自足：通用 preflight 与健康探测随 board/ 一起走（board/ 内自成一体，不依赖仓库）
for item in preflight.sh health-probe.sh; do
    src="$repo_root/scripts/deploy/$item"
    [ -f "$src" ] || fail "通用层缺少 $item: $src"
    cp "$src" "$board_copy/" || fail "复制 $item 失败"
done
chmod +x "$board_copy"/*.sh 2>/dev/null || true

# ---- 4. 整体校验清单 -----------------------------------------------------------
( cd "$payload" && find bundle board -type f -print0 | LC_ALL=C sort -z | xargs -0 sha256sum ) \
    > "$payload/SHA256-INDEX.txt" || fail "生成 SHA256-INDEX.txt 失败"

file_count=$(wc -l < "$payload/SHA256-INDEX.txt")
total_bytes=$(find "$payload/bundle" "$payload/board" -type f -exec cat {} + | wc -c)
index_sha=$(sha256sum "$payload/SHA256-INDEX.txt" | awk '{print $1}')

printf '\n== payload 就绪 ==\n'
printf '  位置     : %s\n' "$payload"
printf '  文件数   : %s（bundle + board）\n' "$file_count"
printf '  总字节   : %s\n' "$total_bytes"
printf '  索引哈希 : %s\n' "$index_sha"
printf '  校验     : cd %s && sha256sum --check SHA256-INDEX.txt\n' "$payload"
printf '  上板     : 见 %s/README.md（bundle/ 与 board/ 分开传，先对 SHA256-INDEX）\n' "$payload"
exit 0
