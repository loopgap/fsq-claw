#!/usr/bin/env bash
# ============================================================================
# stage-payload.sh —— 把"要部署到板上的全部产物"归拢进 deploy/radxa-zero3w/payload/
#
# 做四件事，任一步失败即停（fail-closed）：
#   1. 旧 bundle/board/index 复制到 payload/previous-<时间戳>/ 并校验后才提交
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

fail() {
    printf 'FAIL %s\n' "$1" >&2
    if [ -n "${previous:-}" ] && [ "${preserve_previous:-0}" -eq 1 ]; then
        printf '恢复用的完整旧 payload: %s\n' "$previous" >&2
    fi
    exit 1
}

[ -n "$bin_dir" ] || { usage; exit 64; }
[ -d "$bin_dir" ] || fail "bin 目录不存在: $bin_dir"
[ -f "$bin_dir/claw" ] || fail "bin 目录缺少 claw: $bin_dir"
[ -f "$bin_dir/claw-gateway" ] || fail "bin 目录缺少 claw-gateway: $bin_dir"
[ -f "$deploy_bundle" ] || fail "找不到通用打包器: $deploy_bundle"

[ ! -L "$payload" ] || fail "payload 必须是普通目录: $payload"
[ -d "$payload" ] || fail "payload 目录不存在: $payload"
old_payload=0
for artifact in "$bundle_out" "$board_copy" "$payload/SHA256-INDEX.txt"; do
    if [ -e "$artifact" ] || [ -L "$artifact" ]; then old_payload=1; fi
done
if [ "$old_payload" -eq 1 ]; then
    [ -d "$bundle_out" ] && [ ! -L "$bundle_out" ] || fail "现有 payload/bundle 不完整或不是普通目录；先从 previous 恢复"
    [ -d "$board_copy" ] && [ ! -L "$board_copy" ] || fail "现有 payload/board 不完整或不是普通目录；先从 previous 恢复"
    [ -f "$payload/SHA256-INDEX.txt" ] && [ ! -L "$payload/SHA256-INDEX.txt" ] || fail "现有 payload 缺少普通 SHA256-INDEX.txt；先从 previous 恢复"
    ( cd "$payload" && sha256sum --check --strict SHA256-INDEX.txt >/dev/null 2>&1 ) \
        || fail "现有 payload 索引不匹配；拒绝覆盖，先从 previous 恢复"
fi

# ---- 1. 新建临时 staging；提交前不改动旧产物 -------------------------------
previous=
# A partial archive is removed on handled failure; a verified copy is kept
# before the active marker is invalidated.
previous_created=0
preserve_previous=0
workdir=$(mktemp -d "$payload/.stage.XXXXXX") || fail "无法创建临时 staging 目录"
cleanup() {
    [ -n "${workdir:-}" ] && rm -rf -- "$workdir"
    if [ -n "${previous:-}" ] && [ "$previous_created" -eq 1 ] && [ "$preserve_previous" -eq 0 ]; then
        rm -rf -- "$previous"
    fi
}
trap cleanup EXIT
bundle_stage="$workdir/bundle"
board_stage="$workdir/board"

# ---- 2. 通用打包（fail-closed，先写到临时目录）-------------------------------
printf '== 打包 bundle ==\n'
bundle_args=(--bin-dir "$bin_dir" --out "$bundle_stage" --repo-root "$repo_root")
for d in "${lib_srcs[@]+"${lib_srcs[@]}"}"; do bundle_args+=(--lib-src "$d"); done
[ -n "$robotd" ] && bundle_args+=(--robotd "$robotd")
[ -n "$sysroot" ] && bundle_args+=(--sysroot "$sysroot")
[ -n "$qemu" ] && bundle_args+=(--qemu "$qemu")
if ! bash "$deploy_bundle" "${bundle_args[@]}"; then
    printf 'FAIL 打包未通过，旧 payload/bundle 未被替换\n' >&2
    exit 1
fi

# ---- 3. 板端脚本与单元归拢（先写到临时目录）----------------------------------
printf '== 归拢板端脚本 board ==\n'
mkdir -p "$board_stage" || fail "无法创建临时 board staging"
for item in board.env preflight-board.sh install-board.sh systemd README.md; do
    [ -e "$board_dir/$item" ] || fail "板卡目录缺少 $item"
    cp -R "$board_dir/$item" "$board_stage/" || fail "复制 $item 失败"
done
# 板上要自足：通用 preflight 与健康探测随 board/ 一起走（board/ 内自成一体，不依赖仓库）
for item in preflight.sh health-probe.sh; do
    src="$repo_root/scripts/deploy/$item"
    [ -f "$src" ] || fail "通用层缺少 $item: $src"
    cp "$src" "$board_stage/" || fail "复制 $item 失败"
done
chmod +x "$board_stage"/*.sh 2>/dev/null || true

# ---- 3b. 暂存清单也先写到临时目录；全部成功后才归档旧产物并替换 ---------------
( cd "$workdir" && find bundle board -type f -print0 | LC_ALL=C sort -z | xargs -0 sha256sum ) \
    > "$workdir/SHA256-INDEX.txt" || fail "生成临时 SHA256-INDEX.txt 失败"
( cd "$workdir" && sha256sum --check --strict SHA256-INDEX.txt >/dev/null 2>&1 ) \
    || fail "暂存 payload 索引自校验失败"
sync || fail "暂存 payload 未能同步到存储"

if [ "$old_payload" -eq 1 ]; then
    previous="$payload/previous-$(date +%Y%m%d-%H%M%S)-$$"
    mkdir "$previous" || fail "无法创建回滚目录: $previous"
    previous_created=1
    cp -a "$bundle_out" "$board_copy" "$previous/" || fail "复制旧 payload 到回滚目录失败"
    cp "$payload/SHA256-INDEX.txt" "$previous/SHA256-INDEX.txt" || fail "复制旧 payload 索引失败"
    ( cd "$previous" && sha256sum --check --strict SHA256-INDEX.txt >/dev/null 2>&1 ) \
        || fail "旧 payload 回滚副本校验失败"
    sync || fail "旧 payload 回滚副本未能同步到存储"
    preserve_previous=1
    printf '已校验并保留旧 payload → %s\n' "$previous"
    rm -f "$payload/SHA256-INDEX.txt" || fail "无法失效旧 payload 索引"
    sync || fail "无法同步旧 payload 索引失效状态"
    rm -rf -- "$bundle_out" "$board_copy" || fail "无法移除已备份的旧 payload"
fi
mv "$bundle_stage" "$bundle_out" || fail "替换 bundle 失败"
mv "$board_stage" "$board_copy" || fail "替换 board 失败"
sync || fail "新 payload 数据未能同步到存储"
mv "$workdir/SHA256-INDEX.txt" "$payload/SHA256-INDEX.txt" || fail "写入 SHA256-INDEX.txt 失败"
( cd "$payload" && sha256sum --check --strict SHA256-INDEX.txt >/dev/null 2>&1 ) \
    || fail "发布后的 payload 索引校验失败"
sync || fail "新 payload 索引未能同步到存储"
rmdir -- "$workdir" || fail "提交完成但无法清理空 staging 目录: $workdir"
workdir=
trap - EXIT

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
